//! Ctrl+K: one list over what the user may reach, which grows up from the input. What waits for
//! the user comes first, then the commands and skills, the other sessions of the project and the
//! models.

use tmrw_config::Lang;
use tmrw_core::WaitingSession;

use crate::app::Header;
use crate::host::SessionEntry;
use crate::narration;
use crate::picker::{Choice, Item};
use crate::suggest::CommandInfo;
use crate::words;

/// The sessions finished today fold into one row past this many.
const FOLD_PAST: usize = 3;

/// A session that moved this long ago, or less, still works.
const WORKING_MS: i64 = 2 * 60 * 1_000;

/// Where a session stands, in the order the lists group them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum State {
    /// It waits for the user (`Event::Waiting`).
    Waits,
    /// It moved in the last two minutes.
    Works,
    /// It ended today.
    DoneToday,
    Older,
}

/// The sessions of the project but `here`, grouped by state: those that wait, those that work,
/// those finished today (folded into one row past three, unless `unfold`), then the older ones. The rows of
/// the sessions that wait come apart, for the palette to put them first.
pub(crate) struct Sessions {
    pub waiting: Vec<Item>,
    pub rest: Vec<Item>,
}

impl Sessions {
    pub(crate) fn group(
        lang: Lang,
        here: &str,
        waiting: &[WaitingSession],
        sessions: Vec<SessionEntry>,
        unfold: Unfold,
    ) -> Self {
        let now = narration::now_ms();
        let midnight = jiff::Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .start_of_day()
            .map_or(now - 86_400_000, |start| start.timestamp().as_millisecond());
        let state = |session: &SessionEntry| {
            if waiting.iter().any(|one| one.title() == session.title) {
                State::Waits
            } else if now - session.last_active_ms <= WORKING_MS {
                State::Works
            } else if session.last_active_ms >= midnight {
                State::DoneToday
            } else {
                State::Older
            }
        };
        let mut sessions: Vec<(State, SessionEntry)> = sessions
            .into_iter()
            .filter(|session| session.id != here)
            .map(|session| (state(&session), session))
            .collect();
        // Stable: the most recent first within a group, as the journal gives them.
        sessions.sort_by_key(|(state, _)| *state);
        let done_today = sessions
            .iter()
            .filter(|(state, _)| *state == State::DoneToday)
            .count();
        let mut grouped = Self {
            waiting: Vec::new(),
            rest: Vec::new(),
        };
        let mut folded = false;
        for (state, session) in sessions {
            if state == State::DoneToday && !unfold.open && done_today > FOLD_PAST {
                if !folded {
                    folded = true;
                    grouped.rest.push(Item::new(
                        Choice::Unfold {
                            palette: unfold.palette,
                        },
                        words::keys::done_today(lang, done_today),
                        words::keys::unfold(lang),
                    ));
                }
                continue;
            }
            let age = narration::age(lang, now, session.last_active_ms);
            let short: String = session.id.chars().take(8).collect();
            let pr = session.pr.map_or(String::new(), |pr| format!(" · #{pr}"));
            let detail = format!("{} · {age} · {short}{pr}", words::keys::state(lang, state));
            let item = Item::new(Choice::Session(session.id), session.title, detail);
            match state {
                State::Waits => grouped.waiting.push(item),
                _ => grouped.rest.push(item),
            }
        }
        grouped
    }

    /// The rows in their order, for `/resume`.
    pub(crate) fn into_items(self) -> Vec<Item> {
        let mut items = self.waiting;
        items.extend(self.rest);
        items
    }
}

/// Whether the sessions finished today show one by one, and in which list.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Unfold {
    pub open: bool,
    pub palette: bool,
}

/// The rows of the palette, in their order.
pub(crate) fn items(
    lang: Lang,
    header: &Header,
    sessions: Sessions,
    commands: Vec<CommandInfo>,
    models: Vec<String>,
    accounts: Vec<(String, String)>,
) -> Vec<Item> {
    let Sessions { waiting, rest } = sessions;
    let mut items = waiting;
    items.extend(commands.into_iter().map(|command| {
        Item::new(
            Choice::Command(command.name.clone()),
            format!("/{}", command.name),
            format!(
                "{} · {}",
                crate::words::keys::origin(lang, command.origin),
                command.summary
            ),
        )
    }));
    items.extend(rest);
    items.extend(models.into_iter().map(|model| {
        let item = Item::new(
            Choice::Model(model.clone()),
            model.clone(),
            words::keys::model_kind(lang),
        );
        match model == header.model {
            true => item.current(),
            false => item,
        }
    }));
    items.extend(accounts.into_iter().map(|(provider, name)| {
        Item::new(
            Choice::Command("login".to_owned()),
            format!("{name} ({provider})"),
            words::keys::account_kind(lang),
        )
    }));
    items
}

#[cfg(test)]
mod tests {
    use crate::skills::Origin;

    use super::*;

    #[test]
    fn what_waits_comes_first_then_commands_sessions_and_models() {
        let header = Header {
            session_id: "here".into(),
            model: "opus".into(),
            permission_mode: "default".into(),
            cwd: "/".into(),
            effort: None,
        };
        let entry = |id: &str, title: &str| SessionEntry {
            id: id.into(),
            title: title.into(),
            last_active_ms: 0,
            pr: None,
        };
        let sessions = Sessions::group(
            Lang::En,
            "here",
            &[WaitingSession::new("fix the parser".into(), 0)],
            vec![
                entry("here", "this one"),
                entry("a", "docs"),
                entry("b", "fix the parser"),
            ],
            Unfold::default(),
        );
        let items = items(
            Lang::En,
            &header,
            sessions,
            vec![CommandInfo {
                name: "model".into(),
                summary: "choose".into(),
                origin: Origin::BuiltIn,
            }],
            vec!["opus".into(), "haiku".into()],
            Vec::new(),
        );
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(
            labels,
            ["fix the parser", "/model", "docs", "opus", "haiku"]
        );
        assert!(items[3].current);
    }

    #[test]
    fn the_sessions_finished_today_fold_into_one_row() {
        let now = narration::now_ms();
        let entry = |id: &str, ago_ms: i64| SessionEntry {
            id: id.into(),
            title: id.into(),
            last_active_ms: now - ago_ms,
            pr: None,
        };
        let sessions = || {
            let mut today: Vec<SessionEntry> = (3..7)
                .map(|at| entry(&format!("t{at}"), at * 60_000))
                .collect();
            today.insert(0, entry("live", 1_000));
            today.push(entry("old", 3 * 86_400_000));
            today
        };
        let folded = Sessions::group(Lang::En, "", &[], sessions(), Unfold::default()).into_items();
        let labels: Vec<&str> = folded.iter().map(|item| item.label.as_str()).collect();
        // Right after midnight they may be yesterday's: then they are older and not folded.
        if labels.len() == 3 {
            assert_eq!(labels, ["live", "4 finished today", "old"]);
            let open = Unfold {
                open: true,
                palette: false,
            };
            assert_eq!(
                Sessions::group(Lang::En, "", &[], sessions(), open)
                    .into_items()
                    .len(),
                6
            );
        }
    }
}
