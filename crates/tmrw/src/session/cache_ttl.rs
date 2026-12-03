//! The lifetimes Claude Code's settings and variables give the prompt cache:
//! `FORCE_PROMPT_CACHING_5M`, `CLAUDE_CODE_PROMPT_CACHE_TTL`,
//! `CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL`, `ENABLE_PROMPT_CACHING_1H`, and the settings
//! `promptCacheTtl` and `subagentPromptCacheTtl`, the most specific file first. The files are
//! those of [`tmrw_policy::SettingsFiles`]; [`CacheTtls`] holds the order they apply in.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;
use tmrw_context::CacheTtls;
use tmrw_policy::SettingsFiles;
use tmrw_provider::PromptCacheTtl;

/// Reads the settings of the project `root` and of the user's `config_dir`, and the variables
/// `vars`, which come first. A value other than `5m` or `1h` sets nothing.
pub(super) fn read(
    root: &Path,
    config_dir: Option<&Path>,
    vars: &HashMap<String, String>,
    layers: &tmrw_policy::SettingLayers,
) -> CacheTtls {
    let (mut main, mut subagents) = (None, None);
    if let Some(config_dir) = config_dir {
        let found = layers.apply(SettingsFiles::read(root, config_dir));
        // From the most specific: the first value found wins.
        for file in found.files().iter().rev() {
            if let Ok(json) = serde_json::from_str::<Value>(file.json()) {
                main = main.or_else(|| setting(&json, "promptCacheTtl"));
                subagents = subagents.or_else(|| setting(&json, "subagentPromptCacheTtl"));
            }
        }
    }
    let var = |name: &str| {
        vars.get(name)
            .and_then(|value| PromptCacheTtl::parse(value))
    };
    let flag = |name: &str| {
        vars.get(name).is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
    };
    let forced = flag("FORCE_PROMPT_CACHING_5M").then_some(PromptCacheTtl::FiveMinutes);
    CacheTtls::new(
        forced
            .or_else(|| var("CLAUDE_CODE_PROMPT_CACHE_TTL"))
            .or(main),
        forced
            .or_else(|| var("CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL"))
            .or(subagents),
        flag("ENABLE_PROMPT_CACHING_1H").then_some(PromptCacheTtl::OneHour),
    )
}

fn setting(json: &Value, key: &str) -> Option<PromptCacheTtl> {
    PromptCacheTtl::parse(json.get(key)?.as_str()?)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn the_local_settings_win_and_the_variables_win_over_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        let (root, config) = (dir.path().join("p"), dir.path().join("c"));
        fs::create_dir_all(root.join(".claude")).unwrap();
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("settings.json"),
            r#"{"promptCacheTtl": "1h", "subagentPromptCacheTtl": "1h"}"#,
        )
        .unwrap();
        fs::write(
            root.join(".claude/settings.local.json"),
            r#"{"promptCacheTtl": "5m", "subagentPromptCacheTtl": "2h"}"#,
        )
        .unwrap();

        let read_with =
            |pairs: &[(&str, &str)]| read(&root, Some(&config), &vars(pairs), &Default::default());
        let settings = read_with(&[]);
        assert_eq!(settings.session(), Some(PromptCacheTtl::FiveMinutes));
        assert_eq!(
            settings.of_subagent(None).session(),
            Some(PromptCacheTtl::OneHour),
            "an invalid value leaves the user's"
        );

        let env = read_with(&[
            ("CLAUDE_CODE_PROMPT_CACHE_TTL", "1h"),
            ("CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL", "5m"),
        ]);
        assert_eq!(env.session(), Some(PromptCacheTtl::OneHour));
        assert_eq!(
            env.of_subagent(None).session(),
            Some(PromptCacheTtl::FiveMinutes)
        );

        let forced = read_with(&[
            ("FORCE_PROMPT_CACHING_5M", "1"),
            ("CLAUDE_CODE_PROMPT_CACHE_TTL", "1h"),
        ]);
        assert_eq!(forced.session(), Some(PromptCacheTtl::FiveMinutes));
        assert_eq!(
            forced.of_subagent(Some(PromptCacheTtl::OneHour)).session(),
            Some(PromptCacheTtl::FiveMinutes)
        );
    }

    #[test]
    fn enabling_the_hour_applies_after_an_agent_s_own_lifetime() {
        let dir = tempfile::tempdir().unwrap();
        let ttls = read(
            dir.path(),
            None,
            &vars(&[("ENABLE_PROMPT_CACHING_1H", "true")]),
            &Default::default(),
        );
        assert_eq!(ttls.session(), Some(PromptCacheTtl::OneHour));
        assert_eq!(
            ttls.of_subagent(Some(PromptCacheTtl::FiveMinutes))
                .session(),
            Some(PromptCacheTtl::FiveMinutes)
        );
        assert_eq!(
            read(dir.path(), None, &vars(&[]), &Default::default()),
            CacheTtls::default()
        );
    }
}
