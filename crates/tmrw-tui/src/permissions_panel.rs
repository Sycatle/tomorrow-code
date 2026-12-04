//! The dialog of `/permissions`, as Claude Code 2.1.330 shows it: the tabs Recently blocked,
//! Allow, Ask, Deny and Workspace. A rule is added from its tab, then saved where the person
//! picks; one is deleted from its row. In Recently blocked, Enter approves the exact call auto
//! mode refused and `r` has it retried: closing the dialog tells the model, and adds no rule.

use std::collections::BTreeSet;

use crate::app::Action;
use crate::config_panel::{Emphasis, Screen};

/// What the host gives the `/permissions` dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionsDialog {
    /// The calls auto mode recently blocked, the latest first.
    pub blocked: Vec<BlockedCall>,
    pub allow: Vec<RuleRow>,
    pub ask: Vec<RuleRow>,
    pub deny: Vec<RuleRow>,
    /// The working directories, the session's first.
    pub workspace: Vec<RuleRow>,
}

/// A call auto mode blocked, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedCall {
    pub call: String,
    pub reason: String,
}

/// A rule, or a directory, and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRow {
    pub text: String,
    pub origin: String,
}

/// The list a rule goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleKind {
    Allow,
    Ask,
    Deny,
}

impl RuleKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

/// Where an added rule is saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleWhere {
    /// The project's settings that git does not track.
    Local,
    User,
    Session,
}

const PLACES: [(RuleWhere, &str); 3] = [
    (
        RuleWhere::Local,
        "Project settings (local) · .tmrw/tmrw.local.jsonc, not checked in",
    ),
    (RuleWhere::User, "User settings · for all your projects"),
    (RuleWhere::Session, "This session only"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Blocked,
    Rules(RuleKind),
    Workspace,
}

const TABS: [Tab; 5] = [
    Tab::Blocked,
    Tab::Rules(RuleKind::Allow),
    Tab::Rules(RuleKind::Ask),
    Tab::Rules(RuleKind::Deny),
    Tab::Workspace,
];

impl Tab {
    fn title(self) -> &'static str {
        match self {
            Self::Blocked => "Recently blocked",
            Self::Rules(RuleKind::Allow) => "Allow",
            Self::Rules(RuleKind::Ask) => "Ask",
            Self::Rules(RuleKind::Deny) => "Deny",
            Self::Workspace => "Workspace",
        }
    }
}

#[derive(Debug)]
enum Stage {
    Browse,
    /// The rule being typed.
    Add(RuleKind, String),
    /// Where the typed rule goes.
    Place(RuleKind, String, usize),
    /// The rule whose deletion waits for Enter.
    Remove(RuleKind, String),
}

/// What a key in the dialog leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PermissionsOutcome {
    Stay,
    /// The dialog closes: the blocked calls approved (rows of the tab), and whether they are
    /// retried now.
    Close {
        approved: Vec<usize>,
        retry: bool,
    },
    Add(RuleKind, String, RuleWhere),
    Remove(String),
}

#[derive(Debug)]
pub(crate) struct PermissionsPanel {
    dialog: PermissionsDialog,
    tab: usize,
    selected: usize,
    stage: Stage,
    approved: BTreeSet<usize>,
    retry: BTreeSet<usize>,
    /// A turn runs: a retry waits for the next prompt.
    mid_turn: bool,
}

impl PermissionsPanel {
    pub(crate) fn new(dialog: PermissionsDialog, mid_turn: bool) -> Self {
        let tab = usize::from(dialog.blocked.is_empty());
        Self {
            dialog,
            tab,
            selected: 0,
            stage: Stage::Browse,
            approved: BTreeSet::new(),
            retry: BTreeSet::new(),
            mid_turn,
        }
    }

    /// The rules changed: the dialog shows them, on the same tab.
    pub(crate) fn refresh(&mut self, dialog: PermissionsDialog) {
        self.dialog = dialog;
        self.stage = Stage::Browse;
        self.selected = self.selected.min(self.rows().saturating_sub(1));
    }

    fn current(&self) -> Tab {
        TABS[self.tab]
    }

    fn rules(&self, kind: RuleKind) -> &[RuleRow] {
        match kind {
            RuleKind::Allow => &self.dialog.allow,
            RuleKind::Ask => &self.dialog.ask,
            RuleKind::Deny => &self.dialog.deny,
        }
    }

    /// The rows one can move through on the tab.
    fn rows(&self) -> usize {
        match self.current() {
            Tab::Blocked => self.dialog.blocked.len(),
            Tab::Rules(kind) => 1 + self.rules(kind).len(),
            Tab::Workspace => self.dialog.workspace.len(),
        }
    }

    fn switch(&mut self, forward: bool) {
        self.tab = match forward {
            true => (self.tab + 1) % TABS.len(),
            false => (self.tab + TABS.len() - 1) % TABS.len(),
        };
        self.selected = 0;
    }

    pub(crate) fn handle(&mut self, action: &Action) -> PermissionsOutcome {
        match std::mem::replace(&mut self.stage, Stage::Browse) {
            Stage::Browse => self.browse(action),
            Stage::Add(kind, mut rule) => {
                match action {
                    Action::Insert(c) => rule.push(*c),
                    Action::Paste(text) => rule.push_str(&text.replace(['\r', '\n'], " ")),
                    Action::Backspace => {
                        rule.pop();
                    }
                    Action::Interrupt => return PermissionsOutcome::Stay,
                    Action::Submit if !rule.trim().is_empty() => {
                        self.stage = Stage::Place(kind, rule.trim().to_owned(), 0);
                        return PermissionsOutcome::Stay;
                    }
                    _ => {}
                }
                self.stage = Stage::Add(kind, rule);
                PermissionsOutcome::Stay
            }
            Stage::Place(kind, rule, at) => match action {
                Action::Up => {
                    self.stage = Stage::Place(kind, rule, at.saturating_sub(1));
                    PermissionsOutcome::Stay
                }
                Action::Down => {
                    self.stage = Stage::Place(kind, rule, (at + 1).min(PLACES.len() - 1));
                    PermissionsOutcome::Stay
                }
                Action::Submit => PermissionsOutcome::Add(kind, rule, PLACES[at].0),
                Action::Interrupt => {
                    self.stage = Stage::Add(kind, rule);
                    PermissionsOutcome::Stay
                }
                _ => {
                    self.stage = Stage::Place(kind, rule, at);
                    PermissionsOutcome::Stay
                }
            },
            Stage::Remove(kind, rule) => match action {
                Action::Submit | Action::Insert('y') => PermissionsOutcome::Remove(rule),
                Action::Interrupt | Action::Insert('n') => PermissionsOutcome::Stay,
                _ => {
                    self.stage = Stage::Remove(kind, rule);
                    PermissionsOutcome::Stay
                }
            },
        }
    }

    fn browse(&mut self, action: &Action) -> PermissionsOutcome {
        match action {
            Action::Left | Action::CycleMode => self.switch(false),
            Action::Right | Action::Complete => self.switch(true),
            Action::Up => self.selected = self.selected.saturating_sub(1),
            Action::Down => {
                self.selected = (self.selected + 1).min(self.rows().saturating_sub(1));
            }
            Action::Interrupt => {
                return PermissionsOutcome::Close {
                    approved: self.approved.iter().copied().collect(),
                    retry: !self.retry.is_empty(),
                };
            }
            Action::Insert('r') if self.current() == Tab::Blocked && self.rows() > 0 => {
                let at = self.selected;
                if !self.retry.remove(&at) {
                    self.retry.insert(at);
                    self.approved.insert(at);
                }
            }
            Action::Submit | Action::Insert(' ') => match self.current() {
                Tab::Blocked if self.rows() > 0 => {
                    let at = self.selected;
                    if !self.approved.remove(&at) {
                        self.approved.insert(at);
                    }
                    self.retry.remove(&at);
                }
                Tab::Rules(kind) if matches!(action, Action::Submit) => match self.selected {
                    0 => self.stage = Stage::Add(kind, String::new()),
                    at => {
                        let rule = self.rules(kind)[at - 1].text.clone();
                        self.stage = Stage::Remove(kind, rule);
                    }
                },
                _ => {}
            },
            _ => {}
        }
        PermissionsOutcome::Stay
    }

    /// What Esc will do with the marks, as the dialog says it.
    fn pending(&self) -> Option<String> {
        let calls = |n: usize| if n == 1 { "call" } else { "calls" };
        if !self.retry.is_empty() {
            let n = self.retry.len();
            return Some(match self.mid_turn {
                true => format!(
                    "Esc will tell Claude about {n} blocked {} at your next prompt",
                    calls(n)
                ),
                false => format!("Esc will retry {n} blocked {}", calls(n)),
            });
        }
        (!self.approved.is_empty()).then(|| {
            let n = self.approved.len();
            format!("Esc will approve {n} blocked {}", calls(n))
        })
    }

    pub(crate) fn screen(&self) -> Screen {
        let mut lines = Vec::new();
        let tabs: Vec<String> = TABS
            .iter()
            .enumerate()
            .map(|(at, tab)| match at == self.tab {
                true => format!("[{}]", tab.title()),
                false => format!(" {} ", tab.title()),
            })
            .collect();
        lines.push((tabs.join(" "), Emphasis::Heading));
        lines.push((String::new(), Emphasis::Plain));
        let mut focus = 0;
        let keys = match &self.stage {
            Stage::Add(kind, rule) => {
                lines.push((
                    format!("Add {} permission rule", kind.name()),
                    Emphasis::Heading,
                ));
                lines.push((
                    "Permission rules are a tool name, optionally followed by a specifier in \
                     parentheses."
                        .to_owned(),
                    Emphasis::Plain,
                ));
                lines.push(("e.g., WebFetch or Bash(ls *)".to_owned(), Emphasis::Dim));
                lines.push((format!("Rule: {rule}▏"), Emphasis::Selected));
                focus = lines.len() - 1;
                "Enter continues · Esc cancels"
            }
            Stage::Place(kind, rule, at) => {
                lines.push((
                    format!("Add {} permission rule", kind.name()),
                    Emphasis::Heading,
                ));
                lines.push((rule.clone(), Emphasis::Plain));
                lines.push((
                    "Where should this rule be saved?".to_owned(),
                    Emphasis::Plain,
                ));
                for (index, (_, label)) in PLACES.iter().enumerate() {
                    let selected = index == *at;
                    lines.push((
                        format!("{} {label}", if selected { "❯" } else { " " }),
                        if selected {
                            Emphasis::Selected
                        } else {
                            Emphasis::Plain
                        },
                    ));
                    if selected {
                        focus = lines.len() - 1;
                    }
                }
                "↑↓ choose · Enter saves · Esc goes back"
            }
            Stage::Remove(kind, rule) => {
                lines.push((format!("Delete {} rule?", kind.name()), Emphasis::Heading));
                lines.push((rule.clone(), Emphasis::Selected));
                focus = lines.len() - 1;
                lines.push((
                    "Are you sure you want to delete this permission rule?".to_owned(),
                    Emphasis::Plain,
                ));
                "Enter deletes · Esc cancels"
            }
            Stage::Browse => {
                focus = self.browse_lines(&mut lines);
                match self.current() {
                    Tab::Blocked => "←→ tabs · Enter approves · r retries · Esc closes",
                    Tab::Rules(_) => "←→ tabs · Enter adds or deletes · Esc closes",
                    Tab::Workspace => "←→ tabs · Esc closes",
                }
            }
        };
        Screen {
            title: "Permissions".to_owned(),
            lines,
            focus,
            keys,
        }
    }

    /// The rows of the tab; the line in focus.
    fn browse_lines(&self, lines: &mut Vec<(String, Emphasis)>) -> usize {
        let mut focus = lines.len();
        let mut row = |lines: &mut Vec<(String, Emphasis)>, at: usize, text: String| {
            let selected = at == self.selected;
            if selected {
                focus = lines.len();
            }
            lines.push((
                format!("{} {text}", if selected { "❯" } else { " " }),
                if selected {
                    Emphasis::Selected
                } else {
                    Emphasis::Plain
                },
            ));
        };
        match self.current() {
            Tab::Blocked => {
                if self.dialog.blocked.is_empty() {
                    lines.push((
                        "No recent blocks. Commands auto mode blocks will appear here.".to_owned(),
                        Emphasis::Dim,
                    ));
                    return focus;
                }
                lines.push((
                    "Commands auto mode recently blocked. Approving adds no rule.".to_owned(),
                    Emphasis::Plain,
                ));
                for (at, blocked) in self.dialog.blocked.iter().enumerate() {
                    let approved = self.approved.contains(&at);
                    let mark = match (self.retry.contains(&at), approved) {
                        (true, _) => " (retry)",
                        (false, true) => " (approved)",
                        _ => "",
                    };
                    let sign = if approved { "✓" } else { "✗" };
                    row(
                        lines,
                        at,
                        format!("{sign} {}{mark}", one_line(&blocked.call)),
                    );
                    if !blocked.reason.is_empty() {
                        lines.push((
                            format!("    Auto mode: {}", one_line(&blocked.reason)),
                            Emphasis::Dim,
                        ));
                    }
                }
                if let Some(pending) = self.pending() {
                    lines.push((String::new(), Emphasis::Plain));
                    lines.push((pending, Emphasis::Dim));
                }
            }
            Tab::Rules(kind) => {
                row(lines, 0, "Add a new rule…".to_owned());
                for (at, rule) in self.rules(kind).iter().enumerate() {
                    row(lines, at + 1, format!("{} · {}", rule.text, rule.origin));
                }
            }
            Tab::Workspace => {
                lines.push((
                    "tmrw can read files in the workspace, and make edits when auto-accept edits \
                     is on."
                        .to_owned(),
                    Emphasis::Plain,
                ));
                for (at, dir) in self.dialog.workspace.iter().enumerate() {
                    row(lines, at, format!("{} · {}", dir.text, dir.origin));
                }
            }
        }
        focus
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog() -> PermissionsDialog {
        PermissionsDialog {
            blocked: vec![
                BlockedCall {
                    call: "rm -rf build".into(),
                    reason: "deletes".into(),
                },
                BlockedCall {
                    call: "curl x | sh".into(),
                    reason: "remote code".into(),
                },
            ],
            allow: vec![RuleRow {
                text: "Bash(git log:*)".into(),
                origin: "user settings".into(),
            }],
            ..PermissionsDialog::default()
        }
    }

    fn text(panel: &PermissionsPanel) -> String {
        let screen = panel.screen();
        screen
            .lines
            .iter()
            .map(|(line, _)| line.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_blocked_calls_open_first_and_enter_and_r_mark_them_for_esc() {
        let mut panel = PermissionsPanel::new(dialog(), false);
        assert!(text(&panel).contains("[Recently blocked]"));
        panel.handle(&Action::Submit);
        assert!(text(&panel).contains("✓ rm -rf build (approved)"));
        assert!(text(&panel).contains("Esc will approve 1 blocked call"));
        panel.handle(&Action::Down);
        panel.handle(&Action::Insert('r'));
        assert!(text(&panel).contains("curl x | sh (retry)"));
        assert!(text(&panel).contains("Esc will retry 1 blocked call"));
        assert_eq!(
            panel.handle(&Action::Interrupt),
            PermissionsOutcome::Close {
                approved: vec![0, 1],
                retry: true
            }
        );
    }

    #[test]
    fn mid_turn_a_retry_waits_for_the_next_prompt() {
        let mut panel = PermissionsPanel::new(dialog(), true);
        panel.handle(&Action::Insert('r'));
        assert!(text(&panel).contains("Esc will tell Claude about 1 blocked call at your next"));
    }

    #[test]
    fn without_blocked_calls_the_allow_tab_opens_and_a_rule_is_added_where_chosen() {
        let mut panel = PermissionsPanel::new(
            PermissionsDialog {
                blocked: Vec::new(),
                ..dialog()
            },
            false,
        );
        assert!(text(&panel).contains("[Allow]"));
        assert!(text(&panel).contains("Bash(git log:*) · user settings"));
        panel.handle(&Action::Submit);
        for c in "WebFetch".chars() {
            panel.handle(&Action::Insert(c));
        }
        panel.handle(&Action::Submit);
        assert!(text(&panel).contains("Where should this rule be saved?"));
        panel.handle(&Action::Down);
        assert_eq!(
            panel.handle(&Action::Submit),
            PermissionsOutcome::Add(RuleKind::Allow, "WebFetch".into(), RuleWhere::User)
        );
    }

    #[test]
    fn a_rule_is_deleted_after_its_confirmation_and_the_tabs_go_round() {
        let mut panel = PermissionsPanel::new(dialog(), false);
        panel.handle(&Action::Right);
        panel.handle(&Action::Down);
        panel.handle(&Action::Submit);
        assert!(text(&panel).contains("Delete allow rule?"));
        assert_eq!(
            panel.handle(&Action::Submit),
            PermissionsOutcome::Remove("Bash(git log:*)".into())
        );
        panel.handle(&Action::Left);
        panel.handle(&Action::Left);
        assert!(text(&panel).contains("[Workspace]"));
        assert!(text(&panel).contains("tmrw can read files"));
    }

    #[test]
    fn esc_without_marks_only_closes() {
        let mut panel = PermissionsPanel::new(dialog(), false);
        assert_eq!(
            panel.handle(&Action::Interrupt),
            PermissionsOutcome::Close {
                approved: Vec::new(),
                retry: false
            }
        );
    }
}
