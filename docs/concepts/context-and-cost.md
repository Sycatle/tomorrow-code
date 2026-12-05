# Context and cost

This page explains how Tomorrow Code decides what the model reads on each call, how it keeps the prompt cache warm, how it shows your quotas, and what you can do to spend less.

Most of what a long agent session costs is reading its own history again on every call. Providers bill a cached read at a fraction of the normal input price, and a rewrite of the cached prefix at more than the normal price. tmrw is built around that fact: it keeps the prefix stable, bounds what enters it, and rewrites it only when a calculation says the rewrite pays for itself.

## What the model reads

Each request is laid out from the most stable part to the least stable:

1. **The shared prefix:** the tools, the system prompt and the layer of the model family. It is the same for every session on that model.
2. **The frozen project context:** your `CLAUDE.md` files and the other instructions of the project, written once per session as one message.
3. **The conversation:** your prompts, the model's answers, tool calls and their results.
4. **Reminders at the end:** short system messages (the task list, an effort change), placed after the conversation so they never move the prefix.

What the session sends is a projection of the journal: every message as it was written, with the journaled context edits (bounded outputs, compactions, chapters) replayed over it in order. A resumed session replays the same edits and sends the same bytes, so it reads the same cache entries. See [Architecture](architecture.md#the-journal).

## The prompt cache

On Anthropic models, tmrw places the four cache breakpoints the API allows, longest lifetime first:

| Breakpoint | Covers | Lifetime |
| --- | --- | --- |
| 1 | The end of the shared prefix (tools and system prompt) | 1 hour |
| 2 | The frozen project context | 1 hour |
| 3 | The end of the previous turn | 5 minutes, or 1 hour when the longer entry pays |
| 4 | The end of the conversation | 5 minutes, or 1 hour when the longer entry pays |

Messages are kept as the bytes they were first serialized to, so nothing reorders a key or rewrites a block between two calls. OpenAI models use explicit cache breakpoints where the model offers them; Gemini models use the provider's implicit cache.

The lifetimes follow the same settings and variables as Claude Code: `FORCE_PROMPT_CACHING_5M`, then `CLAUDE_CODE_PROMPT_CACHE_TTL` and `promptCacheTtl` (and their subagent variants), then `ENABLE_PROMPT_CACHING_1H`. With none set, the cost model chooses. The shared prefix and the frozen context live an hour either way.

### What breaks the cache

Each call is compared with the previous one, segment by segment, and a call that read less than expected is given a cause:

| Cause | What happened |
| --- | --- |
| `TtlExpired` | The previous call is older than the entry's lifetime. |
| `ToolsChanged` | The tools differ: everything after them is invalidated. An MCP server that connects, or a plugin you enable, does this. |
| `SystemChanged` | The system prompt or the project context changed. |
| `EffortChanged`, `ToolChoiceChanged`, `ImagesChanged` | A request-level setting changed. tmrw changes effort by a system message instead, which keeps the prefix. |
| `LookbackExceeded` | More was added since the previous call than the API searches back through. |
| `BelowMinimum` | The request is shorter than the least the provider caches. |
| `MessagesChanged`, `PrefixMismatch`, `ModelMismatch` | The history or the model changed under the cache. |

`/context` shows the cache rate of the session and of the last turn, and the cost the cache avoided. The **Capacity** page of the web client shows the cache hit rate day by day.

## The context engine

The engine keeps a session inside its model's window at the least cost. Before each call it weighs three options against the cache reads each would save over the turns ahead: continue as is, clear old tool results, or compact. It does what pays, and journals the calculation. Two thresholds protect the session regardless of cost:

- **The quality zone** starts at 200,000 tokens by default, the size past which a model reads its context less well. Past it, tool output budgets shrink and compaction becomes likelier.
- **The hard ceiling** is 90 % of the window. A conversation that would not fit below it is compacted whatever it costs.

The engine never rewrites what a provider forbids: on models that check the prefix of their preserved thinking, client-side edits are not emitted, and the provider's server-side context features are used instead when the account offers them.

### Tool output is bounded on the way in

A tool result larger than its budget reaches the model as a preview, its head and tail, plus a reference `output:<id>`. The full output stays in the journal. The model reads it back with `Read` or `Grep` on `output:<id>`, with an offset, a limit or a pattern.

| Setting (`context.tool_output`) | Default |
| --- | --- |
| `budget_tokens` | 25,000 tokens; 7,500 for Bash |
| `preview_chars` | 2,000 characters |
| `per_tool` | None, for example `{ "Bash": 5000 }`, in tokens |
| `summarize` | `false`; `true` adds a summary by the small model |

Past the quality zone, budgets shrink, never below 2,000 tokens.

### Compaction

A compaction replaces the older part of the conversation with a summary. It keeps the project context at the head, and carries over as data what a summary might lose: the files read and changed, the state of the task list, your decisions, and the skills the model loaded. The replaced messages stay in the journal.

| Command | Effect |
| --- | --- |
| `/compact [instructions]` | Summarize now; the text after the command tells the summary what to keep. |
| `/autocompact on`, `off`, or a size such as `150k` | Let the engine compact by itself, only at the hard ceiling, or move where the quality zone starts. The `context.autocompact` setting does the same for every session. |
| `/context` | How the context divides (system, tools, project context, skills, messages, tool outputs, thinking), the cache rate and the cost avoided. |

### Cold cleanup

When the cache entry has expired anyway (after a pause, a change of account, or on the first call of a resumed session), a rewrite costs nothing extra. Before that first call, the engine clears old tool results and, if the calculation prefers it, compacts. `context.cold_cleanup` turns this off.

### While you are away: relay and keepalive

A session you leave idle ends its turn with a warm cache. Shortly before the entry expires (90 seconds by default), the engine chooses between three options:

- **Let it expire,** when you are unlikely to come back soon.
- **Keep it warm** with a minimal read of the prefix, at most three times in a row by default (`context.keepalive`).
- **Prepare a relay:** read the warm prefix once more to write a summary, at most twice per absence by default (`context.relay`).

If you come back before the expiry, the session continues and any prepared summary is thrown away. If you come back after it, the engine picks the cheapest of continuing after cleanup, a cold compaction, or a new chapter that starts from the prepared summary. A chapter shows a separator in the conversation; the old chapter stays in the journal, and the model can read it back with `Read` or `Grep` on `chapter:<n>`. Until your second prompt in the new chapter, `/full` or `Ctrl+F` sends the same prompt again with the full history.

The relay and keepalive serve sessions a person comes back to: `tmrw -p` relays nothing and has no `/full`. On a provider whose cache lifetime is unknown, such as the implicit cache of Gemini, there is no ping, relay or lifetime to choose.

## Effort and the Router

### Effort

When you choose no effort level, a table sets the effort of each call by the kind of step and the model family: a failure or the same calls again raise it at once, and a run of successes brings it down only after a few. Effort changes travel as system messages, so they do not break the cache. `/effort` sets a level until you change it.

### The Router

The Router compares, for each step, the expected cost of every pair of model and effort of the provider: the tokens the call would bill given the state of the cache, plus the odds of failure times the cost of redoing it. On a subscription, the currency is your quota, priced higher as its windows fill; on an API key, dollars. The odds are learned per cell from the outcomes the journal counts.

It changes the model only at context boundaries (a new session, a subagent, after a compaction, when the cache is cold), because switching models mid-session reads the whole history again at the write price.

| `router.mode` | Effect |
| --- | --- |
| `shadow` (default) | Calculates and journals each decision; changes nothing. |
| `on` | Applies its choices: the model at boundaries, unless you picked one; the model and effort of subagents (an `Explore` agent on the small model); and it grants or refuses the model's requests for more effort. |
| `off` | Does nothing. |

```sh
tmrw config set router.mode on
tmrw usage --route
```

`tmrw usage` lists tokens, cost and routing per session from the journal; `--route` adds the Router's decisions.

## Quotas, budgets and how tmrw shows them

### Subscription windows

tmrw reads the quota windows a subscription reports with each response: the 5-hour and 7-day windows of a Claude subscription, and the primary and secondary windows of a ChatGPT subscription. It tells an exhausted window apart from a short `429`.

| Where | What you see |
| --- | --- |
| Terminal footer | Gauges for the quota windows and the context window: grey from 70 %, amber from 85 %, red from 95 %. A quota window turns amber as soon as its pace would reach the limit before it resets. |
| `/usage` | Each window of the subscription against the pace that would last it. |
| `/cost`, `/stats` | Tokens and cost of the session; `/stats` adds the cache hit rate and the last 30 days from the journal. |
| Web client | **Accounts** on **Overview** with the windows of each account; **Capacity** with spending per project over 30 days. |
| Autonomous work | A node does not start while a window of your Claude subscription is on pace to hit its limit before it resets. |

With several accounts for one provider, a request moves to the next account in the failover order when a window is exhausted. Turn **Auto switch between accounts** on or off in the web client. See [Models and subscriptions](../guides/models-and-subscriptions.md).

### Budgets

| Control | Effect |
| --- | --- |
| `budget` setting | Dollars at list prices a session spends with its subagents. At 100 % it concludes without tools; at 120 % it stops. The footer shows the cost from 50 %. Goal overrides project, project overrides user. |
| `budget:<usd>` on a ticket | Dollars the autonomous sessions of the ticket spend: a tag on its `- [ ]` line in the backlog file (`- [ ] Export CSV budget:5`), or a label of a GitHub issue. At 80 % the supervisor looks at the pull request; a plan estimated past what is left asks you first. |
| `--max-budget-usd` | The same limit for one `tmrw -p` run. |
| **Stop beyond** | The same limit for one session started from the web client. |

## Spend less

- **Pick the model at the start.** Changing model or fast mode in the middle of a session reads the whole history again at the write price. Start a new session, or let a subagent take the other model.
- **Keep the prefix still.** Adding an MCP server, enabling a plugin or editing `CLAUDE.md` in the middle of a session invalidates the cache. Make those changes between sessions.
- **Come back within the hour, or let the relay work.** A session left warm is cheap to resume; one resumed cold starts from a cleanup or a chapter. `/full` is there when the summary is not enough.
- **Bound noisy commands.** If a build or test command floods the context, lower its budget with `context.tool_output.per_tool`; the model can still read the full output back.
- **Clear between unrelated tasks.** `/clear` starts a fresh conversation. A long conversation on one task is cheaper than one that mixes several.
- **Send exploration to subagents.** A subagent reads the shared prefix from the cache and returns a short report instead of filling your context with search results.
- **Set a budget.** The `budget` setting makes a session conclude before it overspends, and `--max-budget-usd` does the same in scripts.
- **Use idle windows.** Run autonomous goals in `night` mode, and add a second subscription account with auto switch when one window runs out. See [Autonomous work](../guides/autonomous-work.md).
- **Watch the numbers.** `/context` tells you what fills the window and what the cache saved; `tmrw usage` and **Capacity** tell you where the spending goes.

The settings under `context` are listed in the [settings reference](../reference/settings.md).

## Next

- [Models and subscriptions](../guides/models-and-subscriptions.md): accounts, providers and fallback.
- [Architecture](architecture.md): the journal the context is projected from.
- [Autonomous work](../guides/autonomous-work.md): long runs that put these mechanisms to work.
