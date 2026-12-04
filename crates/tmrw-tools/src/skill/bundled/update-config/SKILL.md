---
name: update-config
description: 'Use this skill to configure the Claude Code harness via settings.json. Automated behaviors ("from now on when X", "each time X", "whenever X", "before/after X") require hooks configured in settings.json - the harness executes these, not Claude, so memory/preferences cannot fulfill them. Also use for: permissions ("allow X", "add permission", "move permission to"), env vars ("set X=Y"), hook troubleshooting, or any changes to settings.json/settings.local.json files. Examples: "allow npm commands", "add bq permission to global settings", "move permission to user settings", "set DEBUG=true", "when claude stops show X". For simple settings like theme/model, suggest the /config command.'
menu-description: 'Change settings: hooks, permissions, environment variables'
allowed-tools: Read
---

# Update Config Skill

Modify Claude Code configuration by updating settings.json files.

## When Hooks Are Required (Not Memory)

If the user wants something to happen automatically in response to an EVENT, they need a **hook** configured in settings.json. Memory/preferences cannot trigger automated actions.

**These require hooks:**
- "Before compacting, ask me what to preserve" → PreCompact hook
- "After writing files, run prettier" → PostToolUse hook with Write|Edit matcher
- "When I run bash commands, log them" → PreToolUse hook with Bash matcher
- "Always run tests after code changes" → PostToolUse hook

**Hook events:** PreToolUse, PostToolUse, PreCompact, PostCompact, Stop, Notification, SessionStart

## CRITICAL: Read Before Write

**Always read the existing settings file before making changes.** Merge new settings with existing ones - never replace the entire file.

## CRITICAL: Use AskUserQuestion for Ambiguity

When the user's request is ambiguous, use AskUserQuestion to clarify:
- Which settings file to modify (user/project/local)
- Whether to add to existing arrays or replace them
- Specific values when multiple options exist

## Decision: /config command vs Direct Edit

**Suggest the `/config` slash command** for these simple settings:
- `theme`, `editorMode`, `verbose`, `model`
- `language`, `alwaysThinkingEnabled`
- `permissions.defaultMode`

**Edit settings.json directly** for:
- Hooks (PreToolUse, PostToolUse, etc.)
- Complex permission rules (allow/deny arrays)
- Environment variables
- MCP server configuration
- Plugin configuration

## Workflow

1. **Clarify intent** - Ask if the request is ambiguous
2. **Read existing file** - Use Read tool on the target settings file
3. **Merge carefully** - Preserve existing settings, especially arrays
4. **Edit file** - Use Edit tool (if file doesn't exist, ask user to create it first)
5. **Confirm** - Tell user what was changed

## Merging Arrays (Important!)

When adding to permission arrays or hook arrays, **merge with existing**, don't replace:

**WRONG** (replaces existing permissions):
```json
{ "permissions": { "allow": ["Bash(npm *)"] } }
```

**RIGHT** (preserves existing + adds new):
```json
{
  "permissions": {
    "allow": [
      "Bash(git *)",      // existing
      "Edit(.claude)",    // existing
      "Bash(npm *)"       // new
    ]
  }
}
```

## Settings File Locations

Choose the appropriate file based on scope:

| File | Scope | Git | Use For |
|------|-------|-----|---------|
| `~/.claude/settings.json` | Global | N/A | Personal preferences for all projects |
| `.claude/settings.json` | Project | Commit | Team-wide hooks, permissions, plugins |
| `.claude/settings.local.json` | Project | Gitignore | Personal overrides for this project |

Settings load in order: user → project → local (later overrides earlier).

## Settings Schema Reference

### Permissions
```json
{
  "permissions": {
    "allow": ["Bash(npm *)", "Edit(.claude)", "Read"],
    "deny": ["Bash(rm -rf *)"],
    "ask": ["Edit(//etc/*)"],
    "defaultMode": "default" | "plan" | "acceptEdits" | "dontAsk",
    "additionalDirectories": ["/extra/dir"]
  }
}
```

**Permission Rule Syntax:**
- Exact match: `"Bash(npm run test)"`
- Prefix wildcard: `"Bash(git *)"` - matches `git`, `git status`, `git commit`, etc.
- Tool only: `"Read"` - allows all Read operations
- File paths: `"Edit(src/**)"` - path rules in `permissions` use `Edit(path)` for every file-writing tool (Write, Edit, NotebookEdit) and `Read(path)` for reads. `Write(path)`, `NotebookEdit(path)` and `Glob(path)` rules are not matched by file permission checks. Bare tool names (`"Write"`), deny/ask `Tool(param:value)` rules and hook `if` conditions still use each tool's own name

### Environment Variables
```json
{
  "env": {
    "DEBUG": "true",
    "MY_API_KEY": "value"
  }
}
```

### Model & Agent
```json
{
  "model": "sonnet",  // or "fable", "opus", "haiku", full model ID
  "agent": "agent-name",
  "alwaysThinkingEnabled": true
}
```

### Attribution (Commits & PRs)
```json
{
  "attribution": {
    "commit": "Custom commit trailer text",
    "pr": "Custom PR description text"
  }
}
```
Set `commit` or `pr` to empty string `""` to hide that attribution. To hide all of it, set both to `""` and also set `"sessionUrl": false`. Write this object form, not `"attribution": false`: older Claude Code versions reject true or false here and then skip the whole settings file.

### MCP Server Management
```json
{
  "enableAllProjectMcpServers": true,
  "enabledMcpjsonServers": ["server1", "server2"],
  "disabledMcpjsonServers": ["blocked-server"]
}
```

### Plugins
```json
{
  "enabledPlugins": {
    "formatter@anthropic-tools": true
  }
}
```
Plugin syntax: `plugin-name@source` where source is `claude-code-marketplace`, `claude-plugins-official`, or `builtin`.

### Other Settings
- `language`: Preferred response language (e.g., "japanese")
- `cleanupPeriodDays`: Days to keep transcripts on this computer before automatic cleanup (default: 30; minimum 1)
- `respectGitignore`: Whether to respect .gitignore (default: true)
- `spinnerTipsEnabled`: Show tips in spinner
- `timeFormat`: Clock format for times shown in the UI: "auto" (default), "12-hour", "24-hour", "24-hour-utc", or a strftime pattern such as "%H:%M"
- `timeZone`: IANA time zone for times shown in the UI, e.g. "UTC" (default: system time zone)
- `spinnerVerbs`: Customize spinner verbs (`{ "mode": "append" | "replace", "verbs": [...] }`)
- `spinnerTipsOverride`: Override spinner tips (`{ "excludeDefault": true, "tips": ["Custom tip"] }`)
- `syntaxHighlightingDisabled`: Disable diff highlighting


## Hooks Configuration

Hooks run commands at specific points in Claude Code's lifecycle.

### Hook Structure
```json
{
  "hooks": {
    "EVENT_NAME": [
      {
        "matcher": "ToolName|OtherTool",
        "hooks": [
          {
            "type": "command",
            "command": "your-command-here",
            "timeout": 60,
            "statusMessage": "Running..."
          }
        ]
      }
    ]
  }
}
```

### Hook Events

| Event | Matcher | Purpose |
|-------|---------|---------|
| PermissionRequest | Tool name | Run before permission prompt |
| PreToolUse | Tool name | Run before tool, can block |
| PostToolUse | Tool name | Run after successful tool |
| PostToolUseFailure | Tool name | Run after tool fails |
| Notification | Notification type | Run on notifications |
| Stop | - | Run when Claude stops (including clear, resume, compact) |
| PreCompact | "manual"/"auto" | Before compaction |
| PostCompact | "manual"/"auto" | After compaction (receives summary) |
| UserPromptSubmit | - | When user submits |
| SessionStart | - | When session starts |

**Common tool matchers:** `Bash`, `Write`, `Edit`, `Read`, `Glob`, `Grep`

### Hook Types

**1. Command Hook** - Runs a shell command:
```json
{ "type": "command", "command": "prettier --write $FILE", "timeout": 30 }
```

**2. Prompt Hook** - Evaluates a condition with LLM:
```json
{ "type": "prompt", "prompt": "Is this safe? $ARGUMENTS" }
```
Only available for tool events: PreToolUse, PostToolUse, PermissionRequest.

**3. Agent Hook** - Runs an agent with tools:
```json
{ "type": "agent", "prompt": "Verify tests pass: $ARGUMENTS" }
```
Only available for tool events: PreToolUse, PostToolUse, PermissionRequest.

### Hook Input (stdin JSON)
```json
{
  "session_id": "abc123",
  "tool_name": "Write",
  "tool_input": { "file_path": "/path/to/file.txt", "content": "..." },
  "tool_response": { "success": true }  // PostToolUse only
}
```

### Hook JSON Output

Hooks can return JSON to control behavior:

```json
{
  "systemMessage": "Warning shown to user in UI",
  "continue": false,
  "stopReason": "Message shown when blocking",
  "suppressOutput": false,
  "decision": "block",
  "reason": "Explanation for decision",
  "hookSpecificOutput": {
    "hookEventName": "PostToolUse",
    "additionalContext": "Context injected back to model"
  }
}
```

**Fields:**
- `systemMessage` - Display a message to the user (all hooks)
- `continue` - Set to `false` to block/stop (default: true)
- `stopReason` - Message shown when `continue` is false
- `suppressOutput` - Hide stdout from transcript (default: false)
- `decision` - "block" for PostToolUse/Stop/UserPromptSubmit hooks (deprecated for PreToolUse, use hookSpecificOutput.permissionDecision instead)
- `reason` - Explanation for decision
- `hookSpecificOutput` - Event-specific output (must include `hookEventName`):
  - `additionalContext` - Text injected into model context
  - `permissionDecision` - "allow", "deny", or "ask" (PreToolUse only)
  - `permissionDecisionReason` - Reason for the permission decision (PreToolUse only)
  - `updatedInput` - Modified tool input (PreToolUse only)

### Common Patterns

**Auto-format after writes:**
```json
{
  "hooks": {
    "PostToolUse": [{
      "matcher": "Write|Edit",
      "hooks": [{
        "type": "command",
        "command": "jq -r '.tool_response.filePath // .tool_input.file_path' | { read -r f; prettier --write \"$f\"; } 2>/dev/null || true"
      }]
    }]
  }
}
```

**Log all bash commands:**
```json
{
  "hooks": {
    "PreToolUse": [{
      "matcher": "Bash",
      "hooks": [{
        "type": "command",
        "command": "jq -r '.tool_input.command' >> ~/.claude/bash-log.txt"
      }]
    }]
  }
}
```

**Stop hook that displays message to user:**

Command must output JSON with `systemMessage` field:
```bash
# Example command that outputs: {"systemMessage": "Session complete!"}
echo '{"systemMessage": "Session complete!"}'
```

**Run tests after code changes:**
```json
{
  "hooks": {
    "PostToolUse": [{
      "matcher": "Write|Edit",
      "hooks": [{
        "type": "command",
        "command": "jq -r '.tool_input.file_path // .tool_response.filePath' | grep -E '\\.(ts|js)$' && npm test || true"
      }]
    }]
  }
}
```


## Constructing a Hook (with verification)

Given an event, matcher, target file, and desired behavior, follow this flow. Each step catches a different failure class — a hook that silently does nothing is worse than no hook.

1. **Dedup check.** Read the target file. If a hook already exists on the same event+matcher, show the existing command and ask: keep it, replace it, or add alongside.

2. **Construct the command for THIS project — don't assume.** The hook receives JSON on stdin. Build a command that:
   - Extracts any needed payload safely — use `jq -r` into a quoted variable or `{ read -r f; ... "$f"; }`, NOT unquoted `| xargs` (splits on spaces)
   - Invokes the underlying tool the way this project runs it (npx/bunx/yarn/pnpm? Makefile target? globally-installed?)
   - Skips inputs the tool doesn't handle (formatters often have `--ignore-unknown`; if not, guard by extension)
   - Stays RAW for now — no `|| true`, no stderr suppression. You'll wrap it after the pipe-test passes.

3. **Pipe-test the raw command.** Synthesize the stdin payload the hook will receive and pipe it directly:
   - `Pre|PostToolUse` on `Write|Edit`: `echo '{"tool_name":"Edit","tool_input":{"file_path":"<a real file from this repo>"}}' | <cmd>`
   - `Pre|PostToolUse` on `Bash`: `echo '{"tool_name":"Bash","tool_input":{"command":"ls"}}' | <cmd>`
   - `Stop`/`UserPromptSubmit`/`SessionStart`: most commands don't read stdin, so `echo '{}' | <cmd>` suffices

   Check exit code AND side effect (file actually formatted, test actually ran). If it fails you get a real error — fix (wrong package manager? tool not installed? jq path wrong?) and retest. Once it works, wrap with `2>/dev/null || true` (unless the user wants a blocking check).

4. **Write the JSON.** Merge into the target file (schema shape in the "Hook Structure" section above). If this creates `.claude/settings.local.json` for the first time, add it to .gitignore — the Write tool doesn't auto-gitignore it.

5. **Validate syntax + schema in one shot:**

   `jq -e '.hooks.<event>[] | select(.matcher == "<matcher>") | .hooks[] | select(.type == "command") | .command' <target-file>`

   Exit 0 + prints your command = correct. Exit 4 = matcher doesn't match. Exit 5 = malformed JSON or wrong nesting. A broken settings.json silently disables ALL settings from that file — fix any pre-existing malformation too.

6. **Prove the hook fires** — only for `Pre|PostToolUse` on a matcher you can trigger in-turn (`Write|Edit` via Edit, `Bash` via Bash). `Stop`/`UserPromptSubmit`/`SessionStart` fire outside this turn — skip to step 7.

   For a **formatter** on `PostToolUse`/`Write|Edit`: introduce a detectable violation via Edit (two consecutive blank lines, bad indentation, missing semicolon — something this formatter corrects; NOT trailing whitespace, Edit strips that before writing), re-read, confirm the hook **fixed** it. For **anything else**: temporarily prefix the command in settings.json with `echo "$(date) hook fired" >> /tmp/claude-hook-check.txt; `, trigger the matching tool (Edit for `Write|Edit`, a harmless `true` for `Bash`), read the sentinel file.

   **Always clean up** — revert the violation, strip the sentinel prefix — whether the proof passed or failed.

   **If proof fails but pipe-test passed and `jq -e` passed**: the settings watcher isn't watching `.claude/` — it only watches directories that had a settings file when this session started. The hook is written correctly. Tell the user to start a new session so the new settings load. You can't do this yourself.

7. **Handoff.** Tell the user the hook is live (or needs a new session per the watcher caveat), and that they can review, edit, or disable it later in the settings file you wrote. The UI only shows "Ran N hooks" if a hook errors or is slow — silent success is invisible by design.


## Example Workflows

### Adding a Hook

User: "Format my code after Claude writes it"

1. **Clarify**: Which formatter? (prettier, gofmt, etc.)
2. **Read**: `.claude/settings.json` (or create if missing)
3. **Merge**: Add to existing hooks, don't replace
4. **Result**:
```json
{
  "hooks": {
    "PostToolUse": [{
      "matcher": "Write|Edit",
      "hooks": [{
        "type": "command",
        "command": "jq -r '.tool_response.filePath // .tool_input.file_path' | { read -r f; prettier --write \"$f\"; } 2>/dev/null || true"
      }]
    }]
  }
}
```

### Adding Permissions

User: "Allow npm commands without prompting"

1. **Read**: Existing permissions
2. **Merge**: Add `Bash(npm *)` to allow array
3. **Result**: Combined with existing allows

### Environment Variables

User: "Set DEBUG=true"

1. **Decide**: User settings (global) or project settings?
2. **Read**: Target file
3. **Merge**: Add to env object
```json
{ "env": { "DEBUG": "true" } }
```

## Common Mistakes to Avoid

1. **Replacing instead of merging** - Always preserve existing settings
2. **Wrong file** - Ask user if scope is unclear
3. **Invalid JSON** - Validate syntax after changes
4. **Forgetting to read first** - Always read before write

## Troubleshooting Hooks

If a hook isn't running:
1. **Check the settings file** - Read ~/.claude/settings.json or .claude/settings.json
2. **Verify JSON syntax** - Invalid JSON silently fails
3. **Check the matcher** - Does it match the tool name? (e.g., "Bash", "Write", "Edit")
4. **Check hook type** - Is it "command", "prompt", or "agent"?
5. **Test the command** - Run the hook command manually to see if it works
6. **Use --debug** - Run `claude --debug` to see hook execution logs

## All Settings
Every top-level key of settings.json, with the start of its description. Before you write a key whose exact shape is not shown above, Read `schema/<key>.json` in this skill's base directory (for example `schema/sandbox.json`): it holds the key's full description and JSON schema, nested keys included. Read only the keys you need. The directory does not survive a resume: if a Read fails, load this skill again for a new one.
- $schema: JSON Schema reference for Claude Code settings
- apiKeyHelper: Path to a script that outputs authentication values
- proxyAuthHelper: Shell command that outputs a Proxy-Authorization header value (EAP)
- awsCredentialExport: Path to a script that exports AWS credentials
- awsAuthRefresh: Path to a script that refreshes AWS authentication
- gcpAuthRefresh: Command to refresh GCP authentication (e.g., gcloud auth application-default lo…
- processWrapper: Corporate launcher argv prefix for the background-agent supervisor, the session…
- policyHelper: Executable that computes managed settings at startup. Honored only from admin-c…
- fileSuggestion: Custom file suggestion configuration for @ mentions
- respectGitignore: Whether file picker should respect .gitignore files (default: true). Note: .ign…
- cleanupPeriodDays: Number of days to retain chat transcripts before automatic cleanup (default: 30…
- desktopSessionCleanupPeriodDays: Retention ceiling in days for session transcripts created or last written by a …
- syncClaudeAiSkills: Set to false to turn off syncing of the skills you have enabled on claude.ai. I…
- syncClaudeAiPlugins: Set to false to turn off syncing of the plugins you have enabled on claude.ai. …
- skillListingMaxDescChars: Per-skill description character cap in the skill listing sent to Claude (defaul…
- skillListingBudgetFraction: Fraction of the context window (in characters) reserved for the skill listing s…
- wslInheritsWindowsSettings: When set to true in either admin-only Windows source — the HKLM SOFTWARE/Polici…
- env: Environment variables to set for Claude Code sessions
- attribution: Customize attribution text for commits and PRs. Each field defaults to the stan…
- attributionProject: The claude.ai Project this session names for your organization's usage reports:…
- attributionProjectPolicy: Your organization's default for attributionProject. Only honored from managed s…
- includeCoAuthoredBy: Deprecated: Use attribution instead. Whether to include Claude's co-authored by…
- includeGitInstructions: Include built-in commit and PR workflow instructions in Claude's system prompt …
- permissions: Tool usage permissions configuration
- model: Override the default model used by Claude Code
- fallbackModel: Fallback model(s) tried in order when the primary model is overloaded or unavai…
- availableModels: Allowlist of models that users can select. Accepts family aliases ("opus" allow…
- enforceAvailableModels: When true and availableModels is a non-empty array, the Default model selection…
- availableModelsMatch: How availableModels entries match model IDs. "prefix" (the default) lets an ent…
- deniedModels: Models users cannot select, even when availableModels allows them. A family ali…
- modelOverrides: Override mapping from Anthropic model ID (e.g. "claude-opus-4-6") to provider-s…
- modelPicker: Curate the /model picker: an ordered list of models with your own labels, indep…
- modelPricing: Price usage at your organization's contracted rates instead of list price. Affe…
- enableAllProjectMcpServers: Whether to automatically approve all MCP servers in the project
- enabledMcpjsonServers: List of approved MCP servers from .mcp.json
- disabledMcpjsonServers: List of rejected MCP servers from .mcp.json
- disableClaudeAiConnectors: When true in any settings source, claude.ai MCP cloud connectors are not auto-f…
- skillOverrides: Per-skill listing overrides keyed by skill name. "name-only" lists the skill wi…
- disableBundledSkills: Disable the skills and workflows that ship with Claude Code: bundled skills and…
- disableDirectMcpSkills: When true in managed settings, Claude Code lists and loads no skill of an MCP s…
- managedMcpServers: MCP servers the organization provides to every user, keyed by server name, each…
- allowedMcpServers: Enterprise allowlist of the MCP servers users may use. Governs servers users ad…
- deniedMcpServers: Enterprise denylist of MCP servers that are explicitly blocked. If a server is …
- hooks: Custom commands to run before/after tool executions
- worktree: Git worktree configuration: the CLI --worktree flag, EnterWorktree and agent is…
- disableAllHooks: Disable all hooks and statusLine execution: the hooks defined in settings files…
- disableReplyCheck: Disable the reply check in Claude Tag sessions on a self-hosted runner. The che…
- disableAgentView: Disable agent view (`claude agents`, `--bg`, /background, the on-demand daemon)…
- disableRemoteControl: Disable Remote Control (claude.ai/code, `claude remote-control`, `--remote-cont…
- disableWorkflows: Disable the Workflows feature. Code Review on pull requests and /ultrareview ru…
- disableArtifact: Deprecated: use enableArtifact: false. Still honored — true turns Artifacts off…
- enableArtifact: Turn Artifacts on or off. Off in any of managed, --settings, or user settings w…
- enableWorkflows: Enable or disable the Workflows feature for this user. Unset = default by plan …
- workflowSizeGuideline: Advisory size guideline for the dynamic workflows Claude writes: "small" aims f…
- workflowKeywordTriggerEnabled: Enable the "ultracode" keyword trigger: including the keyword in a prompt opts …
- disableSkillShellExecution: Disable inline shell execution in skills and custom slash commands from user, p…
- disableWindowsBashCommandSplit: Windows only. Set to true to keep every Bash command in a single argument to ba…
- defaultShell: Default shell for input-box ! commands. Defaults to 'bash' on all platforms (no…
- bashEditDiffEnabled: Whether the Bash tool shows a diff of the files a Bash command changed (PostToo…
- bashOutputMaxChars: How many characters of a successful Bash or PowerShell command's output Claude …
- taskOutputMaxChars: Deprecated: no longer has any effect (the TaskOutput tool was removed). Read a …
- respondToBashCommands: Whether Claude responds after an input-box ! bash command runs. Set to false to…
- allowManagedHooksOnly: When true (and set in managed settings), only hooks from managed settings and f…
- allowedHttpHookUrls: Allowlist of URL patterns that HTTP hooks may target. Supports * as a wildcard …
- httpHookAllowedEnvVars: Allowlist of environment variable names HTTP hooks may interpolate into headers…
- allowManagedPermissionRulesOnly: When true (and set in managed settings), permission rules from user, project, l…
- allowManagedMcpServersOnly: When true (and set in managed settings), allowedMcpServers is only read from ma…
- desktopMcpServersListScope: Claude desktop app only. Where your allow list and deny list apply to MCP serve…
- allowAllClaudeAiMcps: When true (and set in managed settings), claude.ai cloud MCP connectors load al…
- allowClaudeInChromeWithManagedMcp: When true (and set in device managed settings: MDM, the managed-settings.json f…
- strictPluginOnlyCustomization: When set in managed settings, blocks non-plugin customization sources for the l…
- statusLine: Custom status line display configuration
- prUrlTemplate: URL template for PR links in the footer link badges and inline messages. The de…
- footerLinksRegexes: Extra clickable footer badges that appear when a regex matches turn output (too…
- subagentStatusLine: Deprecated: still works, and will stop working in a future release. Custom per-…
- enabledPlugins: Enabled plugins using plugin-id@marketplace-id format. Example: { "formatter@an…
- prependPlugins: Managed plugins (plugin@marketplace ids that managed enabledPlugins sets true) …
- appendPlugins: Managed plugins (plugin@marketplace ids that managed enabledPlugins sets true) …
- extraKnownMarketplaces: Additional marketplaces to make available for this repository. Typically used i…
- additionalMarketplaces: Alias for extraKnownMarketplaces: this key is read exactly as if it were spelle…
- strictKnownMarketplaces: Enterprise strict list of allowed marketplace sources. When set in managed sett…
- allowedMarketplaces: Alias for strictKnownMarketplaces (managed settings only): this key is read exa…
- blockedMarketplaces: Enterprise blocklist of marketplace sources. When set in managed settings, thes…
- disableCommandPluginSources: Controls the `command` plugin source, whose plugin directory is produced by run…
- disableSideloadFlags: When true (and set in managed settings), rejects the --plugin-dir, --plugin-url…
- pluginSuggestionMarketplaces: Marketplace names whose plugins may surface as contextual install suggestions (…
- forceLoginMethod: Force a specific login method: "claudeai" for a Claude subscription (individual…
- forceLoginGatewayUrl: Cloud gateway URL to pre-fill during login, alongside forceLoginMethod: "gatewa…
- gatewayInternalNetworks: IPv4 CIDR blocks (at most 4, each /8 to /32, not overlapping) your Cloud gatewa…
- parentSettingsBehavior: Controls whether the SDK parent tier (Options.managedSettings / --managed-setti…
- managedSourcesBehavior: Controls how the managed settings sources compose. "first-wins" (default): the …
- forceLoginOrgUUID: Organization UUID to require for OAuth login. Accepts a single UUID string or a…
- allowNestedModelAccessUnderForceLogin: Self-hosted runner hosts only. Set to true to let a Claude Code started by a ru…
- allowedProviders: Managed settings only (managed-settings.json, MDM, or server-managed). The API …
- forceRemoteSettingsRefresh: When set in managed settings, the CLI blocks startup until remote managed setti…
- otelHeadersHelper: Path to a script that outputs OpenTelemetry headers
- outputStyle: Controls the output style for assistant responses
- viewMode: Default transcript view mode on startup
- language: Preferred language for Claude responses and voice dictation (e.g., "japanese", …
- skipWebFetchPreflight: Skip the WebFetch blocklist check for enterprise environments with restrictive …
- sandbox: enabled, failIfUnavailable, autoAllowBashIfSandboxed, allowUnsandboxedCommands,…
- feedbackSurveyRate: Probability (0–1) that the session quality survey appears when eligible. 0.05 i…
- feedbackDrafts: Model-drafted feedback (the SendFeedback tool). "notify" (default) shows a one-…
- spinnerTipsEnabled: Whether to show tips in the spinner
- spinnerVerbs: Customize spinner verbs. mode: "append" adds verbs to defaults, "replace" uses …
- spinnerTipsOverride: Add your organization's own tips to the spinner tip rotation. tips: strings or …
- syntaxHighlightingDisabled: Whether to disable syntax highlighting in diffs
- maxProseWidth: Maximum width, in terminal columns, of the prose in Claude's responses (paragra…
- spellcheck: Underline misspelled words in the prompt input as you type, using an installed …
- terminalTitleFromRename: Whether /rename updates the terminal tab title (defaults to true). Set to false…
- promptCacheTtl: Prompt cache TTL for the main conversation (interactive, -p and SDK turns, plus…
- subagentPromptCacheTtl: Prompt cache TTL for everything outside the main conversation — subagents, work…
- alwaysThinkingEnabled: When false, thinking is disabled. When absent or true, thinking is enabled auto…
- effortLevel: Persisted effort level for supported models.
- maxEffortLevel: Maximum effort level. Anything above it (an /effort or /model pick, --effort, C…
- modelSettings: Per-model settings keyed by canonical model name.
- ultracode: Enable ultracode for the session: standing dynamic-workflow orchestration at an…
- autoCompactWindow: Auto-compact window size
- advisorModel: Advisor model for the server-side advisor tool.
- fastMode: When true, fast mode is enabled. When absent or false, fast mode is off. On Ver…
- fastModePerSessionOptIn: When true, fast mode does not persist across sessions. Each session starts with…
- promptSuggestionEnabled: When false, prompt suggestions are disabled. When absent or true, prompt sugges…
- emojiCompletionEnabled: When false, the :emoji: shortcode typeahead (the suggestion popup and the :name…
- showClearContextOnPlanAccept: When true, the plan-approval dialog offers a "clear context" option. Defaults t…
- askUserQuestionTimeout: Idle time before Claude's questions in the terminal auto-continue with any answ…
- dialogExpiry: Max time a permission/user dialog forwarded to a remote client stays parked awa…
- agent: Name of an agent (built-in or custom) to use for the main thread. Applies the a…
- companyAnnouncements: Company announcements to display at startup (one will be randomly selected if m…
- pluginConfigs: Per-plugin configuration including MCP server user configs, keyed by plugin ID …
- remote: Cloud session configuration
- autoUpdatesChannel: Release channel for auto-updates (latest or stable)
- minimumVersion: Minimum version to stay on - prevents downgrades when switching to stable chann…
- requiredMinimumVersion: Minimum Claude Code version required to start. If the running version is older,…
- requiredMaximumVersion: Maximum Claude Code version allowed to start. If the running version is newer, …
- downloadsMirrorUrl: Anthropic-run mirror from which native installs download Claude Code releases (…
- plansDirectory: Custom directory for plan files, relative to project root. If not set, defaults…
- tui: Terminal UI renderer. "fullscreen" uses the flicker-free alt-screen renderer wi…
- voice: Voice mode settings (hold-to-talk / tap-to-toggle dictation)
- channelsEnabled: Managed-org opt-in for channel notifications (MCP servers with the claude/chann…
- allowedChannelPlugins: Managed-org allowlist of channel plugins. When set, replaces the default Anthro…
- prefersReducedMotion: Reduce or disable animations for accessibility (spinner shimmer, flash effects,…
- timeFormat: Clock format for times shown in the UI: "auto" (default, follows the locale), "…
- timeZone: IANA time zone for times shown in the UI, e.g. "UTC" or "Europe/Dublin". Defaul…
- autoMemoryEnabled: Enable auto-memory for this project. When false, Claude will not read from or w…
- autoMemoryDirectory: Custom directory path for auto-memory storage. Supports ~/ prefix for home dire…
- autoDreamEnabled: Enable background memory consolidation (auto-dream). When set, overrides the se…
- showThinkingSummaries: Request API-side thinking summaries and show them in the conversation and in th…
- skipDangerousModePermissionPrompt: Whether the user has accepted the bypass permissions mode dialog
- disableAutoMode: Disable auto mode
- sshConfigs: SSH connection configurations for remote environments. Typically set in managed…
- sshHostCommands: SSH connections in Claude Desktop whose host comes from a command. A list of en…
- claudeMd: CLAUDE.md-style instructions injected as organization-managed memory. Only hono…
- claudeMdExcludes: Glob patterns or absolute paths of CLAUDE.md files to exclude from loading. Pat…
- pluginTrustMessage: Custom message to append to the plugin trust warning shown before installation.…
- theme: Color theme for the UI
- editorMode: Key binding mode for the prompt input
- keybindingFlavor: Deprecated: no longer has any effect. The prompt's word-editing keys always fol…
- vimInsertModeRemaps: Vim INSERT-mode key-sequence remaps, e.g. {"jj": "<Esc>"}. Each key is exactly …
- verbose: Show full tool output instead of truncated summaries
- preferredNotifChannel: Preferred OS notification channel
- autoCompactEnabled: Automatically compact conversation when context fills
- precomputeCompactionEnabled: Precompute the compaction summary in the background before it is needed. Only a…
- idleCompaction: Set to false to stop Claude Code from compacting a long conversation while the …
- switchModelsOnFlag: When safeguards flag a message, automatically switch to a different model to ke…
- autoContinueAtUsageLimit: When a claude.ai usage limit stops your session, wait for the limit to reset an…
- autoScrollEnabled: Auto-scroll the conversation view to bottom (fullscreen mode only)
- wheelScrollAccelerationEnabled: Ramp mouse-wheel scroll speed during fast scrolls (fullscreen mode only)
- fileCheckpointingEnabled: Snapshot files before edits so /rewind can restore them. In a session an SDK st…
- showTurnDuration: Show "Cooked for Nm Ns" after each assistant turn
- showMessageTimestamps: Stamp each message with its arrival time
- terminalProgressBarEnabled: Emit OSC 9;4 progress sequences during long operations
- todoFeatureEnabled: Enable the todo / task tracking panel
- teammateMode: How spawned teammates execute (tmux, iterm2, in-process, auto)
- remoteControlAtStartup: Start Remote Control bridge automatically each session
- isolatePeerMachines: Require explicit approval before SendMessage can reach a peer session on anothe…
- daemonColdStart: When no background service is running: 'transient' spawns one for this login se…
- crossSessionInbound: Inbound cross-session peer messages (SendMessage from your other sessions): 'ac…
- autoUploadSessions: Mirror local sessions to claude.ai as view-only (no remote control)
- inputNeededNotifEnabled: Push to mobile when a permission prompt or question is waiting
- agentPushNotifEnabled: Allow Claude to push proactive mobile notifications
- skipAutoPermissionPrompt: Whether the user has accepted the auto mode opt-in dialog
- useAutoModeDuringPlan: Whether plan mode uses auto mode semantics when auto mode is available (default…
- autoMode: Auto mode classifier prompt customization
- disableDeepLinkRegistration: Prevent claude-cli:// protocol handler registration with the OS
- voiceEnabled: Enable voice mode (hold-to-talk dictation)
- defaultView: Default transcript view: chat (SendUserMessage checkpoints only) or transcript …
- axScreenReader: Render screen-reader friendly output (flat text, no decorative borders or anima…
