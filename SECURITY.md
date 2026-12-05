# Security policy

This page tells you which versions receive security fixes, how to report a vulnerability privately, and how to check
that a `tmrw` binary is one the maintainers signed.

`tmrw` runs a coding agent with your permissions: it executes shell commands, edits files, holds the credentials of
your model accounts, serves a web client and an HTTP API, and replaces its own binary when it updates. A flaw that lets
a model, a prompt, a file, a repository or a network peer get past those boundaries is a security issue.

## Supported versions

| Version | Supported |
| --- | --- |
| Latest nightly (the `latest` channel) | Yes |
| Latest stable release (the `stable` channel) | Yes |
| Any older release | No |

Fixes ship in the next nightly, and in a new stable release when the stable one is affected. Update with `tmrw update`,
or let the background service take the fix on its own.

## Report a vulnerability

Report it privately through GitHub:

1. Open the [Security tab](https://github.com/tomorrow-dev/tomorrow-code/security) of the repository.
2. Select **Report a vulnerability**, or go straight to
   [the report form](https://github.com/tomorrow-dev/tomorrow-code/security/advisories/new).
3. Describe what an attacker can do, the steps to reproduce, and the version (`tmrw --version`) or the commit.

Only the maintainers of the `tomorrow-dev` organization can read the report. Do not open a public issue or discussion
about a vulnerability, and do not paste tokens, credentials or private keys in the report.

## What to expect

- **Acknowledgement:** we aim to answer within 3 business days. This is a goal, not a guarantee: the team is small.
- **Assessment:** we confirm the issue, or explain why we do not consider it a vulnerability, and keep you informed in
  the private advisory.
- **Fix and disclosure:** once a fix is released, we publish a GitHub security advisory. We credit you unless you
  prefer otherwise. Please keep the details private until then.

## Scope

In scope, among others:

- **Sandbox escapes:** a command or tool that reaches files, processes or the network outside what the sandbox allows.
- **Permission and policy bypass:** a tool call that runs without the approval the permission mode and the rules
  require, including through hooks, MCP servers, plugins, skills or sub-agents.
- **Authentication:** theft or leak of model account credentials (OAuth tokens, API keys); access to the web client or
  the HTTP API without a paired device or a valid token; pairing codes that can be guessed or reused.
- **The update chain:** a way to make `tmrw update`, the background service or `release/install.sh` install a binary
  that the release key did not sign, or to roll a host back to a version it should not run.
- **Secrets at rest:** credentials or tokens written in clear where other users of the host can read them, or sent to a
  model or a log they should not reach.

Out of scope:

- What a model does with permissions you granted it, such as a command you approved or a mode that skips approvals.
- Vulnerabilities in a model provider, a third-party MCP server, plugin or hook: report those to their authors.
- Attacks that need root, or control of your user account, on the host that runs `tmrw`.

## Signed releases

Every release binary is signed with [minisign](https://jedisct1.github.io/minisign/) on the machine that builds it,
for `x86_64` and `aarch64` (static musl builds). Each release on
[GitHub Releases](https://github.com/tomorrow-dev/tomorrow-code/releases) carries, per architecture:

- `tmrw-<arch>-unknown-linux-musl`, the binary;
- `tmrw-<arch>-unknown-linux-musl.minisig`, its signature. The trusted comment names the version, the target and the
  commit it was built from.

The public key is in the repository at [crates/tmrw/minisign.pub](crates/tmrw/minisign.pub):

```text
untrusted comment: minisign public key C9F8F10F1EC19A2F
RWQvmsEeD/H4yeZNL6KkQ9FjdbfBDNIfE97HanMNGnWqUvtfgdaLh4aM
```

`tmrw` embeds this key. `tmrw install`, `tmrw update` and the background service check the signature of every
download and refuse a binary that does not match. `release/install.sh` checks it too when `minisign` is installed on
the host; without `minisign`, it trusts the first download over HTTPS.

### Verify a download by hand

1. Download the binary and its signature from the release page, for example for x86_64:

   ```sh
   curl -fsSLO https://github.com/tomorrow-dev/tomorrow-code/releases/download/<tag>/tmrw-x86_64-unknown-linux-musl
   curl -fsSLO https://github.com/tomorrow-dev/tomorrow-code/releases/download/<tag>/tmrw-x86_64-unknown-linux-musl.minisig
   ```

2. Check the signature against the public key:

   ```sh
   minisign -V -P RWQvmsEeD/H4yeZNL6KkQ9FjdbfBDNIfE97HanMNGnWqUvtfgdaLh4aM -m tmrw-x86_64-unknown-linux-musl
   ```

3. Read the result. A good signature prints the trusted comment with the version, the target and the commit:

   ```text
   Signature and comment signature verified
   Trusted comment: tmrw <version> x86_64-unknown-linux-musl <commit>
   ```

Any other output means the file is not the one the maintainers signed: do not run it, and report it as described
above.
