# Security model

This page tells you what Tomorrow Code protects, how, and where the protection stops, so you can decide how much to let agents do on a machine you care about.

An agent is a program that runs commands a model chooses. The model can be wrong, and it can be steered by text it reads: an issue body, a web page, a file in a cloned repository. tmrw puts layers between those choices and your machine: permission rules decide what may run, a sandbox confines shell commands, secrets are kept out of the model's sight, and every remote access needs a paired device. None of these layers makes an agent safe on its own.

## Threat model

| tmrw is designed to limit | How |
| --- | --- |
| A shell command that writes outside the project or reaches an unknown host | The Bash sandbox: read-only host, writable project, network only through a filtering proxy. |
| A model steered by content from outside (web, MCP, issues) | Outside content is marked; a call that could send data out after reading it goes to the judge or to you until your next prompt. |
| A cloned repository that loosens your settings | A project file can tighten the sandbox and the permissions, never loosen them, and cannot start a session in `bypassPermissions`. Its hooks and MCP servers are listed for your approval in the terminal before they run. |
| Secrets leaking into the model, the screen or the journal | Tool output is scanned and known secret formats are masked before anyone sees them. |
| Another user of the machine, or a web page, driving your agents | The daemon socket admits only your uid; the web server listens on `127.0.0.1` only, checks `Host` and `Origin`, and needs a paired device. |
| A tampered update | Releases are signed; `tmrw update` and the daemon's updater refuse a binary whose signature does not verify. |

| tmrw does not protect against | Why |
| --- | --- |
| Code that runs as you outside the sandbox | Hooks, MCP servers, LSP servers and the `statusLine` command run with your rights, as in Claude Code. File tools (Read, Edit, Write) are governed by permission rules, not by the sandbox. |
| Choices you make | `bypassPermissions`, `autoAllowBashIfSandboxed`, `excludedCommands`, broad `allow` rules and `sandbox.enabled: false` remove protections by design. |
| Anyone who already runs code as your user, or as root | They can read the token files and the journal like you can. |
| A kernel or `bwrap` escape | The sandbox relies on Linux namespaces and seccomp. |
| What you send to model providers | Prompts, files the agent reads and tool results go to the provider you configured. |
| A paired device that is lost or stolen | It has full control of the daemon, including terminals, until you revoke it. |
| Prompt injection in general | The untrusted-content gate narrows the paths out; it does not make the model ignore what it reads. |

Tomorrow Code runs on Linux only (x86_64 and aarch64). The sandbox is Linux-specific; there is no sandbox on other systems.

## Permissions and policy

Every tool call goes through one policy, in the syntax of Claude Code's permissions, so an existing `settings.json` keeps its meaning. The rules come from your user settings, the project settings, the local settings and the command line, and from Codex's `.rules` files when you have some.

A call is evaluated in this order:

1. If any `deny` rule matches, it is refused.
2. Else, if any `ask` rule matches, you are asked.
3. Else, if an `allow` rule or the permission mode allows every part of it, it runs.
4. Else, you are asked.

A Bash command is parsed with tree-sitter-bash and split into every command it runs (`&&`, `||`, `;`, pipes, `&`, `$()`, backticks, subshells, loop bodies) plus every file it redirects to. Each part must pass. A command that does not parse becomes a question. A rule that cannot be evaluated is never lenient: a `deny` or `ask` rule then covers the whole tool, an `allow` rule covers nothing.

### Permission modes

| Mode | When no rule decides |
| --- | --- |
| `default` | Reads inside the working directories run; everything else asks. |
| `acceptEdits` | File edits inside the working directories run too; Bash still asks unless a rule allows it. |
| `plan` | Like `default`, and every change is held until a plan is approved. |
| `dontAsk` | What would ask is refused. |
| `bypassPermissions` | Everything runs except what a `deny` or `ask` rule names and the checks below. |

The `autonomy` setting is a preset of these modes (`cautious`, `balanced`, `autonomous`). See [Autonomous work](../guides/autonomous-work.md#autonomy-levels).

### What every mode still asks

- **Protected paths.** Changing a project's `.claude`, `.tmrw`, `.agents`, `.mcp.json`, `.env` and `.env.*` files, `.git/hooks`, `.git/config`, `.vscode`, `.idea`, the shell startup files, and your `~/.claude`, `~/.claude.json`, `~/.agents` and `~/.config/tmrw` asks, whatever an `allow` rule says. These files run or configure code with more rights than the sandbox. In `bypassPermissions` the file tools skip this check, but the sandbox still keeps them read-only for Bash.
- **Credential files.** Reading `.env` files, keys (`~/.ssh`, `.pem`, `.key`) and credential stores (`~/.aws`, `.credentials.json`, `auth.json`, `accounts.json`, `.netrc`, keyrings, `pass`, `.tfstate`) asks, unless a rule names the file itself. Not in `bypassPermissions`.
- **The decision boundary.** The `boundary` setting lists rules that only a person lets run, in every mode, `bypassPermissions` included. By default: `gh pr merge`, and the commands that add a dependency (`cargo add`, `npm install`, `pnpm add`, `yarn add`, `bun add`, `pip install`, `uv add`, `poetry add`, `go get` and their aliases). A project can only add to it.
- **Irreversible commands.** `rm` outside the working directories and `/tmp`, a forced push, deleting a protected branch, SQL that drops or empties, `terraform destroy` and `kubectl delete` ask in every mode.
- **Leaving the sandbox.** A command with `dangerouslyDisableSandbox` always asks a person, never a hook or the judge, and is refused in `-p`.

In `tmrw -p` nobody can answer, so a question becomes a refusal.

### The judge and outside content

A call that no rule settles can go to a judge before it reaches you: by default the small model of the session's provider. Only your own `tmrw.jsonc` sets it, under `judge.mode`:

| `judge.mode` | Effect |
| --- | --- |
| `off` | No judge. |
| `shadow` (default) | The judge runs beside your question and its opinion is journaled; it decides nothing. |
| `on` | An approval lets the call run, a refusal blocks it, a referral puts the question to you with the judge's opinion. A judge that fails or times out never grants anything. |

What `WebFetch`, `WebSearch` and MCP servers bring in is treated as outside content. Once a turn has read some, a call that could send something out (an MCP tool that reaches the outside world and is not read-only, an outgoing network command, a write outside the working directories, a fetch to a host the session had not reached before) goes to the judge or to you until your next prompt.

### Trusting a folder

A folder brings what runs without asking: hooks, MCP servers, helpers, `allow` rules, added directories, enabled plugins. In the terminal, a folder you never trusted shows all of them on one screen first. Once you trust it, tmrw stores a fingerprint of that list and asks again only when it changes, showing the changes alone. `tmrw -p` runs everything, as `claude -p` does, and lists what ran without approval in its `system/init` line.

`tmrw audit` lists the security decisions of your sessions: rules applied, sandbox refusals, judge opinions, masked secrets and outside content.

## The sandbox

The sandbox confines Bash and Monitor commands. It is a Rust port of the design of `srt`, Claude Code's sandbox runtime, and reads the same `sandbox` settings.

It is on by default. Only your user settings (`~/.claude/settings.json` or `~/.config/tmrw/tmrw.jsonc`) can turn it off with `sandbox.enabled: false`.

### What a sandboxed command sees

| Area | Inside the sandbox |
| --- | --- |
| Processes | New user, PID and IPC namespaces (`bwrap --unshare-user --unshare-pid --unshare-ipc`), a new session, killed with its parent. |
| Files | The host filesystem mounted read-only. Writable: the working directory, added directories, `/tmp` and the `allowWrite` paths of your user settings. Protected paths stay read-only even inside writable roots. `denyRead` paths are hidden. |
| Network | An empty network namespace. The only way out is a proxy on the host, reached through a relay on `127.0.0.1:3128` (HTTP) and `127.0.0.1:1080` (SOCKS5), with `HTTP_PROXY` and `ALL_PROXY` set. A tool that ignores them fails instead of reaching the network. |
| System calls | A seccomp filter refuses Unix and VSOCK sockets (so there is no way around the proxy), `ptrace`, `process_vm_readv`/`writev`, `io_uring`, the mount family, `pivot_root`, `kexec_load`, `open_by_handle_at`, and new namespaces (`unshare`, `setns`, `clone` with `CLONE_NEW*`) unless `allowNestedUserNamespaces` is set. |
| Memory | With `CLAUDE_CODE_TOOL_MEMORY_LIMIT`, every command joins one memory cgroup, and the kernel kills a command that goes over it. |
| Environment | With `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` on, or in GitHub Actions unless it is off, commands start without the credentials Claude Code names, the variables whose name says they hold a secret, and those whose value is a URL with a password. Off, they get tmrw's whole environment, as in Claude Code. |

> [!NOTE]
> The host filesystem is readable by default, except tmrw's own token files: `auth.json` and the `accounts/` folder of tmrw's data folder (`~/.local/share/tmrw/`) are hidden from commands unless your user settings list them by exact path in `sandbox.filesystem.allowRead`. To hide other files such as Claude Code's token file or `~/.ssh` from commands, list them in `sandbox.filesystem.denyRead`, or in `sandbox.credentials` to hide a file or unset a variable, or to show commands a placeholder that the proxy swaps for the real value only in requests to the hosts you allow.

### The network proxy

The proxy checks each target before it connects:

1. A host in `sandbox.network.deniedDomains`, or named by a `WebFetch` deny rule, is refused.
2. A host in `allowedDomains`, or named by a `WebFetch(domain:...)` allow rule, goes through.
3. Any other host is a question for the permission mode: you are asked, `dontAsk` refuses, and `bypassPermissions` lets it through. With `sandbox.network.strictAllowlist: true`, it is refused in every mode.

A name that resolves only to local addresses is refused.

### When the sandbox is unavailable

The sandbox needs `bwrap` and unprivileged user namespaces. `tmrw doctor` reports a missing `bwrap`. At startup tmrw runs a real probe; when it fails, Bash runs without the sandbox and a warning says so. Set `sandbox.failIfUnavailable: true` to refuse to run Bash instead. A repository can set that too, since it only tightens.

### A repository tightens, never loosens

A project's settings can turn on what is safer (`failIfUnavailable`, `strictAllowlist`, more `denyRead`, more `deniedDomains`, more `boundary` rules). Turning the sandbox off, `excludedCommands`, `allowWrite`, `allowRead`, `allowAllUnixSockets`, `allowNestedUserNamespaces` and `autoAllowBashIfSandboxed` are read from your user settings only; a project entry that tries is ignored and reported. A project's `additionalDirectories` never become writable by the sandbox.

Bash still asks for permission inside the sandbox, as in Claude Code, until you set `autoAllowBashIfSandboxed` in your own settings.

## Secrets and tokens

| What | Where | Protection |
| --- | --- | --- |
| tmrw's own logins and API keys | `$XDG_DATA_HOME/tmrw/auth.json` (`~/.local/share/tmrw/auth.json`) | A JSON file with mode `0600`, written atomically. Refreshes are serialized across processes by a `.lock` file beside it. |
| Logins shared with other tools | Claude Code's `~/.claude/.credentials.json`, Codex's `~/.codex/auth.json`, Gemini CLI's token file | Read and refreshed in place, because the refresh token is shared with that tool. tmrw keeps the file's mode. |
| The list of named accounts | The account registry, `0600` | Holds no secret: each account points at the file that holds its tokens. |
| API keys from the environment | The variable a compatible endpoint names (`OPENROUTER_API_KEY`, `MISTRAL_API_KEY` and others), `ANTHROPIC_AUTH_TOKEN` for a gateway | Read, never written. `ANTHROPIC_API_KEY`, `GEMINI_API_KEY` and `GOOGLE_API_KEY` are deliberately not read: paying by API key is a choice you make with `tmrw login --api-key`. |
| The GitHub token used for tickets and updates | `gh auth token`, `GH_TOKEN`, `GITHUB_TOKEN` | Asked for when needed, never stored. |

Tokens are stored in plain text in those files, protected by file permissions only; tmrw does not use the system keyring. In memory, a secret is a type that never prints in debug output, logs or error messages.

Tool results are masked before the journal, the screen and the model see them: the tokens of the main providers (Anthropic, OpenAI, Google, AWS, Azure, GitHub, GitLab, Slack, Stripe, npm, PyPI, Hugging Face and others), JWTs, PEM private keys and passwords in URLs keep a readable start and the rest becomes `…[masked]`. An `allow` rule that looks like it holds a secret is kept for the session and never written to a settings file.

## The daemon and the web client

The daemon listens on a Unix socket that only your uid may use; see [Architecture](architecture.md#the-daemon). It opens no TCP port for that socket. Other machines reach it through SSH.

The web server of the daemon listens on `127.0.0.1` only, on port 7420 unless `web.port` says otherwise. To reach it from a phone, you put Tailscale Serve or an SSH tunnel in front of it; see [Web and phone](../guides/web-and-phone.md).

| Rule | Effect |
| --- | --- |
| Host check | A request must name `localhost`, `127.0.0.1`, the machine's Tailscale name, or a name in `web.allowedHosts`. Only your user settings can set `web`; a repository never opens it. |
| Origin check | A request that changes something must carry an `Origin` of that same host. A page of another site, or one that rebinds its name to `127.0.0.1`, is refused. There is no CORS. |
| Pairing | `tmrw web` prints a one-time link, and `tmrw web pair` shows a code and QR code for a phone. A code is 128 random bits, valid five minutes and once. |
| Device token | A paired browser gets a 256-bit token in a cookie that is `HttpOnly`, `SameSite=Strict`, and `Secure` unless the host is local. Only the SHA-256 of codes and tokens is stored, in `0600` files. |
| Scripts | `tmrw web pair --token <name>` prints a token once, for `Authorization: Bearer` on `/api/v1` only. |
| Revocation | A device or script lives until you revoke it: `tmrw web devices` lists them, `tmrw web revoke <name>` removes one. |
| Tailscale Funnel | A request that comes through the public Funnel may only read a `/share/<token>` link. Nothing else is published. |
| Webhooks | `/hooks/<id>` accepts a POST carrying the trigger's own token as a bearer. |

> [!WARNING]
> A paired device can do what you can do in the web client, including opening a shell in a project's terminal. Pair only devices you control, and revoke a lost one at once.

## Signed releases and updates

Every release binary is signed with minisign. The public key is compiled into `tmrw` (`crates/tmrw/minisign.pub`).

| Path | Verification |
| --- | --- |
| `tmrw install`, `tmrw update` | Download the binary and its `.minisig`, verify the signature against the embedded key, and only then replace the binary. |
| The daemon's automatic updates | Check the channel every hour (the first time five minutes after start), download and verify the same way, then switch once no session is in a turn. The previous binary is kept, and a version that fails to start three times is rolled back and never taken again. |
| `release/install.sh` | Verifies the signature when `minisign` is installed. Without it, the first download is trusted on HTTPS, and every later update is verified by `tmrw` itself. |

`autoUpdates: false` or `DISABLE_AUTOUPDATER` freezes the version. See [Updates and releases](../guides/updates-and-releases.md) to pick a channel and verify a download by hand.

## The GitHub Action

The repository's `action.yml` runs `tmrw -p` on an issue or pull request event that contains the trigger phrase (`@tmrw` by default), and replies with a comment.

Before anything else, it asks the GitHub API for the permission of the person who triggered the event, and stops unless it is `admin`, `maintain` or `write`. Someone without write access cannot make it run, even by mentioning `@tmrw`.

Keep in mind:

- The text of the event becomes the prompt. Issue and comment bodies are untrusted text, even from a collaborator who quotes someone else.
- The job runs with the workflow's `GITHUB_TOKEN`. Limit its `permissions:` in your workflow, and use the `allowed_tools` input to narrow what tmrw may call.
- `-p` cannot ask: whatever would ask is refused. In GitHub Actions, commands start with a scrubbed environment unless you turn the scrub off.

See [Headless and CI](../guides/headless-and-ci.md) to set it up.

## Next

- [Autonomous work](../guides/autonomous-work.md): what agents may do alone, and what always waits for you.
- [Settings reference](../reference/settings.md): every permission, sandbox and web setting.
- [Architecture](architecture.md): where each of these layers lives in the code.
