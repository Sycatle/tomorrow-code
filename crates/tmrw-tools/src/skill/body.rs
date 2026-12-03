//! The body of a skill or a command as Claude Code renders it: arguments (`$ARGUMENTS`,
//! `$ARGUMENTS[0]`, `$0`, `$name`), variables (`${CLAUDE_SKILL_DIR}`, `${CLAUDE_SESSION_ID}`),
//! then the output of its shell commands (`` !`cmd` `` and ```` ```! ```` blocks) in their place.

use futures::future::BoxFuture;

use crate::plugin::PluginVars;

/// Runs the shell commands of a skill's body, under the session's permissions with the skill's
/// `allowed-tools` granted. The session implements it over its Bash tool.
pub trait Injector: Send + Sync {
    /// The output of `command`.
    fn run<'a>(
        &'a self,
        command: &'a str,
        granted: &'a [String],
    ) -> BoxFuture<'a, Result<String, InjectionFailure>>;

    /// The output of `command`, a line of the body that `origin` loads. It runs as
    /// [`Self::run`] runs it, unless the session checks where it comes from first.
    fn run_from<'a>(
        &'a self,
        command: &'a str,
        granted: &'a [String],
        origin: &'a Origin<'a>,
    ) -> BoxFuture<'a, Result<String, InjectionFailure>> {
        let _ = origin;
        self.run(command, granted)
    }
}

/// Who started the load of a skill or a command: `invoked_by` of Claude Code's
/// `PreSkillShellCommand`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invoker {
    /// Typed by the person, or sent by an SDK host.
    User,
    /// The `Skill` tool.
    Claude,
    /// A subagent's preload, or anything else.
    Other,
}

impl Invoker {
    pub fn name(self) -> &'static str {
        match self {
            Invoker::User => "user",
            Invoker::Claude => "claude",
            Invoker::Other => "other",
        }
    }
}

/// The skill or command whose body holds a shell command, and who loads it.
#[derive(Debug, Clone, Copy)]
pub struct Origin<'a> {
    pub skill: &'a crate::skill::SkillDef,
    pub invoker: Invoker,
    /// The conversation it is loaded in.
    pub session: &'a str,
}

/// Why a command of a body gave no output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InjectionFailure {
    /// The permissions refused it; the reason.
    Denied(String),
    /// It ran and failed; what it said.
    Failed(String),
}

/// The text of a body on its way to the model.
pub(crate) struct Body {
    text: String,
}

impl Body {
    pub(crate) fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
        }
    }

    /// The arguments in place of their placeholders. `$ARGUMENTS` is what the user typed; an
    /// index past the last argument is left as it is, a name without an argument gives nothing.
    /// Arguments that no placeholder takes follow the body, after `ARGUMENTS: `. `\$` writes a
    /// `$` that stands for nothing.
    pub(crate) fn with_arguments(self, raw: &str, names: &[String]) -> Self {
        let raw = raw.trim();
        let args = parse_arguments(raw);
        let text = &self.text;
        let mut out = String::with_capacity(text.len());
        let mut used = false;
        let mut at = 0;
        while let Some(found) = text[at..].find(['$', '\\']) {
            let start = at + found;
            out.push_str(&text[at..start]);
            let rest = &text[start..];
            if let Some(after) = rest.strip_prefix("\\$") {
                out.push('$');
                at = text.len() - after.len();
                continue;
            }
            if rest.starts_with('\\') {
                out.push('\\');
                at = start + 1;
                continue;
            }
            let (replacement, len) = placeholder(&rest[1..], raw, &args, names);
            used |= len > 0;
            match replacement {
                Some(value) => out.push_str(&value),
                None => out.push_str(&rest[..=len]),
            }
            at = start + 1 + len;
        }
        out.push_str(&text[at..]);
        if !used && !raw.is_empty() {
            out.push_str("\n\nARGUMENTS: ");
            out.push_str(raw);
        }
        Self { text: out }
    }

    /// `${CLAUDE_PLUGIN_ROOT}` and `${CLAUDE_PLUGIN_DATA}` of the plugin it comes from,
    /// `${CLAUDE_SKILL_DIR}`, the skill's folder (a command has none), and `${CLAUDE_SESSION_ID}`.
    pub(crate) fn with_variables(
        self,
        dir: Option<&str>,
        session: &str,
        plugin: Option<&PluginVars>,
    ) -> Self {
        let text = match plugin {
            Some(plugin) => plugin.expand(&self.text),
            None => self.text,
        };
        let mut text = text.replace("${CLAUDE_SESSION_ID}", session);
        let effort = crate::task::CALLER
            .try_with(|caller| caller.effort)
            .ok()
            .flatten()
            .map_or("", |effort| effort.as_str());
        text = text.replace("${CLAUDE_EFFORT}", effort);
        if let Some(dir) = dir {
            text = text.replace("${CLAUDE_SKILL_DIR}", dir);
        }
        Self { text }
    }

    /// The output of each shell command in its place, in order; the first one refused or failed
    /// stops the rendering with Claude Code's message.
    pub(crate) async fn with_injections(
        self,
        shell: &dyn Injector,
        granted: &[String],
        origin: Option<&Origin<'_>>,
    ) -> Result<String, String> {
        let mut out = String::with_capacity(self.text.len());
        let mut at = 0;
        while let Some(found) = Injection::next(&self.text, at) {
            out.push_str(&self.text[at..found.start]);
            let pattern = &self.text[found.start..found.end];
            let ran = match origin {
                Some(origin) => shell.run_from(&found.command, granted, origin).await,
                None => shell.run(&found.command, granted).await,
            };
            match ran {
                Ok(output) => out.push_str(output.trim_end()),
                Err(InjectionFailure::Denied(reason)) => {
                    return Err(format!(
                        "Shell command permission check failed for pattern \"{pattern}\": {reason}"
                    ));
                }
                Err(InjectionFailure::Failed(output)) => {
                    return Err(format!(
                        "Shell command failed for pattern \"{pattern}\": {}",
                        output.trim()
                    ));
                }
            }
            at = found.end;
        }
        out.push_str(&self.text[at..]);
        Ok(out)
    }
}

/// What the placeholder at the head of `rest` (just after its `$`) stands for, and the bytes it
/// takes; `(None, len)` leaves those bytes as they are, `(None, 0)` is no placeholder.
fn placeholder(
    rest: &str,
    raw: &str,
    args: &[String],
    names: &[String],
) -> (Option<String>, usize) {
    let digits = |text: &str| text.chars().take_while(char::is_ascii_digit).count();
    if let Some(after) = rest.strip_prefix("ARGUMENTS") {
        let index = after
            .strip_prefix('[')
            .map(|inner| (digits(inner), inner))
            .filter(|(len, inner)| *len > 0 && inner[*len..].starts_with(']'));
        return match index {
            Some((len, inner)) => {
                let total = "ARGUMENTS[".len() + len + 1;
                let value = inner[..len].parse::<usize>().ok().and_then(|i| args.get(i));
                (value.cloned(), total)
            }
            None => (Some(raw.to_owned()), "ARGUMENTS".len()),
        };
    }
    let len = digits(rest);
    if len > 0 {
        let value = rest[..len].parse::<usize>().ok().and_then(|i| args.get(i));
        return (value.cloned(), len);
    }
    let word = rest
        .char_indices()
        .find(|(_, ch)| !(ch.is_alphanumeric() || *ch == '_' || *ch == '-'))
        .map_or(rest.len(), |(at, _)| at);
    match names.iter().position(|name| *name == rest[..word]) {
        Some(index) => (Some(args.get(index).cloned().unwrap_or_default()), word),
        None => (None, 0),
    }
}

/// The arguments the user typed, split as a shell would on spaces, quotes kept together.
fn parse_arguments(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current: Option<String> = None;
    let mut quote = None;
    for ch in raw.chars() {
        match (quote, ch) {
            (Some(open), ch) if ch == open => quote = None,
            (Some(_), ch) => current.get_or_insert_default().push(ch),
            (None, '"' | '\'') => {
                quote = Some(ch);
                current.get_or_insert_default();
            }
            (None, ch) if ch.is_whitespace() => args.extend(current.take()),
            (None, ch) => current.get_or_insert_default().push(ch),
        }
    }
    args.extend(current);
    args
}

/// A shell command of a body: `` !`cmd` `` after a space or at the start of a line, or a block
/// opened by a line ```` ```! ```` and closed by a line ```` ``` ````.
struct Injection {
    start: usize,
    end: usize,
    command: String,
}

impl Injection {
    /// The first one at or after `from`.
    fn next(text: &str, from: usize) -> Option<Self> {
        let inline = Self::inline(text, from);
        let block = Self::block(text, from);
        match (inline, block) {
            (Some(a), Some(b)) => Some(if a.start < b.start { a } else { b }),
            (a, b) => a.or(b),
        }
    }

    fn inline(text: &str, from: usize) -> Option<Self> {
        let mut at = from;
        while let Some(found) = text[at..].find("!`") {
            let start = at + found;
            let opens = text[..start]
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace);
            let body = &text[start + 2..];
            if opens && let Some(close) = body.find('`').filter(|close| *close > 0) {
                return Some(Self {
                    start,
                    end: start + 2 + close + 1,
                    command: body[..close].to_owned(),
                });
            }
            at = start + 2;
        }
        None
    }

    fn block(text: &str, from: usize) -> Option<Self> {
        let mut line_start = text[..from].rfind('\n').map_or(0, |at| at + 1);
        if line_start < from {
            line_start = text[from..].find('\n').map(|at| from + at + 1)?;
        }
        let mut opened: Option<usize> = None;
        let mut at = line_start;
        while at < text.len() {
            let end = text[at..].find('\n').map_or(text.len(), |len| at + len);
            let line = text[at..end].trim();
            match opened {
                None if line == "```!" => opened = Some(at),
                Some(start) if line == "```" => {
                    let open_end = text[start..]
                        .find('\n')
                        .map_or(text.len(), |len| start + len);
                    let command = text[(open_end + 1).min(at)..at].trim_end().to_owned();
                    return Some(Self {
                        start,
                        end,
                        command,
                    });
                }
                _ => {}
            }
            at = end + 1;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn render(body: &str, args: &str, names: &[&str]) -> String {
        let names = names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        Body::new(body).with_arguments(args, &names).text
    }

    #[test]
    fn arguments_take_their_places_as_in_claude_code() {
        let body = "A0=[$ARGUMENTS[0]] A1=[$ARGUMENTS[1]] A5=[$ARGUMENTS[5]] n0=[$0] n2=[$2] \
                    f=[$first] s=[$second] t=[$third] all=[$ARGUMENTS] esc=[\\$0] \
                    money=[$5.00] word=[$firstly]";
        let names = ["first", "second", "third"];
        assert_eq!(
            render(body, "\"a b\" c", &names),
            "A0=[a b] A1=[c] A5=[$ARGUMENTS[5]] n0=[a b] n2=[$2] f=[a b] s=[c] t=[] \
             all=[\"a b\" c] esc=[$0] money=[$5.00] word=[$firstly]"
        );
        assert_eq!(
            render(body, "", &names),
            "A0=[$ARGUMENTS[0]] A1=[$ARGUMENTS[1]] A5=[$ARGUMENTS[5]] n0=[$0] n2=[$2] f=[] s=[] \
             t=[] all=[] esc=[$0] money=[$5.00] word=[$firstly]"
        );
        assert_eq!(
            render(
                "Say hello to $1 and $2 (all: $ARGUMENTS).\n",
                "Ann Ben Cy",
                &[]
            ),
            "Say hello to Ben and Cy (all: Ann Ben Cy).\n"
        );
    }

    #[test]
    fn arguments_no_placeholder_takes_follow_the_body() {
        assert_eq!(
            render("Build it.\nSecond line.\n", "x y", &[]),
            "Build it.\nSecond line.\n\n\nARGUMENTS: x y"
        );
        assert_eq!(render("Build it.\n", "  ", &[]), "Build it.\n");
        assert_eq!(
            render("Cost: \\$5 and C:\\dir", "", &[]),
            "Cost: $5 and C:\\dir"
        );
    }

    #[test]
    fn variables_name_the_folder_of_a_skill_and_the_session() {
        let body = "${CLAUDE_SKILL_DIR}/run.sh in ${CLAUDE_SESSION_ID}";
        assert_eq!(
            Body::new(body).with_variables(Some("/s"), "id", None).text,
            "/s/run.sh in id"
        );
        assert_eq!(
            Body::new(body).with_variables(None, "id", None).text,
            "${CLAUDE_SKILL_DIR}/run.sh in id"
        );
    }

    /// Answers each command with its text in capitals; refuses `rm`, fails on `false`.
    #[derive(Default)]
    struct Echo {
        ran: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl Injector for Echo {
        fn run<'a>(
            &'a self,
            command: &'a str,
            granted: &'a [String],
        ) -> BoxFuture<'a, Result<String, InjectionFailure>> {
            Box::pin(async move {
                self.ran
                    .lock()
                    .unwrap()
                    .push((command.to_owned(), granted.to_vec()));
                match command {
                    "rm x" => Err(InjectionFailure::Denied("rm needs approval".into())),
                    "false" => Err(InjectionFailure::Failed("Exit code 1\n".into())),
                    _ => Ok(format!("{}\n", command.to_uppercase())),
                }
            })
        }
    }

    #[tokio::test]
    async fn commands_give_their_output_in_their_place() {
        let shell = Echo::default();
        let body = "Branch: !`git branch`\nNot one: a!`b` and !`` ok\nBlock:\n```!\necho one\necho two\n```\nEnd.\n";
        let granted = vec!["Bash(git:*)".to_owned()];
        let out = Body::new(body)
            .with_injections(&shell, &granted, None)
            .await
            .unwrap();
        assert_eq!(
            out,
            "Branch: GIT BRANCH\nNot one: a!`b` and !`` ok\nBlock:\nECHO ONE\nECHO TWO\nEnd.\n"
        );
        let ran = shell.ran.lock().unwrap().clone();
        assert_eq!(
            ran,
            [
                ("git branch".to_owned(), granted.clone()),
                ("echo one\necho two".to_owned(), granted),
            ]
        );
    }

    #[tokio::test]
    async fn a_refused_or_failed_command_stops_the_rendering() {
        let shell = Echo::default();
        let denied = Body::new("A !`rm x` B")
            .with_injections(&shell, &[], None)
            .await;
        assert_eq!(
            denied.unwrap_err(),
            "Shell command permission check failed for pattern \"!`rm x`\": rm needs approval"
        );
        let failed = Body::new("!`false`\n!`echo late`")
            .with_injections(&shell, &[], None)
            .await;
        assert_eq!(
            failed.unwrap_err(),
            "Shell command failed for pattern \"!`false`\": Exit code 1"
        );
        assert_eq!(shell.ran.lock().unwrap().len(), 2);
    }
}
