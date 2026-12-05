# Coming from Claude Code

Keep your Claude Code setup and run it with Tomorrow Code: the same settings files, `CLAUDE.md`, hooks, skills, plugins and MCP servers, read where Claude Code keeps them. Switching takes about two minutes.

Tomorrow Code is compatible with Claude Code. It is an independent project, not made or endorsed by Anthropic.

## Migrate in 2 minutes

1. Install `tmrw`:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/tomorrow-dev/tomorrow-code/main/release/install.sh | sh
   ```

2. Check what it sees: the machine, the logins and the settings files.

   ```sh
   tmrw doctor
   ```

3. Open a project and start a session:

   ```sh
   cd ~/code/my-project
   tmrw
   ```

   If Claude Code is signed in on this machine, tmrw uses its login (`~/.claude/.credentials.json`) and there is no login step. Your `CLAUDE.md`, settings, hooks, skills, plugins and MCP servers load as they do in Claude Code.

4. In your scripts, replace `claude -p` with `tmrw -p`. The flags and the `stream-json` output keep their names and shapes; see [Headless mode and CI](headless-and-ci.md).

Nothing is converted or copied. Both tools read the same files, so you can go back and forth.

## What carries over unchanged

The project tracks Claude Code features in a parity matrix. Today it has 274 rows for Claude Code: 259 done, 14 replaced by an equivalent the matrix documents, and 1 still to do (the VS Code extension, below). 44 more rows are out of scope; 23 of those are already covered by another row, and the rest are listed under [What is not supported](#what-is-not-supported).

| What | Where tmrw reads it |
|---|---|
| Settings | `~/.claude/settings.json` (or `$CLAUDE_CONFIG_DIR/settings.json`), `.claude/settings.json`, `.claude/settings.local.json`; `--settings` and `--setting-sources` |
| Instructions | `CLAUDE.md` at every level (managed `/etc/claude-code/CLAUDE.md`, user, project, subfolders on demand), `CLAUDE.local.md`, `@imports`, `claudeMdExcludes`, `.claude/rules/*.md` with `paths:`; `/init` and `/memory` |
| Auto memory | The `MEMORY.md` index and its topic files |
| Permissions | `allow`, `ask` and `deny` rules in Claude Code syntax (`Bash(git log:*)`, `Read`, `WebFetch(domain:…)`, `mcp__server__tool`), `defaultMode`; the modes `default`, `acceptEdits`, `plan`, `dontAsk`, `bypassPermissions` and `auto`, cycled with Shift+Tab |
| Sandbox | The `sandbox` settings of Claude Code, read as they are (`enabled`, `excludedCommands`, `network.allowedDomains`, …), enforced with bubblewrap |
| Hooks | `hooks` of the settings, with Claude Code's events, matchers and JSON protocol; `command`, `http`, `mcp_tool`, `prompt` and `agent` handlers; hooks of plugins, agents and skills. Full list in the [hooks reference](../reference/hooks.md) |
| Skills | `SKILL.md` in `~/.claude/skills`, `.claude/skills` and plugins, with their frontmatter, arguments and `!` commands |
| Slash commands | `.claude/commands/*.md`, plugin commands, MCP prompts as `/mcp__server__prompt` |
| Subagents | `.claude/agents/*.md` with their frontmatter (`tools`, `model`, `permissionMode`, …); the built-in `Explore`, `Plan` and `general-purpose` |
| Plugins and marketplaces | What Claude Code installed (`~/.claude/plugins`, `enabledPlugins`, `extraKnownMarketplaces`); `tmrw plugin install`, `enable`, `disable`, `update`, `uninstall`, `marketplace add` |
| MCP servers | `.mcp.json`, `~/.claude.json`, `--mcp-config`; stdio, HTTP and SSE; OAuth with `tmrw mcp login`; `tmrw mcp add`, `add-json`, `list`, `get`, `remove` |
| Output styles | `~/.claude/output-styles`, `.claude/output-styles`, plugin styles, `outputStyle`, `/output-style` |
| Models | The aliases `sonnet`, `opus`, `haiku`, `fable`, `best`; `model`, `availableModels`, `modelOverrides`, `/model`, `--fallback-model` |
| Logins and gateways | Claude Code's login, `apiKeyHelper` and `forceLoginMethod` (user file only), `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_CUSTOM_HEADERS` |
| CLI | `-p`, `-c`, `-r`, `--output-format`, `--input-format`, `--allowedTools`, `--permission-mode`, `--max-turns`, `--append-system-prompt`, `--agents`, `--json-schema` and the rest; see the [CLI reference](../reference/cli.md) |
| Headless and SDK | The `stream-json` message schema, `control_request` lines, SDK hooks and SDK MCP servers, checked against Claude Agent SDK 0.3.336 |
| Observability | OpenTelemetry export with `CLAUDE_CODE_ENABLE_TELEMETRY=1` and the `OTEL_*` variables, to your own collector |

## What is different

### Credentials

- tmrw never reads `ANTHROPIC_API_KEY` from the environment. Per-token billing is an explicit choice: store a key with `tmrw login --api-key`, or use `apiKeyHelper`. See [Models and subscriptions](models-and-subscriptions.md#api-keys).
- A Claude Code login under a custom `CLAUDE_CONFIG_DIR` is not found automatically. Register it once:

  ```sh
  tmrw auth import --source claude-code --path ~/.config/claude-work --account work
  ```

### tmrw's own files

tmrw adds its own settings file, `tmrw.jsonc`, for what Claude Code has no key for (endpoints, accounts, the router, autonomy, the web client):

| Level | File |
|---|---|
| User | `~/.config/tmrw/tmrw.jsonc` |
| Project, shared | `.tmrw/tmrw.jsonc` |
| Project, personal | `.tmrw/tmrw.local.jsonc` |

The rules you approve with "don't ask again" go to `.tmrw/tmrw.local.jsonc`, not to your `.claude/settings.local.json`. Skills and commands are also read from `.tmrw/` and `.agents/`; on a name clash, `.tmrw` wins over `.agents`, which wins over `.claude`. `AGENTS.md` is read beside `CLAUDE.md`. The [settings reference](../reference/settings.md) lists every key.

### Safety defaults

- `bypassPermissions` (`--dangerously-skip-permissions`) never lifts the sandbox.
- A decision boundary asks a person in every mode, `bypassPermissions` included. By default it covers a merge (`gh pr merge`), a new dependency and `push --force`; the `boundary` setting adds your own rules.
- In `tmrw -p`, a call that would ask is refused and listed in `permission_denials`; tmrw does not pre-approve the filesystem commands that `claude -p` allows in `acceptEdits`.

### Browser and desktop

- `--chrome` drives a browser through an MCP server (chrome-devtools by default; `TMRW_CHROME_BACKEND=playwright` picks another), not through the Claude in Chrome extension.
- `tmrw desktop` opens the web client in a Chromium window; there is no native desktop app.

## What tmrw adds

| Feature | Where to start |
|---|---|
| Any model: Claude, ChatGPT, Gemini, API keys, local and OpenAI-compatible servers, several accounts with failover | [Models and subscriptions](models-and-subscriptions.md) |
| A daemon that keeps sessions running in the background (`tmrw --bg`, `tmrw attach`, `tmrw logs`, `tmrw agents`) and updates itself | [Run it on a VPS](self-host-vps.md) |
| A web client you can reach from your phone | [Web and phone](web-and-phone.md) |
| Autonomous work on tickets, with autonomy levels and an inbox for decisions | [Autonomous work](autonomous-work.md) |
| A journal of every session in SQLite: `tmrw usage`, `tmrw stats`, `tmrw audit`, `tmrw db query`, `tmrw export` | [Architecture](../concepts/architecture.md) |
| A cache-aware router that picks the reasoning effort per turn | [Context and cost](../concepts/context-and-cost.md) |
| Codex CLI and opencode command lines (`tmrw exec`, `tmrw review`, `tmrw run`, `-a`, `-s`) and `tmrw import codex\|gemini\|cursor\|opencode` | [CLI reference](../reference/cli.md) |
| ACP for Zed and other editors, an HTTP API, Python and TypeScript SDKs | [Headless mode and CI](headless-and-ci.md) |

## What is not supported

These are out of scope by decision. Most are hosted services of Anthropic, organization-level controls, or features tied to macOS or Windows.

### Hosted services

- The claude.ai plugin and skill catalogs (`ListPlugins`, `SearchPlugins`, `ListSkills`, …), and Claude Design, Slides and hosted artifacts.
- Feedback and app commands: `/feedback`, `/bug`, `/mobile`, `/heapdump`.
- Claude in Slack, Teams, Excel and Figma. The daemon has its own Slack channel adapter.
- Account and billing commands: `/usage-credits`, `/extra-usage`, `/upgrade`, `/passes`, `/privacy-settings`.
- Remote Control and the cloud deep review (`/ultrareview`). Claude Code on the web and hosted routines are replaced by the daemon: sessions and routines run on your own machine.

### Cloud and organization

- Amazon Bedrock, Google Vertex AI, Microsoft Foundry and Claude Platform on AWS. A gateway behind `ANTHROPIC_BASE_URL` works.
- The organization-managed level: `allowManagedPermissionRulesOnly`, `disableBypassPermissionsMode`, managed MCP (`managed-mcp.json`), server-managed settings, MDM, and Claude Approvals. tmrw reads the managed `CLAUDE.md` and some keys of `/etc/claude-code/managed-settings.json` (managed hooks, plugins, channels), but not the rest.
- GitHub Enterprise Server, devcontainers, and a dedicated GitLab CI template (call `tmrw -p` from any CI instead).

### Platforms

- macOS and native Windows. tmrw runs on Linux (x86_64 and aarch64); macOS is planned, and Windows works through WSL2.
- What depends on them: the PowerShell tool, the macOS Seatbelt sandbox, the macOS and Windows desktop apps, Apple Terminal, iTerm2 and Windows Terminal setup, `mcp add-from-claude-desktop`, and computer use or dictation built on macOS or Windows APIs.

### Editors

- The JetBrains plugin.
- The VS Code extension is in progress: tmrw can serve as the `claudeProcessWrapper` of Claude Code's extension, but it has not yet been verified in a real VS Code.

### Smaller items

- `--betas`, `--init`, `--init-only` and `--maintenance` (`Setup` hooks; `SessionStart` covers the need), `claude setup-token`.
- The `EndConversation` tool, several skills in one message (`/a /b text`), `/color`, the terminal state protocol (OSC 7501), `/radio` and `/stickers`.

## Next

- [Models and subscriptions](models-and-subscriptions.md): add ChatGPT, Gemini or a local model next to Claude.
- [Run it on a VPS](self-host-vps.md): keep your agents running while you are away.
- [Settings reference](../reference/settings.md): every key tmrw reads.
