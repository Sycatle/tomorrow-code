# Headless mode and CI

Run Tomorrow Code without a terminal: from a script with `tmrw -p`, from GitHub with the `@tmrw` action, from your own code through the daemon's HTTP API and SDKs, or from an editor over ACP.

`tmrw -p` is compatible with `claude -p`: same flags, same output formats, same `stream-json` messages. A script written for Claude Code runs with `claude` replaced by `tmrw`.

## Print mode: `tmrw -p`

Pass the prompt as an argument, or pipe it on stdin when there is no argument:

```sh
tmrw -p "Explain what src/main.rs does"
```

```sh
git diff | tmrw -p
```

The answer streams to stdout and `tmrw` exits when the run ends.

### Output formats

| `--output-format` | What you get |
|---|---|
| `text` (default) | The final answer as plain text. |
| `json` | One JSON object, the `result` of the run. With `--verbose`, every message of the run, as Claude Code prints them. |
| `stream-json` | One JSON object per line as the run goes: `system/init`, then `assistant` and `user` messages, then `result`. Requires `--verbose`, as in Claude Code. |

```sh
tmrw -p "List the TODO comments in src/" --output-format stream-json --verbose \
  | jq -c 'select(.type == "result") | {subtype, total_cost_usd, num_turns}'
```

Options of the stream:

| Flag | Effect |
|---|---|
| `--include-partial-messages` | Chunks of each message as `stream_event` lines, as they arrive. |
| `--include-hook-events` | `hook_started` and `hook_response` lines for every hook. |
| `--input-format stream-json` | Read `user` messages from stdin, one JSON line each; each message is a turn. Text and base64 images (5 MB each) are accepted. |
| `--replay-user-messages` | Print each `user` message read from stdin back on stdout (needs both `stream-json` formats). |

With `--input-format stream-json`, an SDK client can also drive the run with `control_request` lines (`initialize`, `interrupt`, `set_model`, `set_permission_mode`, `mcp_status`, …), declare hooks that run as `hook_callback` requests, and host its own MCP servers. This is the protocol the Claude Agent SDK speaks; tmrw is checked against version 0.3.336 of it.

### The result

The last line (or the only object, with `json`) is the `result`:

| Field | Meaning |
|---|---|
| `subtype` | `success`, `error_during_execution`, `error_max_turns`, `error_max_budget_usd` or `error_max_structured_output_retries` |
| `is_error` | Whether the run failed |
| `result` | The final answer |
| `session_id` | Resume the conversation with `tmrw -p --resume <id> "…"` |
| `num_turns`, `duration_ms`, `duration_api_ms` | How long it took |
| `total_cost_usd`, `usage`, `modelUsage` | Tokens and cost at list prices, per model |
| `permission_denials` | The calls that were refused because they would have asked |
| `structured_output` | With `--json-schema`, the answer that matches the schema |

tmrw adds a few `system` lines that Claude Code does not print: `cache_turn` (what the prompt cache did on each call), `security` and `judge` (security decisions). A reader of Claude Code's stream skips `system` lines of a subtype it does not know.

### Exit code

`tmrw -p` exits 0 when the result is a success and 1 when it is an error, such as `error_max_turns`. A refused permission does not make the run fail: it is listed in `permission_denials`.

### Permissions without a person

Nobody can answer a question in print mode, so a call that would ask is refused. Decide in advance what the run may do:

| Flag | Effect |
|---|---|
| `--allowedTools "Read Edit Bash(cargo test:*)"` | Allow these tools and rules, in Claude Code syntax. |
| `--disallowedTools "WebFetch"` | Deny these. |
| `--tools "Bash,Edit,Read"` | Offer only these built-in tools to the model (`""` for none). |
| `--permission-mode acceptEdits` | Start in a mode: `default`, `acceptEdits`, `plan`, `dontAsk`, `auto`, `bypassPermissions`. |
| `--permission-prompt-tool mcp__server__tool` | Ask an MCP tool instead of refusing, with Claude Code's contract. |
| `--permission-prompts none` | Refuse every call that would ask, even with a prompt tool. |

The sandbox stays on in every mode, `bypassPermissions` included. Unlike `claude -p`, tmrw does not pre-approve filesystem commands such as `mkdir` or `touch` in `acceptEdits`: allow them with a rule.

### Limits and structured output

| Flag | Effect |
|---|---|
| `--max-turns 20` | Stop after this many model turns (`error_max_turns`). |
| `--max-budget-usd 2` | Stop once the run has cost this many dollars at list prices (`error_max_budget_usd`). |
| `--json-schema schema.json` | The final answer must match this JSON Schema (inline or a file); it comes back in `structured_output`. |
| `--no-session-persistence` | Keep the run out of the journal: it cannot be resumed. |

All the flags are in the [CLI reference](../reference/cli.md).

### Codex and opencode command lines

If your scripts call Codex CLI or opencode, tmrw accepts their forms too:

| Command | Same as |
|---|---|
| `tmrw exec "…"` | `codex exec`: `tmrw -p`, with `-o <file>` for the last message |
| `tmrw exec --json "…"` | The JSON-lines events of `codex exec --json` |
| `tmrw exec resume <id> "…"`, `tmrw exec resume --last "…"` | `codex exec resume` |
| `tmrw review --base main` | `codex review`: runs `/code-review`; add `--output-format json` for the findings in `tomorrow.findings` |
| `tmrw run --format json "…"` | `opencode run` |

## GitHub Action

The action in this repository answers `@tmrw` in issues, pull requests, comments and reviews. It runs on a self-hosted runner, on the machine where tmrw is installed and signed in, so your subscriptions and settings serve CI as they serve you.

### Set it up

1. On the machine that runs tmrw (your VPS, for example), install a GitHub Actions self-hosted runner for the repository, following GitHub's instructions, and give it the label `tmrw`. The registration token comes from:

   ```sh
   gh api -X POST repos/<owner>/<repo>/actions/runners/registration-token --jq .token
   ```

   Then, in the runner's folder:

   ```sh
   ./config.sh --url https://github.com/<owner>/<repo> --token <token> --labels tmrw
   ```

2. In your repository, write the workflow:

   ```sh
   tmrw github install
   ```

   It writes `.github/workflows/tmrw.yml`. `--trigger-phrase` changes the phrase, `--force` replaces an existing file.

3. Commit and push the workflow, then write `@tmrw` followed by a request in an issue or a pull request comment.

> [!WARNING]
> A self-hosted runner executes jobs on your machine, with your logins. On a public repository anyone can open an issue or a pull request; the action answers only authors with write access, but keep the runner to repositories you control.

### The workflow

```yaml
name: tmrw
on:
  issue_comment:
    types: [created]
  issues:
    types: [opened, assigned]
  pull_request_review_comment:
    types: [created]
  pull_request_review:
    types: [submitted]
jobs:
  tmrw:
    runs-on: [self-hosted, tmrw]
    permissions:
      contents: write
      issues: write
      pull-requests: write
    steps:
      - uses: actions/checkout@v4
      - uses: tomorrow-dev/tomorrow-code@main
        with:
          trigger_phrase: '@tmrw'
          allowed_tools: 'Read,Edit,Bash(cargo test:*)'
          max_turns: '30'
```

### Inputs

| Input | Default | Meaning |
|---|---|---|
| `trigger_phrase` | `@tmrw` | The phrase that calls tmrw in a comment, an issue body or a review. |
| `prompt` | empty | A prompt that replaces the text of the event. |
| `allowed_tools` | empty | Tools tmrw may use, comma separated, passed to `--allowedTools`. |
| `max_turns` | `30` | Stop after this many model turns. |

### What it does

1. It checks the author: `gh api repos/<repo>/collaborators/<author>/permission` must answer `admin`, `maintain` or `write`. For anyone else, the job stops before tmrw runs.
2. It reads the text of the comment, review, issue or pull request, and stops if neither the text nor the title holds the trigger phrase.
3. It runs `tmrw -p` with that text (or `prompt`), `--max-turns` and `--allowedTools`.
4. It posts the answer as a comment on the issue or pull request.

Since nobody can answer a question in CI, list in `allowed_tools` what the agent needs, such as edits and your test command. Everything else that would ask is refused.

`tmrw github run` is the same answer as a command, for a workflow of your own: it reads the event from `GITHUB_EVENT_PATH`, builds a prompt with the repository, the title, the body and the request, and comments with `gh`.

## HTTP API

The daemon serves an HTTP API on `127.0.0.1`, port 7420 by default (the `web.port` setting), next to the web client. The installer sets up the daemon; `tmrw serve --http` serves the same API in the foreground.

1. Create a token for your script. It is printed once:

   ```sh
   tmrw web pair --token my-script
   ```

2. Call the API with it:

   ```sh
   export TMRW_TOKEN=<the token>
   curl -s -H "Authorization: Bearer $TMRW_TOKEN" http://127.0.0.1:7420/api/v1/sessions
   ```

3. Start a session with a first prompt:

   ```sh
   curl -s -X POST http://127.0.0.1:7420/api/v1/sessions \
     -H "Authorization: Bearer $TMRW_TOKEN" -H "content-type: application/json" \
     -d '{"text": "Summarize README.md", "cwd": "/home/me/code/my-project"}'
   ```

   The answer holds the session `id`. The body also takes `model`, `agent` and `permission` (a permission mode); without `permission`, the session starts at the balanced autonomy level.

The API covers sessions (create, prompt, abort, fork, revert, diff, todo, model, effort, mode), pending permissions and their answers, events as a server-sent stream that resumes with `since`, settings, providers, models, accounts, agents, skills, MCP servers, files and git status.

Print the OpenAPI schema of `/api/v1`:

```sh
tmrw api openapi
```

The same schema is committed as [`sdk/openapi.json`](../../sdk/openapi.json). `tmrw web devices` lists the tokens with the paired devices, and `tmrw web revoke my-script` revokes one. To reach the API from another machine, see [Web and phone](web-and-phone.md).

## SDKs

Two thin clients of the HTTP API live in the repository: `sdk/python` and `sdk/ts`. They are not published to PyPI or npm yet; install them from the repository. Both read the token from `TMRW_TOKEN` unless you pass one, and both start the daemon (`tmrw daemon run`) when none answers on the port.

### Python

The package is `tmrw-sdk`, standard library only, Python 3.9 or later:

```sh
pip install "git+https://github.com/tomorrow-dev/tomorrow-code#subdirectory=sdk/python"
```

```python
from tmrw_sdk import create_tmrw

tmrw = create_tmrw()  # port 7420, token from TMRW_TOKEN
try:
    client = tmrw.client
    session = client.session.create(text="List the TODO comments in src/", cwd="/home/me/code/my-project")
    for event in client.event.session(session["id"]):  # until you interrupt it
        print(event.id, event.data)
finally:
    tmrw.close()
```

`client.session.prompt(id, text)` sends a follow-up and answers once the turn is over; `prompt_async` returns at once. `client.session.permissions(id)` lists pending permissions and `client.session.reply(id, request, {"type": "allow"})` answers one.

### TypeScript

The package `@tmrw/sdk` ships its TypeScript sources (`sdk/ts/src`) and types generated from the OpenAPI schema. Add it as a local dependency from a checkout, in a project that compiles TypeScript:

```ts
import { createTmrw } from "@tmrw/sdk"

const tmrw = await createTmrw()
try {
  const { id } = (await tmrw.client.session.create({
    text: "List the TODO comments in src/",
    cwd: process.cwd(),
    permission: "default",
  })) as { id: string }
  for await (const event of tmrw.client.event.session(id)) {
    console.log(event.id, event.data)
  }
} finally {
  tmrw.close()
}
```

## Editors: ACP

`tmrw acp` speaks the Agent Client Protocol on stdio, for Zed and the other ACP clients. In your editor, add a custom agent server whose command is `tmrw` with the argument `acp`; the exact settings are in your editor's documentation.

Each editor session is a tmrw session: it can be listed, loaded, resumed, forked and closed, and it takes images and embedded context in prompts. Permission requests go to the editor, file edits are pushed to the editor, and you can switch the model and the permission mode from it. tmrw uses the logins of the machine; its advertised sign-in method is `tmrw login`, run in a terminal.

The other way round, tmrw can drive Claude Code and Codex through their ACP adapters as executors, declared under `executors` in `tmrw.jsonc`, under its own policy. An adapter is found in your `PATH`, never downloaded; when it is missing, tmrw falls back to the tool's headless mode and says so.

## Other ways in

| Command | What it serves |
|---|---|
| `tmrw app-server`, `tmrw serve --stdio` | The core protocol, JSON-RPC 2.0 on stdio, one message per line |
| `tmrw mcp serve` | tmrw's tools to an MCP client, over stdio or HTTP on 127.0.0.1 |

## Next

- [CLI reference](../reference/cli.md): every flag of `tmrw -p` and the subcommands.
- [Run it on a VPS](self-host-vps.md): the machine your runner and daemon live on.
- [Web and phone](web-and-phone.md): reach the daemon from another device.
