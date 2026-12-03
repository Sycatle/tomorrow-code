//! What background hooks (`async`, `asyncRewake`) answer once they end: their context waits for
//! the next turn of their session, and an `asyncRewake` hook that exits 2 wakes the session.

use std::collections::HashSet;
use std::sync::Mutex;

use serde_json::Value;
use tokio::sync::Notify;

use crate::handler::Response;
use crate::spill::Spill;

/// One answer of a background hook.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Late {
    session: String,
    text: String,
    /// An `asyncRewake` hook exited 2: the session goes back to work, even when idle.
    wakes: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Inbox {
    late: Mutex<Vec<Late>>,
    /// What `SessionStart` hooks of each session already said: a repeated text is said once.
    started: Mutex<HashSet<(String, String)>>,
    arrived: Notify,
}

impl Inbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Late>> {
        self.late
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Keeps what the background hook `name` of `session` answered. `rewake` is an `asyncRewake`
    /// hook.
    /// Each text is bounded as a blocking hook's (`spill`).
    pub(crate) fn deliver(
        &self,
        session: &str,
        name: &str,
        response: Response,
        rewake: bool,
        spill: &Spill,
    ) {
        let Response::Exited {
            code,
            stdout,
            stderr,
        } = response
        else {
            return;
        };
        let mut texts = Vec::new();
        let mut wakes = false;
        if rewake && code == Some(2) {
            let said = match stderr.trim() {
                "" => stdout.trim(),
                stderr => stderr,
            };
            texts.push(format!("{name} hook: {}", spill.bound(said.to_owned())));
            wakes = true;
        } else if let Some(output) = answer(&stdout) {
            for key in ["additionalContext", "systemMessage"] {
                let found = match key {
                    "systemMessage" => output.get(key),
                    _ => output
                        .get("hookSpecificOutput")
                        .and_then(|specific| specific.get(key)),
                };
                // A field of the wrong type is dropped, not delivered.
                if let Some(text) = found
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    texts.push(spill.bound(text.to_owned()));
                }
            }
        }
        if name.starts_with("SessionStart") {
            let mut started = self
                .started
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            texts.retain(|text| started.insert((session.to_owned(), text.clone())));
        }
        if texts.is_empty() {
            return;
        }
        let mut late = self.lock();
        late.extend(texts.into_iter().map(|text| Late {
            session: session.to_owned(),
            text,
            wakes,
        }));
        drop(late);
        self.arrived.notify_waiters();
    }

    /// Keeps `text` for the next call of `session`, as a background hook's answer; it wakes
    /// nothing.
    pub(crate) fn keep(&self, session: &str, text: String) {
        self.lock().push(Late {
            session: session.to_owned(),
            text,
            wakes: false,
        });
    }

    /// What the background hooks of `session` answered since, taken.
    pub(crate) fn take(&self, session: &str) -> Vec<String> {
        let mut late = self.lock();
        let (mine, others) = std::mem::take(&mut *late)
            .into_iter()
            .partition::<Vec<_>, _>(|late| late.session == session);
        *late = others;
        mine.into_iter().map(|late| late.text).collect()
    }

    /// Resolves once an `asyncRewake` hook of `session` woke it; what it said stays to take.
    pub(crate) async fn woken(&self, session: &str) {
        loop {
            let arrived = self.arrived.notified();
            tokio::pin!(arrived);
            arrived.as_mut().enable();
            if self
                .lock()
                .iter()
                .any(|late| late.session == session && late.wakes)
            {
                return;
            }
            arrived.await;
        }
    }
}

/// The JSON object a background hook answered with: its whole stdout, or one line of it.
fn answer(stdout: &str) -> Option<serde_json::Map<String, Value>> {
    let object = |text: &str| match serde_json::from_str::<Value>(text.trim()) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    };
    object(stdout).or_else(|| stdout.lines().find_map(object))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exited(code: i32, stdout: &str, stderr: &str) -> Response {
        Response::Exited {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    #[tokio::test]
    async fn context_and_messages_wait_for_their_session_and_a_rewake_wakes_it() {
        let inbox = Inbox::default();
        let dir = tempfile::tempdir().unwrap();
        let spill = Spill::new(dir.path().to_path_buf());
        let json = r#"{"hookSpecificOutput":{"hookEventName":"PostToolUse","additionalContext":"Tests passed"},"systemMessage":"done"}"#;
        inbox.deliver(
            "s1",
            "PostToolUse:Write",
            exited(0, &format!("running\n{json}\n"), ""),
            false,
            &spill,
        );
        inbox.deliver(
            "s2",
            "PostToolUse:Write",
            exited(0, json, ""),
            false,
            &spill,
        );
        inbox.deliver(
            "s1",
            "PostToolUse:Write",
            exited(0, "plain", ""),
            false,
            &spill,
        );
        assert_eq!(inbox.take("s1"), ["Tests passed", "done"]);
        assert!(inbox.take("s1").is_empty());
        assert_eq!(inbox.take("s2").len(), 2);

        inbox.deliver(
            "s1",
            "PostToolUse:Write",
            exited(2, "", "build broke\n"),
            true,
            &spill,
        );
        let woken =
            tokio::time::timeout(std::time::Duration::from_secs(1), inbox.woken("s1")).await;
        assert!(woken.is_ok());
        assert_eq!(inbox.take("s1"), ["PostToolUse:Write hook: build broke"]);

        // A long answer is bounded as a blocking hook's.
        let long = format!(r#"{{"systemMessage":"{}"}}"#, "x".repeat(20_000));
        inbox.deliver(
            "s3",
            "PostToolUse:Write",
            exited(0, &long, ""),
            false,
            &spill,
        );
        let taken = inbox.take("s3");
        assert!(
            taken[0].starts_with("<persisted-output>"),
            "{}",
            &taken[0][..40]
        );
    }
}
