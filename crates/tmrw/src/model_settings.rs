//! What the settings say of the models, as Claude Code 2.1.330 reads them: `availableModels`
//! restricts `--model`, `/model` and the aliases, `modelOverrides` replaces the ID sent, and
//! `model` is the default model.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::Value;
use tmrw_policy::SettingsFiles;
use tmrw_provider::{
    Capabilities, ClaudeModel, Compacted, ContentBlock, Effort, Provider, ProviderError, Request,
    StreamEvent, SystemNotice,
};

/// The `availableModels`, `modelOverrides` and `model` of the settings files, the most specific
/// file winning (`availableModels` of all the files are intersected by the most specific one).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelSettings {
    available: Option<Vec<String>>,
    overrides: HashMap<String, String>,
    default: Option<String>,
    advisor: Option<String>,
    oss_provider: Option<String>,
    cleanup_days: Option<u64>,
}

impl ModelSettings {
    /// `cleanupPeriodDays: 0`: no transcript is kept, the session stays in memory only.
    pub fn keeps_no_transcripts(&self) -> bool {
        self.cleanup_days == Some(0)
    }

    /// `cleanupPeriodDays`: how long the prompts and transcripts are kept, 30 days when unset.
    pub fn cleanup_days(&self) -> u64 {
        self.cleanup_days.unwrap_or(30)
    }

    /// Reads the settings files of the project `root` and of the user's `config_dir`.
    pub fn read(root: &Path, config_dir: &Path) -> Self {
        let mut settings = Self::default();
        for file in SettingsFiles::read(root, config_dir).files() {
            let Ok(json) = serde_json::from_str::<Value>(file.json()) else {
                continue;
            };
            if let Some(list) = json.get("availableModels").and_then(Value::as_array) {
                settings.available = Some(
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                );
            }
            if let Some(days) = json.get("cleanupPeriodDays").and_then(Value::as_u64) {
                settings.cleanup_days = Some(days);
            }
            if let Some(map) = json.get("modelOverrides").and_then(Value::as_object) {
                for (model, id) in map {
                    if let Some(id) = id.as_str() {
                        settings.overrides.insert(model.clone(), id.to_owned());
                    }
                }
            }
            if let Some(model) = json
                .get("model")
                .and_then(Value::as_str)
                .filter(|model| !model.trim().is_empty())
            {
                settings.default = Some(model.to_owned());
            }
            if let Some(name) = json
                .get("oss_provider")
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
            {
                settings.oss_provider = Some(name.to_owned());
            }
            if let Some(model) = json
                .get("advisorModel")
                .and_then(Value::as_str)
                .filter(|model| !model.trim().is_empty())
            {
                settings.advisor = Some(model.to_owned());
            }
        }
        settings
    }

    /// `/advisor <model>|off`: `advisorModel` written into the user's settings.
    ///
    /// # Errors
    /// A message for the user.
    pub fn remember_advisor(config_dir: &Path, model: Option<&str>) -> Result<(), String> {
        let user = config_dir.join("settings.json");
        let text = match std::fs::read_to_string(&user) {
            Ok(text) if !text.trim().is_empty() => text,
            Ok(_) => "{}".to_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
            Err(error) => return Err(error.to_string()),
        };
        let mut document = tmrw_config::Document::new(text);
        document
            .set(&["advisorModel"], &model.map_or(Value::Null, Value::from))
            .map_err(|error| error.to_string())?;
        std::fs::create_dir_all(config_dir).map_err(|error| error.to_string())?;
        std::fs::write(user, document.text()).map_err(|error| error.to_string())
    }

    /// The `advisorModel` setting.
    pub fn advisor_model(&self) -> Option<&str> {
        self.advisor.as_deref()
    }

    /// The `oss_provider` setting: the local server `--oss` goes to.
    pub fn oss_provider(&self) -> Option<&str> {
        self.oss_provider.as_deref()
    }

    /// The `model` setting.
    pub fn default_model(&self) -> Option<&str> {
        self.default.as_deref()
    }

    /// Whether `name`, a model or an alias, may be used: always for `default`, else when the list
    /// is absent or names it, its alias, or its family (`opus` allows every Opus).
    pub fn allows(&self, name: &str) -> bool {
        let Some(list) = &self.available else {
            return true;
        };
        let name = name.trim();
        if name.eq_ignore_ascii_case("default") {
            return true;
        }
        let expand = |name: &str| {
            ClaudeModel::alias(name)
                .unwrap_or(name)
                .to_ascii_lowercase()
        };
        let wanted = expand(name);
        list.iter().any(|entry| {
            let entry = entry.trim();
            entry.eq_ignore_ascii_case(name)
                || expand(entry) == wanted
                || (ClaudeModel::alias(entry).is_some()
                    && wanted.contains(&entry.to_ascii_lowercase()))
        })
    }

    /// The models of `all` that may be used.
    pub fn filter(&self, all: Vec<String>) -> Vec<String> {
        all.into_iter().filter(|model| self.allows(model)).collect()
    }

    /// The error of a model the list refuses.
    ///
    /// # Errors
    /// Claude Code's message for a model outside `availableModels`.
    pub fn check(&self, name: &str) -> Result<(), String> {
        if self.allows(name) {
            return Ok(());
        }
        let list = self.available.as_deref().unwrap_or_default().join(", ");
        Err(format!(
            "Model '{name}' is not available. Your organization restricts model selection to: {list}"
        ))
    }

    /// Writes the catalog of each provider, one model per line, the ones `availableModels`
    /// refuses left out, and the default model marked.
    ///
    /// # Errors
    /// The error of `out`.
    pub fn list(&self, default: &str, out: &mut impl std::io::Write) -> std::io::Result<()> {
        for provider in [
            tmrw_provider::ANTHROPIC,
            tmrw_provider::OPENAI,
            tmrw_provider::GEMINI,
        ] {
            writeln!(out, "{provider}")?;
            for model in crate::session::catalog(provider) {
                if self.allows(model) {
                    let mark = if *model == default { " (default)" } else { "" };
                    let sent = self
                        .overrides
                        .get(*model)
                        .map_or(String::new(), |id| format!(" -> {id}"));
                    writeln!(out, "  {model}{mark}{sent}")?;
                }
            }
        }
        Ok(())
    }

    /// `provider`, sending the overridden ID in place of each model `modelOverrides` names;
    /// `provider` itself when there is none.
    pub fn wrap(&self, provider: Arc<dyn Provider>) -> Arc<dyn Provider> {
        if self.overrides.is_empty() {
            return provider;
        }
        Arc::new(OverrideProvider {
            inner: provider,
            overrides: self.overrides.clone(),
        })
    }
}

/// A provider that sends the ID `modelOverrides` gives for the model of a request.
struct OverrideProvider {
    inner: Arc<dyn Provider>,
    overrides: HashMap<String, String>,
}

impl Provider for OverrideProvider {
    fn stream(
        &self,
        mut request: Request,
    ) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        if let Some(id) = self.overrides.get(&request.model) {
            request.model.clone_from(id);
        }
        self.inner.stream(request)
    }

    fn capabilities(&self, model: &str) -> Capabilities {
        self.inner.capabilities(model)
    }

    fn effort_update(&self, model: &str, effort: Effort) -> Option<ContentBlock> {
        self.inner.effort_update(model, effort)
    }

    fn effort_notice(&self, model: &str, effort: Effort) -> Option<SystemNotice> {
        self.inner.effort_notice(model, effort)
    }

    fn fast_mode(&self, model: &str) -> bool {
        self.inner.fast_mode(model)
    }

    fn efforts(&self, model: &str) -> Vec<Effort> {
        self.inner.efforts(model)
    }

    fn compact(
        &self,
        mut request: Request,
    ) -> BoxFuture<'static, Result<Compacted, ProviderError>> {
        if let Some(id) = self.overrides.get(&request.model) {
            request.model.clone_from(id);
        }
        self.inner.compact(request)
    }
}
