# Models and subscriptions

Connect every model you already pay for: a Claude subscription, a ChatGPT subscription, a Google account, API keys, and local models served by Ollama, LM Studio, vLLM or any OpenAI-compatible server. Each connection takes a minute or two.

Tomorrow Code talks to each provider natively: the Anthropic Messages API, the OpenAI Responses API (and the Codex backend behind a ChatGPT login), the Gemini API, and Chat Completions for everything else. You pick the model per session, keep several accounts per provider, and let a request move on to the next account when a subscription window runs out.

> [!IMPORTANT]
> Each provider's own terms govern how you may use its subscription or API, including through a third-party tool. Read them before you connect an account. Tomorrow Code does not change what your plan allows, and this page is not legal advice.

## At a glance

| Provider | How to connect | Billing | What it is good for |
|---|---|---|---|
| Claude subscription | `tmrw login`, or nothing if Claude Code is already signed in on this machine | Your plan's 5-hour and 7-day windows | Claude models on a plan you already pay for |
| ChatGPT subscription | `tmrw login --provider openai` (experimental), or reuse a Codex CLI login | Your plan's windows | OpenAI models on a plan you already pay for |
| Google account | `tmrw login --provider gemini` (experimental), or reuse a Gemini CLI login | Your account's Gemini quota | Gemini models without an API key |
| Anthropic, OpenAI or Gemini API key | `tmrw login --provider <name> --api-key --account <name>` | Per token | Pay-as-you-go, CI, a fallback when windows run out |
| OpenRouter, Mistral, DeepSeek | Export the provider's key, call `endpoint/model` | Per token, billed by the provider | Models of many vendors behind one key |
| Ollama, LM Studio | Start the server, call `ollama/<model>` or `lmstudio/<model>` | None | Private, offline work on your own hardware |
| vLLM or any OpenAI-compatible server | Declare it under `endpoints` in `tmrw.jsonc` | Whatever the server charges | Self-hosted models, internal gateways |

## How tmrw picks the provider

The model name decides which provider serves it:

| Model name | Provider |
|---|---|
| `gpt-…`, `codex-…`, `chatgpt-…`, `o3`, `o4-mini` and other `o<digit>…` names | OpenAI |
| `gemini-…` | Google |
| `endpoint/model`, such as `ollama/qwen3:8b` or `openrouter/openai/gpt-5` | The named OpenAI-compatible endpoint |
| Anything else, including `sonnet`, `opus`, `haiku`, `fable`, `best` | Anthropic |

`--provider anthropic|openai|gemini` overrides the guess. `tmrw models` lists the models of each provider that your settings allow.

> [!NOTE]
> Tomorrow Code never reads `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY` or `GOOGLE_API_KEY` on its own. Per-token billing is always an explicit choice: you store a key with `tmrw login --api-key`. The OpenAI-compatible endpoints are the exception, because naming the endpoint in the model is that choice.

## Claude subscription

If Claude Code is signed in on this machine, there is nothing to do: tmrw finds its login in `~/.claude/.credentials.json` and uses it. A token refresh rewrites that same file, so both tools keep working.

To sign in with tmrw's own login instead:

1. Start the login:

   ```sh
   tmrw login
   ```

2. Open the URL it prints, authorize access, and paste the code the browser shows back into the terminal.

The login is kept in `~/.local/share/tmrw/auth.json`, readable only by you. `tmrw logout` forgets it.

## ChatGPT subscription

A ChatGPT login talks to the Codex backend, the one Codex CLI uses, with your plan's windows. If Codex CLI is signed in on this machine (`~/.codex/auth.json`, or `$CODEX_HOME`), tmrw uses that login without any step.

To sign in with tmrw:

1. Start the login:

   ```sh
   tmrw login --provider openai
   ```

2. Open the URL it prints. The browser comes back to `localhost:1455`; when it cannot (a remote shell), paste the code or the whole address the browser shows.

On a machine without a browser, use a one-time code instead:

```sh
tmrw login --provider openai --device-auth
```

Then pick an OpenAI model, for example:

```sh
tmrw --model gpt-5.2-codex
```

> [!NOTE]
> The ChatGPT login is experimental. It uses the public OAuth client of Codex CLI. Which models your plan offers is up to OpenAI.

## Google account (Gemini)

A Google login talks to the Code Assist endpoint that Gemini CLI uses. If Gemini CLI is signed in and keeps its login in `~/.gemini/oauth_creds.json` (or under `$GEMINI_CLI_HOME`), tmrw uses it.

To sign in with tmrw:

1. Start the login:

   ```sh
   tmrw login --provider gemini
   ```

2. Open the URL it prints and authorize access; paste the code if the browser cannot reach this machine.

3. If tmrw reports that the login has no Code Assist project, set your Google Cloud project ID (the string ID, not the number):

   ```sh
   export GOOGLE_CLOUD_PROJECT=my-project-123
   ```

Then pick a Gemini model:

```sh
tmrw --model gemini-3-pro
```

> [!NOTE]
> The Google login is experimental. It uses the public OAuth client of Gemini CLI and an endpoint Google documents for that CLI. When Gemini CLI keeps its login in the system keychain or in encrypted storage (`GEMINI_FORCE_ENCRYPTED_FILE_STORAGE=true`), the file tmrw reads is missing or stale: sign in with `tmrw login --provider gemini` instead.

## API keys

An API key bills per token. Store it under a named account; the key is read from stdin, so it never lands in your shell history.

| Provider | Command |
|---|---|
| Anthropic | `tmrw login --api-key` (tmrw's single login) or `tmrw login --api-key --account <name>` |
| OpenAI | `tmrw login --provider openai --api-key --account <name>` |
| Gemini | `tmrw login --provider gemini --api-key --account <name>` |

For Anthropic, Claude Code's other ways to supply a key also work:

- `apiKeyHelper` in your user `~/.claude/settings.json` (never from a project file): a command that prints the key. Without named accounts, its key comes first.
- `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN` for an LLM gateway, plus `ANTHROPIC_CUSTOM_HEADERS`.
- `forceLoginMethod` in the same user file: `claudeai` refuses `tmrw login --api-key` and ignores `apiKeyHelper`; `console` refuses the subscription login.

`OPENAI_BASE_URL` and `GEMINI_BASE_URL` point the API-key requests of those providers at another server.

## Local models

Ollama and LM Studio are preset endpoints: start the server, then name the model with its endpoint.

### Ollama

1. Pull a model that supports tools:

   ```sh
   ollama pull qwen3:8b
   ```

2. Start a session on it:

   ```sh
   tmrw --model ollama/qwen3:8b
   ```

`tmrw --oss` is a shortcut for `gpt-oss:20b` on Ollama. `--local-provider ollama|lmstudio` sends a bare model name (`--model qwen3:8b`) to that server; the `oss_provider` setting picks the server `--oss` uses.

> [!WARNING]
> Unless the model's Modelfile sets `num_ctx` (or you set `OLLAMA_CONTEXT_LENGTH`), Ollama serves 4,096 tokens of context whatever the model can hold. tmrw reads the window from Ollama and warns you when `num_ctx` is not set. It also warns when a model does not report tool support, since such a model cannot act as an agent.

### LM Studio

Load a model in LM Studio and start its server on the default port (1234), then:

```sh
tmrw --model lmstudio/<model-name>
```

### What changes with a local model

A local endpoint costs nothing and assumes no prompt cache. Small local models get a reduced profile: a short system prompt and six tools (Read, Grep, Glob, Bash, Edit, Write), without subagents or MCP. tmrw also repairs tool-call arguments that small models often break.

## Any OpenAI-compatible server

Declare a server under `endpoints` in your user settings file, `~/.config/tmrw/tmrw.jsonc`, or in a project's `.tmrw/tmrw.jsonc` (the project overrides the user field by field). The name becomes the prefix of the model.

```jsonc
{
  "endpoints": {
    // vLLM on another machine of your network
    "vllm": {
      "base_url": "http://gpu-box:8000/v1",
      "models": ["my-coder-model"]
    },
    // an internal gateway that wants a key
    "gateway": {
      "base_url": "https://llm.example.com/v1",
      "api_key_env": "GATEWAY_API_KEY"
    },
    // the preset Ollama endpoint, moved to another host
    "ollama": { "base_url": "http://gpu-box:11434/v1" }
  }
}
```

Then:

```sh
tmrw --model vllm/my-coder-model
```

| Field | Meaning |
|---|---|
| `base_url` | Required. Requests go to `{base_url}/chat/completions`. |
| `api_key_env` | The environment variable that holds the key, read from nowhere else. Absent: no key is sent. |
| `models` | The models the endpoint serves. Empty: any name is sent as it is. |
| `local` | A server on this machine: no cost, an 8,192-token default context unless the server reports one, and the small-model profile. |
| `cache` | The server caches the prompt prefix by itself and reports it in its usage. |
| `images` | The models read images. Off unless you say so (or Ollama reports `vision`). |
| `short_tool_ids` | The server wants nine-character tool call IDs, as Mistral does. |

The preset hosted endpoints read their key from the environment:

| Endpoint | Variable | Example model |
|---|---|---|
| `openrouter` | `OPENROUTER_API_KEY` | `openrouter/openai/gpt-5` |
| `mistral` | `MISTRAL_API_KEY` | `mistral/<model>` |
| `deepseek` | `DEEPSEEK_API_KEY` | `deepseek/<model>` |

The endpoint name is lowercase letters, digits, `-` or `_`. The full list of setting keys is in the [settings reference](../reference/settings.md).

## Choose the model per session

| Where | How |
|---|---|
| One run | `tmrw --model <name>`, also for `tmrw -p` |
| In a session | `/model` opens the list, `/model <name>` switches for the next turns |
| Every run in your shell | `export TMRW_MODEL=<name>` |
| A project | `"model": "<name>"` in `.tmrw/tmrw.jsonc` or `.claude/settings.json` |

Without any of these, the default is `claude-sonnet-5-5`. Claude Code's aliases work everywhere a model is named: `sonnet`, `opus`, `haiku`, `fable`, `best` (with or without `[1m]`), and `default`. `--effort low|medium|high|xhigh|max` sets the reasoning effort, clamped to what the model accepts; `/effort` changes it in a session.

Claude Code's model settings apply too: `availableModels` restricts what `--model` and `/model` accept, and `modelOverrides` replaces the ID sent for a model.

## Several accounts

Keep as many accounts per provider as you like, for example a personal and a work Claude plan. The registry, `~/.config/tmrw/accounts.json`, holds no secret: only where each account's tokens are.

1. Add a named login for each account:

   ```sh
   tmrw login --account personal
   tmrw login --account work
   ```

   For other providers, add `--provider openai` or `--provider gemini`.

2. Or register the logins other tools already hold, without copying their tokens:

   ```sh
   tmrw auth import
   ```

   Without `--source`, this finds every store in its default place: tmrw's own login, Claude Code's `.credentials.json`, Codex CLI's `auth.json` and Gemini CLI's `oauth_creds.json`. For a Claude Code login under another config directory:

   ```sh
   tmrw auth import --source claude-code --path ~/.config/claude-work --account work
   ```

3. See them, with the default, the failover order and the quota last seen:

   ```sh
   tmrw auth list
   ```

Choose the account a session starts with:

| Where | How |
|---|---|
| One run | `tmrw --account work` |
| Always | `tmrw auth default work` (add `--provider openai` or `--provider gemini` for those) |
| A project | `"account": "work"` in `.tmrw/tmrw.jsonc` |

`tmrw auth status --account work` shows one account in detail; `tmrw auth logout --account work` forgets it. The tokens of a tmrw login are deleted; those of an import stay where they were.

## Quotas and failover

tmrw reads the subscription windows from every response: the 5-hour and 7-day windows of a Claude plan, and the windows the ChatGPT backend reports. It tells an exhausted window from a transient rate limit.

- `/usage` shows each window, how fast it fills and when it would run out at this pace. `/rate-limit-options` shows what you can do when a window is exhausted.
- At 85% then 95% of a window, a session winds down: background commands are refused and the effort drops.
- When an account's window is exhausted, the request moves to the next account of the failover order:

  ```sh
  tmrw auth failover personal work
  ```

  An API-key account bills per token, so it joins the order only when you say so:

  ```sh
  tmrw auth failover personal work api --allow-api-key
  ```

- When every account is exhausted, a session waits for the window to reset and resumes.

`--fallback-model` is a different mechanism, compatible with Claude Code: when a model is overloaded or fails on the server side, the request goes to the next model of the list on the same provider, and the main model is tried again on the next request.

```sh
tmrw --model opus --fallback-model sonnet,haiku
```

### When a provider refuses the subscription

A provider can refuse a subscription login for a client. tmrw recognizes that refusal and does not retry it. In a background session, the work is parked and a decision waits in the inbox of the web client with the ways out: bill an API-key account, store a key with `tmrw login --api-key`, or continue on another provider, whose model first compacts the conversation it takes over.

## The cache-aware router

Switching models mid-conversation throws away the prompt cache: the whole history is read again at the write price. The router is built around that cost. It picks the reasoning effort each turn, which costs nothing in cache, and changes the model only at a context boundary (a new session, a subagent, a compaction, an expired cache), where the cache is cold anyway. On a subscription, it weighs the cost by how full your windows are; on an API key, it counts dollars.

Set its mode under `router` in `~/.config/tmrw/tmrw.jsonc` or a project's `.tmrw/tmrw.jsonc`:

```jsonc
{
  "router": { "mode": "on" }
}
```

| Mode | What it does |
|---|---|
| `off` | Nothing. |
| `shadow` (default) | Computes its choice on every turn and writes it to the journal with its calculation; changes nothing. |
| `on` | Applies the effort it chose when the cache is cold, changes the model at context boundaries, routes subagents, and offers the model a `RequestEffort` tool that it grants or refuses against your budget and windows. |

An effort you force with `/effort` or `--effort` wins over the router. See its decisions per session:

```sh
tmrw usage --route
```

The reasoning behind the router is in [Context and cost](../concepts/context-and-cost.md).

## Next

- [Getting started](../getting-started.md): install and run a first session.
- [Context and cost](../concepts/context-and-cost.md): the prompt cache, the router and quotas in depth.
- [Settings reference](../reference/settings.md): every key of `tmrw.jsonc`.
