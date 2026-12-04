//! The plan B decision as the daemon applies it (P3-5.7): each way out has a label of its own on the
//! web, and the one the person picks is applied to every session parked on a refused credit, not
//! only to the one that asked. The API key relaunches the session on that account; another
//! provider relaunches it on that provider's model, which first compacts the conversation it takes
//! over (the handoff), then goes on.

use serde_json::Value;

/// What the model of the destination is asked to keep when it takes the conversation over.
const HANDOFF: &str = "/compact Handoff to another provider: keep the task, the decisions taken, \
     the files touched and what is left to do, so that the work goes on from this summary.";

/// The label of one way out of the decision, as the web shows it.
pub(super) fn label(option: &Value) -> Option<String> {
    Some(match option["choice"].as_str()? {
        "api_key" => "Facturer la clé API".to_owned(),
        "login_api_key" => "Enregistrer une clé API (tmrw login --api-key)".to_owned(),
        "provider" => {
            let provider = option["provider"].as_str()?;
            match option["used_pct"].as_u64() {
                Some(used) => format!("Passer sur {provider} ({used} % utilisé)"),
                None => format!("Passer sur {provider}"),
            }
        }
        "retry_later" => "Réessayer plus tard".to_owned(),
        other => other.to_owned(),
    })
}

/// The option of `question` the person picked by its label; the recommendation without one.
pub(super) fn answer(
    question: &Value,
    recommendation: Option<&Value>,
    picked: Option<&str>,
) -> Value {
    let options = question["options"].as_array().cloned().unwrap_or_default();
    picked
        .and_then(|picked| {
            options
                .into_iter()
                .find(|option| label(option).as_deref() == Some(picked))
        })
        .or_else(|| recommendation.cloned())
        .unwrap_or_else(|| serde_json::json!({ "choice": "retry_later" }))
}

/// What relaunching a parked session takes, when the answer changes where it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Switch {
    /// The flag of the worker and its value: `account` or `model`.
    pub flag: &'static str,
    pub value: String,
    /// What is typed in the relaunched session, in order.
    pub typed: Vec<String>,
}

/// The switch `answer` asks for: `api_key` names the account (the first API key one of the
/// registry), `provider` the provider whose first model takes over. `None` when the session stays
/// where it is (a retry, a key still to register).
pub(super) fn switch(
    answer: &Value,
    api_key_account: Option<&str>,
    notice: &str,
) -> Option<Switch> {
    match answer["choice"].as_str()? {
        "api_key" => Some(Switch {
            flag: "account",
            value: api_key_account?.to_owned(),
            typed: vec![notice.to_owned()],
        }),
        "provider" => {
            let provider = answer["provider"].as_str()?;
            let model = crate::session::catalog(provider).first()?;
            Some(Switch {
                flag: "model",
                value: (*model).to_owned(),
                typed: vec![HANDOFF.to_owned(), notice.to_owned()],
            })
        }
        _ => None,
    }
}

/// The first API key account of Anthropic in the registry, by its name.
pub(super) fn api_key_account() -> Option<String> {
    let dirs = tmrw_config::Dirs::from_env().ok()?;
    let registry = tmrw_provider::AccountRegistry::new(dirs.accounts_registry())
        .load()
        .ok()?;
    registry
        .of(tmrw_provider::ANTHROPIC)
        .iter()
        .find(|account| account.method == tmrw_provider::Method::ApiKey)
        .map(|account| account.name.clone())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_way_out_has_its_label_and_the_provider_switch_hands_off_compacted() {
        let question = json!({ "options": [
            { "choice": "provider", "provider": "openai", "used_pct": 34, "handoff": "compacted" },
            { "choice": "api_key" },
            { "choice": "retry_later" },
        ]});
        let labels: Vec<String> = question["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(label)
            .collect();
        assert_eq!(
            labels,
            [
                "Passer sur openai (34 % utilisé)",
                "Facturer la clé API",
                "Réessayer plus tard"
            ]
        );
        let picked = answer(&question, None, Some("Passer sur openai (34 % utilisé)"));
        assert_eq!(picked["provider"], "openai");
        let to = switch(&picked, None, "go on").unwrap();
        assert_eq!((to.flag, to.value.as_str()), ("model", "gpt-5.2"));
        assert!(to.typed[0].starts_with("/compact Handoff"));
        let key = answer(&question, None, Some("Facturer la clé API"));
        assert_eq!(
            switch(&key, Some("work-key"), "go on").unwrap().value,
            "work-key"
        );
        assert_eq!(
            switch(&key, None, "go on"),
            None,
            "no key account: nothing to switch to"
        );
        let later = answer(&question, Some(&json!({ "choice": "retry_later" })), None);
        assert_eq!(switch(&later, None, "go on"), None);
    }
}
