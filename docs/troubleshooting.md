# Troubleshooting

Find out what is wrong with `tmrw doctor` and the daemon log, then fix the common failures listed below.

## Start with `tmrw doctor`

```sh
tmrw doctor
```

`tmrw doctor` reads the machine, the logins, the settings files and the daemon, and tells you what is wrong. It changes nothing. It exits with code 1 when it finds a problem, so you can use it in scripts. In a session, `/doctor` shows the same report.

Run it from a project folder to include that project's settings files.

| Section | What it checks |
| --- | --- |
| **Detected machine** | CPU cores, total and available memory, GPU, free space on the disk that holds `tmrw`'s data, and the tools found on the `PATH`: `git` and `bwrap` are required; `rg`, `gh`, `docker` and `ollama` are optional. |
| **Resolved values** | What the settings left on `auto` come to on this machine: concurrent subagents, worker threads, the memory reserve, a recommended local model, the disk alert threshold. |
| **Auth** | For each provider, the named accounts, which one is the default, the failover order and the last quota seen, plus logins found on disk but not imported (Claude Code, Codex CLI, Gemini CLI). Says whether `ANTHROPIC_API_KEY` is set. |
| **Configuration** | Each settings file found, and whether it is a valid JSON object: `~/.claude/settings.json`, Claude Code's plugin files, `~/.claude.json`, `~/.config/tmrw/tmrw.jsonc`, and the project's `.claude/settings.json`, `.claude/settings.local.json`, `.tmrw/tmrw.jsonc`, `.tmrw/tmrw.local.jsonc` and `.mcp.json`. Also reports settings that `tmrw` cannot use. |
| **Environment variables** | The variables set in your environment that change what `tmrw` does. |
| **Daemon** | Whether the systemd service is installed, and whether the daemon answers: its process ID, version and origin (`service`, `transient` or `foreground`). |
| **Updates** | Whether updates are automatic or frozen, and the last state of the updater. |
| **Worktrees** | The pool of git worktrees of the current repository: places, places taken, disk used and its limit. |
| **Problems** | Everything above that needs your attention. Absent when all is well. |

`tmrw doctor prompt [<path>]` is a different check: it asks the model to audit your instruction files, such as `CLAUDE.md`.

## Read the daemon log

The daemon writes its own log, one timestamped line per event:

```sh
tmrw daemon logs
```

This prints the last 50 lines and follows new ones until Ctrl-C. The file is `~/.local/state/tmrw/daemon.log`; past 8 MiB at startup it moves to `daemon.log.1`. Lines are tagged by subsystem, such as `[web]` and `[update]`.

The daemon's process ID, version, uptime, origin and log path:

```sh
tmrw daemon status
```

When the service does not start at all, ask systemd. The unit is `tmrw.service`, in your user's systemd instance:

```sh
systemctl --user status tmrw
journalctl --user -u tmrw
```

## Common failures

### `tmrw: command not found`

The installer puts `tmrw` in `~/.local/bin`. Add it to your `PATH`, then open a new shell:

```sh
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.profile
```

### `bwrap is not installed`

`tmrw doctor` reports `bwrap is not installed: the sandbox is unavailable, and commands that need confinement are refused.` Install bubblewrap:

```sh
sudo apt install bubblewrap
```

### The sandbox cannot start a command

Commands fail with `the sandbox cannot start a command (...)`, often with `user namespaces may be restricted`. `bwrap` is installed but the kernel refuses it the user namespaces it needs. Ubuntu 24.04 and later restrict them with AppArmor.

1. Confirm it:

   ```sh
   tmrw sandbox echo ok
   ```

2. On Ubuntu, allow user namespaces for `bwrap` only, with an AppArmor profile:

   ```sh
   sudo tee /etc/apparmor.d/bwrap <<'EOF'
   abi <abi/4.0>,
   include <tunables/global>

   profile bwrap /usr/bin/bwrap flags=(unconfined) {
     userns,

     include if exists <local/bwrap>
   }
   EOF
   sudo apparmor_parser -r /etc/apparmor.d/bwrap
   ```

3. Run `tmrw sandbox echo ok` again.

### No login found, or a login that stopped working

| Message | Fix |
| --- | --- |
| `No Anthropic login found` (in `tmrw doctor`) | No provider at all is usable: run `tmrw login` (or `--provider openai`, `--provider gemini`), import a login with `tmrw auth import`, or configure an endpoint. With another provider set up, doctor only notes it. |
| `no Claude subscription login found (...)` | Run `tmrw login`. |
| `Anthropic refused the Claude subscription for this client (...)` | Run `tmrw login` to sign in again, or use an API key with `tmrw login --api-key`. |
| `Account '<name>' has no token in <path>: log in again` | Run `tmrw login --account <name>`, with the `--provider` of that account. |
| `the API key is gone: run ...` | Run the command in the message to store the key again. |

`tmrw` refreshes subscription tokens by itself. A login you share with Claude Code is refreshed under a lock, in the file it came from, so the two tools do not undo each other.

### A login that never completes

The ChatGPT and Google logins wait five minutes for the browser, then fail with `the login timed out`.

- On a machine without a browser, the browser cannot return to `tmrw`. Copy the address the browser ends on, the one that failed to load, and paste it into the terminal. See [Run it on a VPS](guides/self-host-vps.md#6-connect-your-subscriptions).
- `the redirect does not match this login attempt`: you pasted the address of an older attempt. Start the login again and use the new URL.
- `cannot listen for the redirect: ...`: another program holds the port of the redirect (1455 for ChatGPT), often another login still waiting. Stop it and try again, or use `tmrw login --provider openai --device-auth`.

### The web client does not open

1. Check that the daemon runs: `tmrw daemon status`. If the service is installed but the daemon is not reachable, `tmrw doctor` says so; start it with `tmrw daemon start`.

2. Check the web server in the log:

   ```sh
   tmrw daemon logs
   ```

   `[web] listening on http://127.0.0.1:7420` means it is up. `[web] not started: ...` gives the reason: usually the port is in use, or `web` in `~/.config/tmrw/tmrw.jsonc` is invalid.

3. If the port is in use, find what holds it:

   ```sh
   ss -ltnp 'sport = :7420'
   ```

   Stop that program, or move the web client with `"web": { "port": <port> }` in `~/.config/tmrw/tmrw.jsonc`, then `tmrw daemon restart`. A new port means pairing your devices again and pointing `tailscale serve` at it.

### The browser is not paired, or the pairing link is refused

The page says the device is not paired, or that the pairing link is invalid or expired. Codes last five minutes and work once. Get a new one with `tmrw web` on the machine, `tmrw web pair` in a terminal, or **System**, then **Pair a device**, in a paired browser. A device you revoked must be paired again.

### `403 Forbidden` on the Tailscale address

The web client only answers to host names it knows. It reads the machine's Tailscale name again when an unknown name arrives, at most every ten seconds, so wait a moment and reload. If you reach the machine under another name, add it to `web.allowedHosts`. Requests through Tailscale Funnel are always refused, except shared `/share/...` links.

### The daemon runs an old version

`tmrw doctor` says `the daemon is version <a>, tmrw is <b>: run 'tmrw daemon restart'`. This happens after `tmrw update` or `tmrw install`: the daemon keeps its version until it restarts. Run `tmrw daemon restart`.

### The daemon stops when you log out

Lingering is off for your user, so systemd stops your user services when your last session ends:

```sh
sudo loginctl enable-linger "$USER"
```

### The installer did not install the service

The installer says `No systemd user session here`. It ran without a systemd user session, typically after `su` or `sudo -u`. Log in as the user directly, over SSH or at a console, then run:

```sh
tmrw daemon install
```

### Updates fail

The update state shows in **System**, then **Maintenance**, on the update row, in `tmrw doctor` under **Updates**, and in the daemon log on lines that start with `[update]`.

| What you see | Meaning and fix |
| --- | --- |
| `bad signature: ...` | The download does not match the signature. Nothing was installed. Check again later; if it persists, report it. |
| `release <tag> has no asset tmrw-<arch>-unknown-linux-musl` | The release has no binary for your architecture. Wait for the next one. |
| `no release found` | The channel has no release yet. On `stable`, switch to `latest` or wait. |
| An HTTP error from GitHub | The daemon could not reach the GitHub API, or hit its rate limit. It uses `GH_TOKEN`, `GITHUB_TOKEN` or the token of a logged-in `gh` when one is available. |
| The new version does not answer `--version` | The release does not run on this host. It is rejected and never taken again. |
| The new version did not start, the previous one is back | The daemon rolled back after three failed starts. The version is never taken again; the next release is. |
| `cannot keep the previous binary: ...` | The folder of the binary, usually `~/.local/bin`, is not writable or the disk is full. |

The **Update** button on that row asks for a check now. To update from the terminal instead, run `tmrw update`, then `tmrw daemon restart`. See [Updates and releases](guides/updates-and-releases.md).

### Disk or memory alerts

- `Disk nearly full: ...`: free space on the disk of `tmrw`'s data is under the alert threshold, and the session journal may stop being written. Free space, remove old worktrees with `tmrw rm <id>`, or erase old sessions with `tmrw db prune`.
- `Available memory (...) is under the reserve (...)`: subagents run one at a time until memory frees up.

## Still stuck

Run `tmrw debug --help` for commands that show what `tmrw` sees: the merged settings (`tmrw debug config`), the agent and model a session would start with, the skills it loads, startup timings. Then open an issue on [GitHub](https://github.com/tomorrow-dev/tomorrow-code/issues) with the output of `tmrw doctor`.

## Next

- [Getting started](getting-started.md): the install, step by step.
- [Run it on a VPS](guides/self-host-vps.md): the daemon, Tailscale and lingering on a server.
- [Updates and releases](guides/updates-and-releases.md): channels, freezing and rollback.
