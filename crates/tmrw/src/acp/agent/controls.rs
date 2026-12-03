//! What a client changes of a session: its permission mode, its model and its effort, told as ACP
//! modes and config options.

use std::sync::Mutex;

use serde_json::{Value, json};
use tmrw_provider::Effort;

use super::rpc::Error;
use crate::cli::PermissionMode;
use crate::session::{Permissions, SessionInfo};

const MODES: [(PermissionMode, &str, &str); 5] = [
    (
        PermissionMode::Default,
        "Default",
        "Asks before edits and commands the rules do not allow",
    ),
    (
        PermissionMode::AcceptEdits,
        "Accept Edits",
        "Edits of the working directory go through",
    ),
    (
        PermissionMode::Plan,
        "Plan",
        "Reads and plans, changes nothing",
    ),
    (
        PermissionMode::Auto,
        "Auto",
        "A classifier decides what to ask",
    ),
    (
        PermissionMode::BypassPermissions,
        "Bypass Permissions",
        "Nothing is asked",
    ),
];

const EFFORTS: [Effort; 5] = [
    Effort::Low,
    Effort::Medium,
    Effort::High,
    Effort::XHigh,
    Effort::Max,
];

/// The mode, the model and the effort of one session, as the client sees them.
pub struct Controls {
    permissions: Permissions,
    model: String,
    effort: Mutex<Option<Effort>>,
    told_mode: Mutex<PermissionMode>,
}

impl Controls {
    pub fn new(permissions: Permissions, info: &SessionInfo) -> Self {
        Self {
            told_mode: Mutex::new(permissions.mode()),
            permissions,
            model: info.model.clone(),
            effort: Mutex::new(info.effort),
        }
    }

    pub fn permissions(&self) -> &Permissions {
        &self.permissions
    }

    /// The `modes` of a `session/new` answer.
    pub fn modes(&self) -> Value {
        json!({
            "currentModeId": self.permissions.mode().name(),
            "availableModes": MODES.iter().map(|(mode, name, description)| json!({
                "id": mode.name(), "name": name, "description": description,
            })).collect::<Vec<_>>(),
        })
    }

    /// The `models` of a `session/new` answer: the session's model, which a session keeps.
    pub fn models(&self) -> Value {
        json!({
            "currentModelId": self.model,
            "availableModels": [{ "modelId": self.model, "name": self.model }],
        })
    }

    /// The `configOptions`: the model and the effort.
    pub fn options(&self) -> Value {
        let mut options = vec![json!({
            "id": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": self.model,
            "options": [{ "value": self.model, "name": self.model }],
        })];
        if let Some(effort) = *self.effort.lock().unwrap_or_else(|e| e.into_inner()) {
            options.push(json!({
                "id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
                "currentValue": effort.as_str(),
                "options": EFFORTS.iter().map(|level| json!({
                    "value": level.as_str(), "name": level.as_str(),
                })).collect::<Vec<_>>(),
            }));
        }
        Value::Array(options)
    }

    /// Switches to the mode `id` (`session/set_mode`).
    ///
    /// # Errors
    /// `id` names no mode of the list, or the run does not allow it.
    pub fn set_mode(&self, id: &str) -> Result<(), Error> {
        let mode = MODES
            .iter()
            .map(|(mode, ..)| *mode)
            .find(|mode| mode.name() == id)
            .ok_or_else(|| Error::invalid_params(format!("unknown mode {id}")))?;
        self.permissions.choose(mode).map_err(Error::invalid_params)
    }

    /// The `current_mode_update` to tell when the mode is not the one the client last heard of:
    /// the person, a plan approved or Shift+Tab elsewhere changed it.
    pub fn mode_change(&self) -> Option<Value> {
        let now = self.permissions.mode();
        let mut told = self.told_mode.lock().unwrap_or_else(|e| e.into_inner());
        (*told != now).then(|| {
            *told = now;
            json!({ "sessionUpdate": "current_mode_update", "currentModeId": now.name() })
        })
    }

    /// Sets the option `id` to `value`; the effort it gives, when it is the effort.
    ///
    /// # Errors
    /// The option or its value is unknown, or it is the model, which a session keeps.
    pub fn set_option(&self, id: &str, value: &str) -> Result<Option<Effort>, Error> {
        match id {
            "model" => self.keep_model(value).map(|()| None),
            "effort" => {
                let effort = EFFORTS
                    .iter()
                    .find(|level| level.as_str() == value)
                    .copied()
                    .ok_or_else(|| Error::invalid_params(format!("unknown effort {value}")))?;
                *self.effort.lock().unwrap_or_else(|e| e.into_inner()) = Some(effort);
                Ok(Some(effort))
            }
            _ => Err(Error::invalid_params(format!("unknown option {id}"))),
        }
    }

    /// `session/set_model`: the model of a session is the one it opened with.
    ///
    /// # Errors
    /// `model` is not the session's.
    pub fn keep_model(&self, model: &str) -> Result<(), Error> {
        match model == self.model {
            true => Ok(()),
            false => Err(Error::invalid_params(
                "the model of a session is chosen when it opens (--model)",
            )),
        }
    }
}
