# Architecture

This page explains how Tomorrow Code is built: the crates, the session loop at its center, the daemon and its clients, and the journal that keeps everything. Read it before you contribute, or when you want to know where a behavior lives.

`tmrw` is one Rust binary built from a Cargo workspace. One idea shapes it: the core is a manager of sessions that you drive only with messages. Commands go in, events come out, and every client (the terminal, the web, scripts, editors) is a client of that same interface.

## The big picture

```mermaid
flowchart LR
    subgraph Clients
        TUI[Terminal client<br/>tmrw-tui]
        Headless[tmrw -p<br/>headless]
        ACP[tmrw acp<br/>Zed and ACP clients]
        App[tmrw app-server<br/>tmrw serve --stdio]
        Web[Web client and phone<br/>tmrw-web]
        API[HTTP API /api/v1<br/>scripts and SDKs]
    end

    subgraph Daemon[tmrw daemon: supervisor]
        Socket[(Unix socket<br/>JSON-RPC 2.0)]
        Jobs[Background sessions<br/>one worker per PTY]
        Engine[Task graph engine<br/>tmrw-work, tmrw-worktree]
    end

    Core[tmrw-core<br/>sessions and agent loop]
    Store[(Journal<br/>SQLite, append-only)]
    Provider[tmrw-provider<br/>Anthropic, OpenAI, Gemini, compatible]
    Tools[tmrw-tools, tmrw-mcp<br/>tools and MCP servers]
    Policy[tmrw-policy, tmrw-sandbox<br/>permissions and sandbox]

    TUI --> Core
    Headless --> Core
    ACP --> Core
    App --> Core
    Web --> Socket
    API --> Socket
    Socket --> Jobs
    Jobs --> Core
    Engine --> Jobs
    Core --> Provider
    Core --> Tools
    Tools --> Policy
    Core --> Store
```

The terminal client and `tmrw -p` run the core in the same process, with no round trip to the daemon, so the first keystroke stays fast. Work that must outlive a terminal runs in the daemon, which every remote client reaches through its socket.

## The core loop: commands in, events out

`tmrw-core` exposes one interface per session: a pair of bounded channels.

- **Commands** go in: a prompt, an interrupt, a compaction, an answer to a decision, a fork, an undo. `Command` is an enum in `crates/tmrw-core/src/lib.rs`.
- **Events** come out: streamed text and thinking, tool calls and results, permission requests, decisions parked and settled, cost, quota, cache and context reports, the end of a turn. `Event` lives in the same file.

`Core::open(id, history)` starts a session on the current tokio runtime from a history read beforehand from the journal, and returns its own `Sender<Command>` and `Receiver<Event>`. Each session has its own channels, so a slow client holds back only its own session. A session stops once its command sender is dropped and its turns are over, or once nobody reads its events.

Both enums serialize to JSON. That is what lets the same messages travel in process, over the daemon's socket, over stdio for `tmrw app-server` and `tmrw serve --stdio`, and over HTTP for the web client. The core can be tested without any interface: send commands, read events. The design is recorded in ADR 0002 (`docs/internal/adr/0002-core-message-interface.md`, in French, like all internal notes).

Inside a turn, the session assembles the request (system prompt, tools, project context, history), streams the model's answer, runs the tool calls it asks for, in parallel when one message holds several, and loops until the model ends the turn. An interrupt reaches the running tools and subagents too.

### Subagents

A subagent is an ordinary session with a history of its own, run by the same loop, and journaled under the session that launched it:

- A subagent from the `Task` tool starts with its own prompt only. Its role opens the conversation after the shared prefix instead of replacing the system prompt, so it still reads the main conversation's tools and project context from the prompt cache.
- A fork (`subagent_type: "fork"`) starts with the launching conversation's history, byte for byte, so it reads the parent's whole prefix from the cache.

Subagents can run in the background, in their own git worktree, and report back when they end.

## The crates

| Crate | Role |
| --- | --- |
| `tmrw` | The binary: CLI and options, the terminal and headless hosts, the daemon, ACP, the app server, channels, remote hosts and teleport, the HTTP API host, updates, the bench. |
| `tmrw-core` | Sessions and the agent loop, subagents, the inbox of decisions, effort and the Router, context decisions, and the planning, supervision and admission of autonomous work. Its only interface is `Command` in, `Event` out. |
| `tmrw-provider` | The model adapters: native Anthropic Messages, OpenAI Responses, Gemini, and OpenAI-compatible Chat Completions. OAuth logins, named accounts, quota headers, prompt cache breakpoints and server-side context features. |
| `tmrw-context` | The context work: model-family profiles, the cost model that decides rewrites, compaction and masking texts, tool output budgets, the relay planner, the context window, prices, roles of subagents. |
| `tmrw-tools` | The core tools, with Claude Code's names and input schemas (Read, Edit, Write, Bash, Grep and the others), lazy LSP, shadow git for undo, and code mode. |
| `tmrw-mcp` | The MCP client: servers declared as in Claude Code, over stdio, streamable HTTP or legacy SSE, their tools exposed as deferred `mcp__<server>__<tool>` tools. |
| `tmrw-repl` | The code mode engine: a QuickJS context with no file system and no network, kept from one call to the next. |
| `tmrw-hooks` | Hooks at the exact protocol of Claude Code: configuration, matchers, handlers, and what the answers of several hooks decide together. |
| `tmrw-policy` | Permissions evaluated as `claude -p` does, permission modes, the decision boundary, the irreversible commands, secret detection, the reading of the `sandbox` settings. |
| `tmrw-sandbox` | The Bash sandbox, ported from Claude Code's sandbox runtime: `bwrap`, seccomp and a filtering network proxy. |
| `tmrw-config` | `tmrw.jsonc` and its schema, Claude Code's settings surfaces, `opencode.json`, the `tomorrow.*` fields, the folders of tmrw. |
| `tmrw-store` | The append-only SQLite journal and its writer thread, plus the projections read from it: work items, the task graph, missions, routes, metrics. |
| `tmrw-tui` | The terminal client, built on ratatui, in English and French. |
| `tmrw-web` | The daemon's web server: axum, the front embedded in the binary, a snapshot then numbered deltas over server-sent events, commands in POST, the HTTP API. |
| `tmrw-web-types` | The wire contract of the web client. The TypeScript types in `web/app/src/gen` are generated from it. |
| `tmrw-work` | Goals, epics and tickets, read from their source: a backlog file or GitHub issues. |
| `tmrw-worktree` | The one service that makes and removes git worktrees: hooks, base ref, sparse paths, the warm pool, overlap of files between agents. |
| `tmrw-schedule` | Scheduled prompts of a session (cron, jitter, expiry), stored as Claude Code keeps them. |
| `tmrw-perf` | A development tool only: the load bench, the hot-path micro-benches and the performance guard. Nothing depends on it. |

Two dependency directions are worth knowing:

- `tmrw-core` defines the `Journal` trait it writes through; `tmrw-store` implements it. The core does not depend on the store.
- `tmrw-sandbox` knows nothing of the policy. It asks a `Gate` about each network target; `tmrw-policy` decides, and the `tmrw` binary wires the two together.

All code follows the object design rules of ADR 0017 (`docs/internal/adr/0017-object-design-and-solid.md`).

## The daemon

`tmrw daemon` is the supervisor of background sessions. One runs per user, held by a lock file. It starts in one of three ways: `tmrw daemon run` in a terminal, the systemd user service installed by `tmrw daemon install`, or on demand when a client needs one.

| What | How |
| --- | --- |
| Transport | JSON-RPC 2.0, one message per line, on a Unix socket in `$XDG_RUNTIME_DIR/tmrw/` (the state folder when that variable is unset). The socket is `0600` in a `0700` folder. |
| Who may connect | Only the daemon's own uid, checked with `SO_PEERCRED` on every connection. Other uids are refused with `EPEERUID`. |
| Versions | A handshake exchanges versions; a client refuses a daemon older than itself. |
| Background sessions | Each one is a `tmrw` worker in a pseudo-terminal the daemon owns. `tmrw attach` opens its terminal, `tmrw logs` prints its recent output, `tmrw stop` stops it. |
| Foreground sessions | A terminal session connects to the daemon in the background, only to publish its state, events and prompts for the web pages. With no daemon, it costs nothing. |
| Remote hosts | No TCP port is opened for the daemon. Another machine reaches it through SSH (`tmrw remote add`, then `ssh <host> tmrw daemon connect`). |
| Work | The daemon reads each project's tickets, runs the task graph of autonomous work and keeps the inbox of decisions. See [Autonomous work](../guides/autonomous-work.md). |
| Updates | The installed service checks for signed releases and restarts on a new one when no session is in a turn. See [Updates and releases](../guides/updates-and-releases.md). |

The daemon also starts the web server, bound to `127.0.0.1` on port 7420 unless `web.port` says otherwise.

## The clients

| Client | Command | Transport | Session runs |
| --- | --- | --- | --- |
| Terminal | `tmrw` | In process | In the same process; the daemon only hears about it. |
| Headless | `tmrw -p` | In process, stdout as text or stream JSON | In the same process. |
| Editors | `tmrw acp` | Agent Client Protocol on stdio | In the same process. |
| App server | `tmrw app-server`, `tmrw serve --stdio` | JSON-RPC 2.0 on stdio | In the same process. |
| Background | `tmrw attach`, `tmrw logs`, `tmrw stop` | The daemon's socket | In a daemon worker. |
| Web and phone | `tmrw web` to pair | HTTP on `127.0.0.1`, server-sent events | In a daemon worker. |
| Scripts | `/api/v1`, token from `tmrw web pair --token` | HTTP with a bearer token | In a daemon worker. |

The web server keeps a projection of the events per page: a snapshot first, then numbered deltas, so a client that reconnects catches up from where it was. See [Headless and CI](../guides/headless-and-ci.md) for `-p`, stream JSON and the HTTP API, and [Web and phone](../guides/web-and-phone.md) for the web client.

## The journal

Everything durable lives in one SQLite database, `journal.db` in `$XDG_DATA_HOME/tmrw` (`~/.local/share/tmrw` by default). `tmrw db path` prints where.

| Property | How |
| --- | --- |
| Append-only | Each message, tool output, context edit, decision, cost and observation is a new row. Views are computed from the rows, never edited in place. |
| One writer | A single writer thread commits by group: a bounded channel of 1,024 rows (a session waits if it is full), up to 512 rows per transaction, an acknowledgment per row. Readers run concurrently. |
| Durability | WAL with `synchronous = NORMAL`: a committed row survives a `kill -9`; a power cut may lose the last ones. |
| Written early | A message is written as soon as it exists: before the model call, or once the answer is complete and before its tools start. |
| Repaired on read | A journal left by a crash may hold a tool call without its result. The history is repaired when it is read, by a pure function, never by rewriting rows, so two resumes send the same prefix. |
| Projections | What the model sees is the messages with the journaled context edits (bounded outputs, compactions, chapters) replayed over them, in order. A resume replays the same edits. |
| Secrets | Tool results are scanned for known token formats, JWTs, private keys and URL passwords, and masked before the journal, the screen and the model see them. |

The journal also holds what autonomous work and measurement need: ticket observations, the task graph, mission ledgers, inbox decisions, cache turns, context and Router decisions, step outcomes. You can query it read-only:

```sh
tmrw db query "SELECT id, cwd FROM sessions ORDER BY created_at DESC LIMIT 5"
```

`tmrw db prune` erases the sessions whose last message is older than a number of days (30 by default); add `--dry-run` to count first.

The design is recorded in ADR 0003 (`docs/internal/adr/0003-append-only-journal.md`).

## Where to start reading

- A command of the core: `crates/tmrw-core/src/lib.rs` (`Command`, `Event`), then `crates/tmrw-core/src/agent.rs` (`Core::open` and the session).
- How the binary builds a session: `crates/tmrw/src/session/`.
- How the daemon serves clients: `crates/tmrw/src/daemon/server.rs` and `protocol.rs`.
- How a request reaches a model: `crates/tmrw-provider/src/anthropic.rs` and the other adapters.
- The commands to build and check: `CLAUDE.md` at the root of the repository.

## Next

- [Security model](security-model.md): the sandbox, the permissions and what they do not cover.
- [Context and cost](context-and-cost.md): how the context engine and the prompt cache work.
- [Autonomous work](../guides/autonomous-work.md): the daemon's engine in practice.
