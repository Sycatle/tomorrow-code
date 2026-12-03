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

/// The rows of the palette, in their order.
pub(crate) fn items(
    lang: Lang,
    header: &Header,
    waiting: &[WaitingSession],
    commands: Vec<CommandInfo>,
    sessions: Vec<SessionEntry>,
    models: Vec<String>,
) -> Vec<Item> {
    let now = narration::now_ms();
    let waits = |session: &SessionEntry| {
        waiting
            .iter()
            .any(|waiting| waiting.title() == session.title)
    };
    let (first, others): (Vec<_>, Vec<_>) = sessions
        .into_iter()
        .filter(|session| session.id != header.session_id)
        .partition(waits);
    let session = |session: SessionEntry, waits: bool| {
        let age = narration::age(lang, now, session.last_active_ms);
        let detail = match waits {
            true => format!("{} · {age}", words::keys::waits(lang)),
            false => format!("{} · {age}", words::keys::session(lang)),
        };
        Item::new(Choice::Session(session.id), session.title, detail)
    };
    let mut items: Vec<Item> = first.into_iter().map(|one| session(one, true)).collect();
    items.extend(commands.into_iter().map(|command| {
        Item::new(
            Choice::Command(command.name.clone()),
            format!("/{}", command.name),
            format!("{} · {}", command.origin.label(), command.summary),
        )
    }));
    items.extend(others.into_iter().map(|one| session(one, false)));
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
        };
        let items = items(
            Lang::En,
            &header,
            &[WaitingSession::new("fix the parser".into(), 0)],
            vec![CommandInfo {
                name: "model".into(),
                summary: "choose".into(),
                origin: Origin::BuiltIn,
            }],
            vec![entry("here", "this one"), entry("a", "docs"), entry("b", "fix the parser")],
            vec!["opus".into(), "haiku".into()],
        );
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["fix the parser", "/model", "docs", "opus", "haiku"]);
        assert!(items[3].current);
    }
}
