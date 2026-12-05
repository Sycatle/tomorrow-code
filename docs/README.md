# Tomorrow Code documentation

Everything you need to install Tomorrow Code, connect your models, run it on your own server and let agents work
on your projects.

## Start here

- [Getting started](getting-started.md): install on Linux, connect a model, run a first session. Five minutes.
- [Run it on a VPS](guides/self-host-vps.md): the recommended setup. An always-on server, reached privately with
  Tailscale, that keeps itself up to date. Ten minutes.

## Guides

| Guide | What you get |
| --- | --- |
| [Models and subscriptions](guides/models-and-subscriptions.md) | Claude, ChatGPT (Codex) and Gemini sign-ins, API keys, Ollama and compatible endpoints, several accounts |
| [Coming from Claude Code](guides/coming-from-claude-code.md) | What carries over unchanged, what is different, migrating in two minutes |
| [Web and phone](guides/web-and-phone.md) | The web client, installing it on your phone, private access |
| [Autonomous work](guides/autonomous-work.md) | Projects, tickets, autonomy levels, parallel agents, pull requests |
| [Headless and CI](guides/headless-and-ci.md) | `tmrw -p`, the GitHub Action, the HTTP API and SDKs, editors over ACP |
| [Updates and releases](guides/updates-and-releases.md) | Channels, automatic updates, freezing a version, verifying signatures |

## Concepts

- [Architecture](concepts/architecture.md): the core loop, the daemon and its clients, the journal.
- [Security model](concepts/security-model.md): sandbox, policy, secrets, signed releases, and their limits.
- [Context and cost](concepts/context-and-cost.md): the context engine, prompt caching, the router, quotas.

## Reference

Generated from the code by `tmrw docs reference`, so it always matches the release you run.

- [Command line](reference/cli.md)
- [Settings](reference/settings.md)
- [Hooks](reference/hooks.md)
- [HTTP API](../sdk/openapi.json) (OpenAPI)

## Help

- [Troubleshooting](troubleshooting.md): `tmrw doctor` and common failures.
- [FAQ](faq.md)
- Questions: [GitHub Discussions](https://github.com/tomorrow-dev/tomorrow-code/discussions). Security issues:
  [SECURITY.md](../SECURITY.md).
