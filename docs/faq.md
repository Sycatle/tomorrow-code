# FAQ

Short answers to the questions people ask first, with a link wherever the full answer lives.

## The basics

### What is Tomorrow Code?

A coding agent you run on your own machine. The binary is `tmrw`. It is compatible with Claude Code (it reads the same settings, `CLAUDE.md`, hooks, skills, plugins and MCP servers), it works with Claude, ChatGPT, Gemini and local models, and a daemon keeps sessions running in the background, reachable from a web client.

### Is it open source?

No. It is Fair Source, under the Functional Source License (FSL-1.1-ALv2). You may use it, modify it and self-host it, including at work. What the license forbids is offering it, or a substitute for it, as a competing commercial product. Each release becomes Apache 2.0 two years after it is published. The full text is in [`LICENSE`](../LICENSE).

### What does it cost?

The software is free to use under its license. You pay your model providers as you do today: a subscription you already have, API usage per token, or nothing for a local model. To cap spending, use `--max-budget-usd` on a run or the `budget` setting for a session and its subagents; `tmrw usage` and `tmrw stats` show what was spent, at list prices.

### Which models can I use?

Claude through a Claude subscription or an API key, OpenAI models through a ChatGPT subscription or an API key, Gemini through a Google account or an API key, OpenRouter, Mistral and DeepSeek with their keys, and local or self-hosted models through Ollama, LM Studio, vLLM or any OpenAI-compatible server. See [Models and subscriptions](guides/models-and-subscriptions.md).

### Do I need an API key?

No. You can sign in with a subscription you already pay for. tmrw never reads `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `GEMINI_API_KEY` from your environment: per-token billing only happens when you store a key with `tmrw login --api-key`.

### Is it allowed to use my subscription with it?

Each provider's own terms decide, and they apply to you as they do in any other tool. Read them before you connect an account; this FAQ is not legal advice. The ChatGPT and Google logins are marked experimental: they use the public OAuth clients of Codex CLI and Gemini CLI. If a provider refuses a subscription login, tmrw recognizes the refusal and does not retry it; a background session waits in the inbox for you to choose another way, such as an API key or another provider.

## Privacy and data

### Does it send telemetry?

No. tmrw has no analytics and reports nothing to its authors. It contacts the network for what you ask of it:

- the model providers you use;
- GitHub's release API, when you run `tmrw update` or `tmrw install`, and hourly from the daemon while automatic updates are on;
- the web, when the agent uses `WebFetch` or `WebSearch` and your permissions allow it;
- the MCP servers, HTTP hooks, notification webhooks and GitHub integration you configure.

OpenTelemetry export exists, compatible with Claude Code, but it is off unless you set `CLAUDE_CODE_ENABLE_TELEMETRY=1`, and it goes to the collector you name in the `OTEL_*` variables.

### Where is my data stored?

On your machine, in the standard XDG folders:

| What | Where |
|---|---|
| The journal: every session and its messages, in SQLite | `~/.local/share/tmrw/journal.db` (`tmrw db path` prints it) |
| tmrw's own logins, readable only by you | `~/.local/share/tmrw/auth.json`, `~/.local/share/tmrw/accounts/` |
| The account registry (no secrets) and your settings | `~/.config/tmrw/accounts.json`, `~/.config/tmrw/tmrw.jsonc` |
| Logs | `~/.local/state/tmrw/` |

`XDG_DATA_HOME`, `XDG_CONFIG_HOME` and `XDG_STATE_HOME` move them. The journal is kept until you prune it: `tmrw db prune` erases the sessions untouched for 90 days (`--older-than-days` changes it), and `--no-session-persistence` keeps a run out of it. `tmrw uninstall --purge` removes the binary and all these folders.

### Can I read the journal myself?

Yes. `tmrw db query "SELECT …"` runs a read-only SQL query, `tmrw export <session> --format md` writes a session to Markdown, `tmrw audit` lists the security decisions, and `tmrw usage` shows tokens, cost and routing per session.

### Can I use it at work?

The license allows it, including on company machines and servers. Your code and sessions stay on the machines you run it on, apart from what goes to the model providers you choose. Check your employer's rules on AI tools and the terms of the provider accounts you use; if your company buys API access, store that key as a named account with `tmrw login --api-key --account <name>`.

## Platforms and setup

### Does it run on macOS or Windows?

Not yet natively. tmrw runs on Linux, on x86_64 and aarch64. macOS is planned. On Windows, run it inside WSL2. A common setup is a Linux VPS that you reach from any laptop or phone: see [Run it on a VPS](guides/self-host-vps.md).

### Can I keep using Claude Code next to it?

Yes. Both read the same files, and tmrw uses Claude Code's login when it finds one. Rules you approve in tmrw go to its own `.tmrw/tmrw.local.jsonc`, not into your Claude Code files. See [Coming from Claude Code](guides/coming-from-claude-code.md).

### Does it work offline?

With a local model, yes for the model: Ollama, LM Studio or vLLM run on your hardware, and their calls do not leave your network. Tools that reach the internet (`WebFetch`, `WebSearch`, remote MCP servers) still need it, and so does the daemon's hourly update check; set `autoUpdates` to `false` to stop that check.

### How do automatic updates stay safe?

Every release is signed with minisign. `tmrw update` and the daemon download a release, check its signature against the public key built into the binary, and refuse it if the check fails. The daemon checks the channel every hour and swaps the binary only when no session is in the middle of a turn; it keeps the previous binary and rolls back a version that fails to start three times. The installer checks the signature too when `minisign` is installed; without it, the first download relies on HTTPS. To freeze a version, set `autoUpdates` to `false` (or `DISABLE_AUTOUPDATER=1`) and install the version you want with `tmrw install <version>`. See [Updates and releases](guides/updates-and-releases.md).

### Is it safe to let the agent run commands?

Commands run in a bubblewrap sandbox that limits writes to the working directory and the session's worktrees, and filters the network by domain. Claude Code's permission rules and modes apply, and a decision boundary (a merge, a new dependency, `push --force` by default) always asks a person, even in `bypassPermissions`, which never lifts the sandbox. See the [security model](concepts/security-model.md).

## How it compares

### How is it different from Claude Code?

Claude Code is Anthropic's agent for Claude models. tmrw reads Claude Code's configuration and speaks its `-p` stream format, and adds other providers, several accounts with failover, a background daemon, a web client, autonomous work on tickets and a journal of every session. Anthropic's hosted services (claude.ai integrations, cloud sessions) and the Bedrock and Vertex variants are not part of it. [Coming from Claude Code](guides/coming-from-claude-code.md) lists what carries over and what does not.

### How is it different from Codex CLI?

Codex CLI is OpenAI's agent. tmrw accepts its command lines (`tmrw exec`, `tmrw review`, `tmrw resume`, `-a`, `-s`), can use the ChatGPT login Codex CLI already holds, reads `AGENTS.md`, and imports Codex's instructions and MCP servers with `tmrw import codex`. It can also run Codex itself as an executor, through Codex's ACP adapter.

### How is it different from Aider or opencode?

They are separate projects with their own designs; we do not keep a feature comparison of them. For opencode, tmrw accepts the flags of `opencode run` (`tmrw run`) and `opencode auto` (`tmrw auto`), and `tmrw import opencode` brings over its instructions, MCP servers, commands and agents.

### Why Rust?

For a single static binary with no runtime to install, and for the workloads tmrw is built for: many agents in parallel, long sessions, large repositories, and a daemon that runs around the clock. Startup time and memory per session are guarded by a benchmark in the repository ([`bench/perf.sh`](../bench/perf.sh)).

## The project

### How can I contribute?

Open an issue or a discussion on [GitHub](https://github.com/tomorrow-dev/tomorrow-code) before a large change, so we can agree on the approach. The contributing guide, [`CONTRIBUTING.md`](../CONTRIBUTING.md), explains how to build, test and send a pull request.

### Where is the roadmap?

The working backlog is public in [`docs/backlog.md`](backlog.md). It is written in French, as are the internal notes under `docs/internal/`. Native macOS support is planned, and the VS Code extension is in progress.

## Next

- [Getting started](getting-started.md): install and run a first session in five minutes.
- [Coming from Claude Code](guides/coming-from-claude-code.md): keep your setup.
- [Run it on a VPS](guides/self-host-vps.md): the setup that keeps agents working while you are away.
