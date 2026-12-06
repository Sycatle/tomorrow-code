//! What the terminal says when a session opens, kept short: one line per kind of warning with
//! where to act, a server that failed in a few words, the instruction files as a count. The
//! detail stays in `/warnings`, `/mcp` and `/memory`.

use tmrw_config::{Lang, Localized};

const PROJECT_ADDED: Localized = Localized::new(
    "ajouté aux projets · /project remove pour retirer",
    "added to the projects · /project remove to take it out",
);

/// The words of the opening, in the language of the screen.
pub struct Notices {
    lang: Lang,
}

impl Notices {
    pub fn new(lang: Lang) -> Self {
        Self { lang }
    }

    /// The warnings of the opening, those of a kind gathered on one line.
    pub fn warnings(&self, warnings: Vec<String>) -> Vec<String> {
        let mut hosts: Vec<String> = Vec::new();
        let mut rest = Vec::new();
        for warning in warnings {
            match ignored_host_rule(&warning) {
                Some(rule) => hosts.push(rule.to_owned()),
                None => rest.push(warning),
            }
        }
        let mut out = Vec::new();
        if !hosts.is_empty() {
            out.push(self.ignored_rules(&hosts));
        }
        out.extend(rest);
        out
    }

    fn ignored_rules(&self, rules: &[String]) -> String {
        let mut tools: Vec<&str> = rules
            .iter()
            .map(|rule| rule.split('(').next().unwrap_or(rule))
            .collect();
        tools.dedup();
        let tools = tools.join(", ");
        match (self.lang, rules) {
            (Lang::Fr, [rule]) => format!(
                "Règle `{rule}` ignorée : seuls les réglages utilisateur (~/.claude, \
                 ~/.config/tmrw) ouvrent un hôte · /permissions"
            ),
            (Lang::Fr, _) => format!(
                "{} règles {tools} ignorées : seuls les réglages utilisateur (~/.claude, \
                 ~/.config/tmrw) ouvrent un hôte · /permissions",
                rules.len()
            ),
            (Lang::En, [rule]) => format!(
                "Rule `{rule}` ignored: only the user settings (~/.claude, ~/.config/tmrw) open \
                 a host · /permissions"
            ),
            (Lang::En, _) => format!(
                "{} {tools} rules ignored: only the user settings (~/.claude, ~/.config/tmrw) \
                 open a host · /permissions",
                rules.len()
            ),
        }
    }

    /// `MCP search offline · network (mcp.example.com) · /mcp`: the cause in a word, not its trace.
    pub fn server_failed(&self, name: &str, why: &str) -> String {
        let lower = why.to_lowercase();
        let host = host(why);
        let cause = if lower.contains("timeout") || lower.contains("timed out") {
            match self.lang {
                Lang::Fr => "délai dépassé".to_owned(),
                Lang::En => "timed out".to_owned(),
            }
        } else if lower.contains("sending request")
            || lower.contains("connect")
            || lower.contains("dns")
        {
            match self.lang {
                Lang::Fr => "réseau".to_owned(),
                Lang::En => "network".to_owned(),
            }
        } else {
            short(why)
        };
        let cause = match host {
            Some(host) => format!("{cause} ({host})"),
            None => cause,
        };
        match self.lang {
            Lang::Fr => format!("MCP {name} hors ligne · {cause} · /mcp"),
            Lang::En => format!("MCP {name} offline · {cause} · /mcp"),
        }
    }

    /// The repository tmrw is launched in was new and joined the projects.
    pub fn project_added(&self) -> &'static str {
        PROJECT_ADDED.get(self.lang)
    }

    /// `5 instruction files · /memory`.
    pub fn instructions(&self, count: usize) -> String {
        match (self.lang, count) {
            (Lang::Fr, 1) => "1 fichier d'instructions · /memory".to_owned(),
            (Lang::Fr, count) => format!("{count} fichiers d'instructions · /memory"),
            (Lang::En, 1) => "1 instruction file · /memory".to_owned(),
            (Lang::En, count) => format!("{count} instruction files · /memory"),
        }
    }
}

/// The rule of `permission rule `R` is ignored: … cannot open a host …`.
fn ignored_host_rule(warning: &str) -> Option<&str> {
    let rest = warning.strip_prefix("permission rule `")?;
    let (rule, reason) = rest.split_once("` is ignored: ")?;
    reason.contains("cannot open a host").then_some(rule)
}

/// The host of the first address in `text`.
fn host(text: &str) -> Option<&str> {
    let at = text.find("://")?;
    let rest = &text[at + 3..];
    let end = rest
        .find(|ch: char| ch == '/' || ch == ')' || ch == ',' || ch.is_whitespace())
        .unwrap_or(rest.len());
    Some(&rest[..end]).filter(|host| !host.is_empty())
}

/// A reason without what is between brackets (type names), on 60 columns at most.
fn short(why: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for ch in why.chars() {
        match ch {
            '[' | '<' => depth += 1,
            ']' | '>' => depth = depth.saturating_sub(1),
            ch if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    match out.chars().count() > 60 {
        true => format!("{}…", out.chars().take(59).collect::<String>()),
        false => out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ignored_rules_gather_and_a_failed_server_says_its_cause() {
        let notices = Notices::new(Lang::Fr);
        let warnings = vec![
            "permission rule `WebFetch(domain:a.com)` is ignored: the local settings cannot \
             open a host, only the user settings (~/.claude, ~/.config/tmrw) can"
                .to_owned(),
            "permission rule `WebFetch(domain:b.com)` is ignored: the project settings cannot \
             open a host, only the user settings can"
                .to_owned(),
            "something else".to_owned(),
        ];
        assert_eq!(
            notices.warnings(warnings),
            [
                "2 règles WebFetch ignorées : seuls les réglages utilisateur (~/.claude, \
                 ~/.config/tmrw) ouvrent un hôte · /permissions",
                "something else",
            ]
        );
        let why = "Send message error Transport [rmcp::transport::worker::WorkerTransport<rmcp::\
                   X<reqwest::Client>>] error: Client error: error sending request for url \
                   (https://mcp.example.com/mcp), when send initialize request";
        assert_eq!(
            notices.server_failed("search", why),
            "MCP search hors ligne · réseau (mcp.example.com) · /mcp"
        );
        assert_eq!(
            Notices::new(Lang::En).server_failed("docs", "exited with status 2"),
            "MCP docs offline · exited with status 2 · /mcp"
        );
    }
}
