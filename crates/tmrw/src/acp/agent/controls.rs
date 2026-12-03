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
    model: Mutex<String>,
    available: Vec<String>,
    effort: Mutex<Option<Effort>>,
    told_mode: Mutex<PermissionMode>,
}

impl Controls {
    pub fn new(permissions: Permissions, info: &SessionInfo, available: Vec<String>) -> Self {
        Self {
            told_mode: Mutex::new(permissions.mode()),
            permissions,
            model: Mutex::new(info.model.clone()),
            available,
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

    fn model(&self) -> String {
        self.model.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The models the client may choose from: the provider's, and the session's own.
    fn choices(&self) -> Vec<String> {
        let current = self.model();
        let mut all = self.available.clone();
        if !all.contains(&current) {
            all.insert(0, current);
        }
        all
    }

    /// The `models` of a `session/new` answer.
    pub fn models(&self) -> Value {
        json!({
            "currentModelId": self.model(),
            "availableModels": self.choices().iter()
                .map(|model| json!({ "modelId": model, "name": model }))
                .collect::<Vec<_>>(),
        })
    }

    /// The `configOptions`: the model and the effort.
    pub fn options(&self) -> Value {
        let mut options = vec![json!({
            "id": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": self.model(),
            "options": self.choices().iter()
                .map(|model| json!({ "value": model, "name": model }))
                .collect::<Vec<_>>(),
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

    /// Sets the option `id` to `value`; the effort it gives, when it is the effort. The model is
    /// changed by [`Controls::check_model`] and [`Controls::use_model`].
    ///
    /// # Errors
    /// The option or its value is unknown.
    pub fn set_option(&self, id: &str, value: &str) -> Result<Option<Effort>, Error> {
        match id {
            "model" => self.check_model(value).map(|()| None),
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

    /// Whether `model` is one the client may switch to.
    ///
    /// # Errors
    /// `model` is not in the list.
    pub fn check_model(&self, model: &str) -> Result<(), Error> {
        match self.choices().iter().any(|known| known == model) {
            true => Ok(()),
            false => Err(Error::invalid_params(format!("unknown model {model}"))),
        }
    }

    /// Whether `model` is the one the session answers with.
    pub fn is_current(&self, model: &str) -> bool {
        self.model() == model
    }

    /// The session answers with `model` from now on.
    pub fn use_model(&self, model: &str) {
        *self.model.lock().unwrap_or_else(|e| e.into_inner()) = model.to_owned();
    }
}
