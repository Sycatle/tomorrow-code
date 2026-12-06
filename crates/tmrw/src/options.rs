//! The options of a session, read once from the command line and checked: the headless run and
//! the terminal client read them, never the `clap` parse (#95).

use std::path::{Path, PathBuf};

use tmrw_context::Autocompact;
use tmrw_policy::SettingLayers;
use tmrw_provider::Effort;

use crate::cli::{
    Cli, InputFormat, LoginProvider, OutputFormat, PermissionMode, PermissionPrompts,
};
use crate::model_settings::ModelSettings;
use crate::session::is_uuid;

/// What a session finds by itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Discovery {
    /// The settings, instructions, skills, plugins, hooks and servers it finds.
    #[default]
    Full,
    /// `--bare`: only what the command line names.
    Bare,
    /// `--safe-mode`: no customization at all.
    Safe,
}

impl Discovery {
    /// Whether the session looks for what it was not told of.
    pub fn discovers(self) -> bool {
        self == Self::Full
    }

    /// Whether any customization applies, even one the command line names.
    pub fn customizes(self) -> bool {
        self != Self::Safe
    }
}

/// Which session the run opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionChoice {
    /// `-r`: a session id, or a search to pick one with (empty for the whole list).
    Resume(String),
    /// `--from-pr`: the session linked to a pull request, by number or URL.
    FromPr(String),
    /// `-c`: the most recent session of the directory.
    Continue,
    /// A new session, with the id `--session-id` gives it if any.
    New(Option<String>),
}

/// The options of a session (`-p` or the terminal client), checked as Claude Code checks them.
#[derive(Debug, Clone)]
pub struct RunOptions {
    print: bool,
    prompt: Option<String>,
    output_format: OutputFormat,
    input_format: InputFormat,
    replay_user_messages: bool,
    include_partial_messages: bool,
    include_hook_events: bool,
    json_schema: Option<String>,
    images: Vec<std::path::PathBuf>,
    output_last_message: Option<std::path::PathBuf>,
    session: SessionChoice,
    name: Option<String>,
    ticket: Option<String>,
    bare: bool,
    safe_mode: bool,
    restricted: bool,
    layers: SettingLayers,
    persist: bool,
    /// `--fork-session` with `-r` or `-c`: the resumed session goes on in a branch, under the id
    /// `--session-id` gives when it gives one.
    fork: Option<Option<String>>,
    allowed_tools: Vec<String>,
    disallowed_tools: Vec<String>,
    tools: Option<Vec<String>>,
    mode: Option<PermissionMode>,
    offer_bypass: bool,
    model: String,
    model_chosen: bool,
    fallback_models: Vec<String>,
    advisor: Option<String>,
    provider: Option<LoginProvider>,
    effort: Option<Effort>,
    account: Option<String>,
    system_prompt: Option<String>,
    append_system_prompt: Option<String>,
    append_subagent_system_prompt: Option<String>,
    autocompact: Option<Autocompact>,
    max_turns: Option<u32>,
    max_budget_usd: Option<f64>,
    permission_prompt_tool: Option<String>,
    permission_prompts: PermissionPrompts,
    mcp_config: Vec<String>,
    /// `--teammate-mode`: where the teammates of an agent team show.
    teammate_mode: Option<crate::teammate_panes::TeammateMode>,
    strict_mcp_config: bool,
    ide: bool,
    channels: Vec<String>,
    disable_slash_commands: bool,
    agent: Option<String>,
    agents: Option<String>,
    plugin_dir: Vec<PathBuf>,
    plugin_url: Vec<String>,
    add_dir: Vec<PathBuf>,
    /// The folder of the group of the project, whose `CLAUDE.md`, skills and settings it shares.
    group: Option<PathBuf>,
    verbose: bool,
}

impl RunOptions {
    /// The options `cli` gives, once checked.
    ///
    /// # Errors
    /// A message for the user, Claude Code's own for the same mistake.
    pub fn from_cli(cli: Cli) -> Result<Self, String> {
        if cli.print {
            Self::check_print(&cli)?;
        }
        let session = Self::session_choice(&cli)?;
        if let Ok(dirs) = tmrw_config::Dirs::from_env() {
            let mut overrides = tmrw_config::Overrides::parse(
                &cli.config,
                cli.strict_config,
                cli.ignore_user_config,
            )?;
            if let Some(settings) = cli.settings.as_deref().and_then(|raw| {
                SettingLayers::parse(
                    None,
                    Some(raw),
                    &std::env::current_dir().unwrap_or_default(),
                )
                .ok()
            }) && let Some(json) = settings.flag_json()
            {
                overrides = overrides.with_interface_of(json);
            }
            overrides.install(&std::env::current_dir().unwrap_or_default(), dirs.config())?;
        }
        let mut layers = SettingLayers::parse(
            cli.setting_sources.as_deref(),
            cli.settings.as_deref(),
            &std::env::current_dir().unwrap_or_default(),
        )?;
        if cli.restricted {
            if cli.mode() == Some(PermissionMode::BypassPermissions)
                || cli.allow_dangerously_skip_permissions
            {
                return Err("--restricted cannot be used with bypassPermissions mode".into());
            }
            layers = layers.restricted();
        }
        if cli.ignore_rules {
            layers = layers.ignoring_rules();
        }
        // A project of a group shares the context of the group's folder; a session in that folder
        // belongs to the group and works in all its projects.
        let group = tmrw_config::Dirs::from_env().ok().and_then(|dirs| {
            crate::projects::SessionGroup::of(
                dirs.data(),
                &std::env::current_dir().unwrap_or_default(),
            )
        });
        if let Some(folder) = group
            .as_ref()
            .and_then(crate::projects::SessionGroup::folder)
        {
            layers = layers.in_group(folder);
        }
        let mut add_dir = cli.add_dir.clone();
        if let Some(group) = group.as_ref().filter(|group| group.at_folder()) {
            add_dir.extend(group.paths().iter().cloned());
        }
        let fallback_models = cli.fallback_models()?;
        let models = tmrw_config::Dirs::from_env().map_or_else(
            |_| ModelSettings::default(),
            |dirs| ModelSettings::read(&std::env::current_dir().unwrap_or_default(), dirs.config()),
        );
        let model = cli.model_name_or(models.default_model(), models.oss_provider());
        let advisor = cli
            .advisor
            .clone()
            .filter(|model| !model.trim().is_empty())
            .or_else(|| models.advisor_model().map(str::to_owned))
            .filter(|_| {
                !std::env::var("CLAUDE_CODE_DISABLE_ADVISOR_TOOL")
                    .is_ok_and(|value| crate::session::truthy(&value))
            });
        if let Some(asked) = cli.model.as_deref() {
            models.check(asked)?;
        }
        let system_prompt = Self::text_or_file(
            cli.system_prompt.clone(),
            cli.system_prompt_file.as_deref(),
            "system-prompt",
            "System prompt",
        )?;
        let append_system_prompt = Self::text_or_file(
            cli.append_system_prompt.clone(),
            cli.append_system_prompt_file.as_deref(),
            "append-system-prompt",
            "Append system prompt",
        )?;
        let append_subagent_system_prompt = Self::text_or_file(
            cli.append_subagent_system_prompt.clone(),
            cli.append_subagent_system_prompt_file.as_deref(),
            "append-subagent-system-prompt",
            "Append subagent system prompt",
        )?;
        Ok(Self {
            // The Agent SDK starts `--input-format stream-json` without `-p`: Claude Code runs it
            // headless all the same.
            print: cli.print || cli.input_format == InputFormat::StreamJson,
            mode: cli.mode(),
            model,
            model_chosen: cli.model.is_some(),
            fallback_models,
            advisor,
            session,
            bare: cli.bare,
            safe_mode: cli.safe_mode,
            restricted: cli.restricted,
            layers,
            name: cli.name.filter(|name| !name.trim().is_empty()),
            ticket: cli.ticket.filter(|ticket| !ticket.trim().is_empty()),
            persist: !cli.no_session_persistence && !models.keeps_no_transcripts(),
            fork: (cli.fork_session
                && (cli.resume.is_some() || cli.from_pr.is_some() || cli.continue_session))
                .then(|| cli.session_id.clone()),
            prompt: cli.prompt,
            output_format: cli.output_format,
            input_format: cli.input_format,
            replay_user_messages: cli.replay_user_messages,
            include_partial_messages: cli.include_partial_messages,
            include_hook_events: cli.include_hook_events,
            json_schema: cli.json_schema,
            images: cli.image,
            output_last_message: cli.output_last_message,
            allowed_tools: cli.allowed_tools,
            disallowed_tools: cli.disallowed_tools,
            tools: cli.tools,
            offer_bypass: cli.allow_dangerously_skip_permissions,
            provider: cli.provider,
            effort: cli.effort,
            account: cli.account,
            system_prompt,
            append_system_prompt,
            append_subagent_system_prompt,
            autocompact: cli.autocompact,
            max_turns: cli.max_turns,
            max_budget_usd: cli.max_budget_usd,
            permission_prompt_tool: cli.permission_prompt_tool,
            permission_prompts: cli.permission_prompts,
            mcp_config: chrome_config(cli.chrome && !cli.no_chrome)
                .into_iter()
                .chain(cli.mcp_config)
                .collect(),
            strict_mcp_config: cli.strict_mcp_config,
            teammate_mode: cli.teammate_mode,
            ide: cli.ide,
            channels: cli
                .channels
                .into_iter()
                .chain(cli.dangerously_load_development_channels)
                .collect(),
            disable_slash_commands: cli.disable_slash_commands,
            agent: cli.agent,
            agents: cli.agents,
            plugin_dir: cli.plugin_dir,
            plugin_url: cli.plugin_url,
            verbose: cli.verbose,
            add_dir,
            group: group
                .as_ref()
                .and_then(crate::projects::SessionGroup::folder)
                .map(Path::to_path_buf),
        })
    }

    /// The text of `--<flag>` or of the file of `--<flag>-file`, which exclude each other; the
    /// messages are Claude Code's.
    fn text_or_file(
        text: Option<String>,
        file: Option<&Path>,
        flag: &str,
        what: &str,
    ) -> Result<Option<String>, String> {
        let Some(file) = file else {
            return Ok(text);
        };
        if text.is_some() {
            return Err(format!(
                "Cannot use both --{flag} and --{flag}-file. Please use only one."
            ));
        }
        if !file.exists() {
            return Err(format!("{what} file not found: {}", file.display()));
        }
        std::fs::read_to_string(file)
            .map(Some)
            .map_err(|error| format!("Failed to read {} file: {error}", what.to_lowercase()))
    }

    /// The formats of `-p`, which only it reads.
    fn check_print(cli: &Cli) -> Result<(), String> {
        let stream_out = cli.output_format == OutputFormat::StreamJson;
        let stream_in = cli.input_format == InputFormat::StreamJson;
        if cli.permission_prompt_tool.as_deref() == Some(crate::session::STDIO) && !stream_in {
            return Err(
                "--permission-prompt-tool=stdio requires --input-format=stream-json".into(),
            );
        }
        if stream_out && !cli.verbose {
            return Err(
                "When using --print, --output-format=stream-json requires --verbose".into(),
            );
        }
        if stream_in && !stream_out {
            return Err("--input-format=stream-json requires output-format=stream-json.".into());
        }
        if cli.replay_user_messages && !(stream_in && stream_out) {
            return Err(
                "--replay-user-messages requires both --input-format=stream-json and \
                 --output-format=stream-json."
                    .into(),
            );
        }
        if cli.include_partial_messages && !stream_out {
            return Err(
                "--include-partial-messages requires --print and --output-format=stream-json."
                    .into(),
            );
        }
        Ok(())
    }

    fn session_choice(cli: &Cli) -> Result<SessionChoice, String> {
        if let Some(id) = &cli.session_id {
            if !is_uuid(id) {
                return Err("Invalid session ID. Must be a valid UUID.".into());
            }
            if (cli.resume.is_some() || cli.from_pr.is_some() || cli.continue_session)
                && !cli.fork_session
            {
                return Err(
                    "--session-id can only be used with --continue or --resume if \
                     --fork-session is also specified."
                        .into(),
                );
            }
        }
        Ok(match (&cli.resume, cli.continue_session) {
            (Some(resume), _) => SessionChoice::Resume(resume.clone()),
            (None, _) if cli.from_pr.as_deref().is_some_and(|pr| pr.is_empty()) => {
                SessionChoice::Resume(String::new())
            }
            (None, _) if cli.from_pr.is_some() => {
                SessionChoice::FromPr(cli.from_pr.clone().unwrap_or_default())
            }
            (None, true) => SessionChoice::Continue,
            (None, false) => SessionChoice::New(cli.session_id.clone()),
        })
    }

    /// These options for a session a client of ACP opens: `session` and `fork` say which, the MCP
    /// servers and the directories it gave come after those of the command line.
    pub fn for_client(
        &self,
        session: SessionChoice,
        fork: bool,
        mcp_config: Vec<String>,
        add_dir: Vec<PathBuf>,
    ) -> Self {
        let mut options = self.clone();
        options.session = session;
        options.fork = fork.then_some(None);
        options.mcp_config.extend(mcp_config);
        options.add_dir.extend(add_dir);
        options
    }

    /// The settings levels `--setting-sources` reads, and `--settings` over them.
    pub fn layers(&self) -> &SettingLayers {
        &self.layers
    }

    /// What the session finds by itself: `--safe-mode`, else `--bare` or `CLAUDE_CODE_SIMPLE`
    /// among `vars`.
    pub fn discovery(&self, vars: &std::collections::HashMap<String, String>) -> Discovery {
        let simple = vars.get("CLAUDE_CODE_SIMPLE").is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        });
        match (self.safe_mode, self.bare || simple) {
            (true, _) => Discovery::Safe,
            (false, true) => Discovery::Bare,
            (false, false) => Discovery::Full,
        }
    }

    /// `--restricted`: a session for evaluations, without the tools that run code nor
    /// bypassPermissions.
    pub fn restricted(&self) -> bool {
        self.restricted
    }

    /// The name `--name` gives the session.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// `--ticket`: the ticket of the backlog the session works on.
    pub fn ticket(&self) -> Option<&str> {
        self.ticket.as_deref()
    }

    /// `--fork-session`: the id of the branch the resumed session goes on in, if one was given.
    pub fn fork(&self) -> Option<Option<&str>> {
        self.fork.as_ref().map(Option::as_deref)
    }

    /// Whether the session goes to the journal on disk (`--no-session-persistence` says no).
    pub fn persists(&self) -> bool {
        self.persist
    }

    pub fn print(&self) -> bool {
        self.print
    }

    pub fn prompt(&self) -> Option<&str> {
        self.prompt.as_deref()
    }

    pub fn output_format(&self) -> OutputFormat {
        self.output_format
    }

    pub fn input_format(&self) -> InputFormat {
        self.input_format
    }

    pub fn replay_user_messages(&self) -> bool {
        self.replay_user_messages
    }

    pub fn include_partial_messages(&self) -> bool {
        self.include_partial_messages
    }

    pub fn include_hook_events(&self) -> bool {
        self.include_hook_events
    }

    /// `-i/--image`: the files sent with the first prompt.
    pub fn images(&self) -> &[std::path::PathBuf] {
        &self.images
    }

    /// `-o/--output-last-message`: where the last message of the agent is written.
    pub fn output_last_message(&self) -> Option<&std::path::Path> {
        self.output_last_message.as_deref()
    }

    /// Takes what an SDK client puts in `initialize`: `jsonSchema`, `systemPrompt`,
    /// `appendSystemPrompt` and `agents` (an object), over what the command line gave.
    pub fn apply_initialize(&mut self, request: &serde_json::Value) {
        if let Some(schema) = request.get("jsonSchema").filter(|v| v.is_object()) {
            self.json_schema = Some(schema.to_string());
        }
        if let Some(text) = request["systemPrompt"].as_str() {
            self.system_prompt = Some(text.to_owned());
        }
        if let Some(text) = request["appendSystemPrompt"].as_str() {
            self.append_system_prompt = Some(text.to_owned());
        }
        if let Some(agents) = request.get("agents").filter(|v| v.is_object()) {
            self.agents = Some(agents.to_string());
        }
    }

    pub fn json_schema(&self) -> Option<&str> {
        self.json_schema.as_deref()
    }

    pub fn session(&self) -> &SessionChoice {
        &self.session
    }

    pub fn allowed_tools(&self) -> &[String] {
        &self.allowed_tools
    }

    pub fn disallowed_tools(&self) -> &[String] {
        &self.disallowed_tools
    }

    pub fn tools(&self) -> Option<&[String]> {
        self.tools.as_deref()
    }

    /// The permission mode a flag names; `None` lets the settings decide.
    pub fn mode(&self) -> Option<PermissionMode> {
        self.mode
    }

    /// `--allow-dangerously-skip-permissions`.
    pub fn offer_bypass(&self) -> bool {
        self.offer_bypass
    }

    /// The model of the run, aliases expanded.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Whether `--model` named the model, which then wins over an agent's.
    pub fn model_chosen(&self) -> bool {
        self.model_chosen
    }

    /// The model of the advisor tool, when it is on.
    pub fn advisor(&self) -> Option<&str> {
        self.advisor.as_deref()
    }

    pub fn fallback_models(&self) -> &[String] {
        &self.fallback_models
    }

    pub fn provider(&self) -> Option<LoginProvider> {
        self.provider
    }

    pub fn teammate_mode(&self) -> Option<crate::teammate_panes::TeammateMode> {
        self.teammate_mode
    }

    pub fn effort(&self) -> Option<Effort> {
        self.effort
    }

    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    pub fn system_prompt(&self) -> Option<&str> {
        self.system_prompt.as_deref()
    }

    pub fn append_system_prompt(&self) -> Option<&str> {
        self.append_system_prompt.as_deref()
    }

    /// `--append-subagent-system-prompt[-file]`.
    pub fn append_subagent_system_prompt(&self) -> Option<&str> {
        self.append_subagent_system_prompt.as_deref()
    }

    /// `--autocompact`, over the `context.autocompact` setting.
    pub fn autocompact(&self) -> Option<Autocompact> {
        self.autocompact
    }

    pub fn max_turns(&self) -> Option<u32> {
        self.max_turns
    }

    pub fn max_budget_usd(&self) -> Option<f64> {
        self.max_budget_usd
    }

    pub fn permission_prompt_tool(&self) -> Option<&str> {
        self.permission_prompt_tool.as_deref()
    }

    pub fn permission_prompts(&self) -> PermissionPrompts {
        self.permission_prompts
    }

    pub fn mcp_config(&self) -> &[String] {
        &self.mcp_config
    }

    /// The values of `--channels` and `--dangerously-load-development-channels`.
    pub fn channels(&self) -> &[String] {
        &self.channels
    }

    /// `--ide`: join the IDE that has the working directory open.
    pub fn ide(&self) -> bool {
        self.ide
    }

    pub fn strict_mcp_config(&self) -> bool {
        self.strict_mcp_config
    }

    pub fn disable_slash_commands(&self) -> bool {
        self.disable_slash_commands
    }

    pub fn agent(&self) -> Option<&str> {
        self.agent.as_deref()
    }

    pub fn agents(&self) -> Option<&str> {
        self.agents.as_deref()
    }

    pub fn plugin_dir(&self) -> &[PathBuf] {
        &self.plugin_dir
    }

    /// `--verbose`: over the `verbose` setting.
    pub fn verbose(&self) -> bool {
        self.verbose
    }

    pub fn plugin_url(&self) -> &[String] {
        &self.plugin_url
    }

    pub fn add_dir(&self) -> &[PathBuf] {
        &self.add_dir
    }

    /// The folder of the group of the project, if it has one.
    pub fn group_folder(&self) -> Option<&Path> {
        self.group.as_deref()
    }
}

/// `--chrome`: the browser server as an inline `--mcp-config` entry, ahead of the user's own so
/// that a server of the same name wins. The backend is chrome-devtools unless
/// `TMRW_CHROME_BACKEND` names another: `playwright`, `obscura` (the Rust headless browser, its
/// `obscura mcp` on the PATH), or `wayland`, the computer-use server.
fn chrome_config(enabled: bool) -> Option<String> {
    enabled.then(|| chrome_server(std::env::var("TMRW_CHROME_BACKEND").ok().as_deref()).to_string())
}

/// The `mcpServers` entry of the browser backend `backend`.
fn chrome_server(backend: Option<&str>) -> serde_json::Value {
    let (name, command, args): (&str, &str, &[&str]) = match backend {
        Some("wayland") => ("wayland", "uvx", &["wayland-mcp"]),
        Some("playwright") => ("playwright", "npx", &["-y", "@playwright/mcp@latest"]),
        Some("obscura") => ("obscura", "obscura", &["mcp"]),
        _ => (
            "chrome-devtools",
            "npx",
            &["-y", "chrome-devtools-mcp@latest"],
        ),
    };
    serde_json::json!({"mcpServers": {name: {"command": command, "args": args}}})
}

#[cfg(test)]
mod chrome_tests {
    use super::chrome_server;

    #[test]
    fn each_browser_backend_is_its_own_mcp_server() {
        assert_eq!(
            chrome_server(None)["mcpServers"]["chrome-devtools"]["command"],
            "npx"
        );
        let obscura = &chrome_server(Some("obscura"))["mcpServers"]["obscura"];
        assert_eq!(obscura["command"], "obscura");
        assert_eq!(obscura["args"], serde_json::json!(["mcp"]));
        assert_eq!(
            chrome_server(Some("wayland"))["mcpServers"]["wayland"]["args"],
            serde_json::json!(["wayland-mcp"])
        );
    }
}
