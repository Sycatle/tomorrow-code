# Getting started

Install Tomorrow Code on a Linux laptop or workstation, connect a model, and run your first session in the terminal and in the browser. It takes about five minutes.

> [!TIP]
> Tomorrow Code is at its best on an always-on server that your agents can use while you sleep. If you have one, follow [Run it on a VPS](guides/self-host-vps.md) instead: it covers the same steps for a headless machine.

## What you need

- Linux on x86_64 or aarch64. macOS is planned; on Windows, use WSL2.
- `curl` and `git`.
- `bubblewrap` (`bwrap`), which runs the agent's commands in a sandbox. Without it, commands that need confinement are refused.
- A model: a Claude, ChatGPT or Google subscription you already pay for, an API key, or a local model served by Ollama.

On Debian or Ubuntu:

```sh
sudo apt install curl git bubblewrap
```

## 1. Install

1. Run the installer:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/tomorrow-dev/tomorrow-code/main/release/install.sh | sh
   ```

2. If the installer tells you to add `~/.local/bin` to your `PATH`, do it, then open a new terminal.

3. Check the install:

   ```sh
   tmrw --version
   ```

### What the installer does

The script is short; read it in [`release/install.sh`](../release/install.sh) before you run it if you like. It:

1. Checks that the host runs Linux on x86_64 or aarch64.
2. Finds the release of your channel on GitHub and downloads the static binary `tmrw-<arch>-unknown-linux-musl` and its `.minisig` signature.
3. Verifies the signature with `minisign` when it is installed. Without `minisign`, it trusts the HTTPS download for this first install; every later update is verified by `tmrw` itself.
4. Runs the binary once to make sure it works on this host, then puts it in `~/.local/bin/tmrw`.
5. Records the channel in your settings (`autoUpdatesChannel`), or, when you asked for a specific version, turns automatic updates off.
6. Installs the background service with `tmrw daemon install`: a systemd user unit, `tmrw.service`, that runs the daemon, serves the web client and keeps `tmrw` up to date. The install also enables lingering for your user, so the daemon keeps running after you log out.

Two environment variables change what it does:

| Variable | Effect |
| --- | --- |
| `TMRW_CHANNEL` | `latest` (default, the nightly builds), `stable`, or a version such as `0.9.0`, which freezes `tmrw` at that version. |
| `TMRW_NO_DAEMON=1` | Skips the background service. Nothing updates `tmrw` on its own; run `tmrw update` when you want a new release. |

Set them on the `sh` side of the pipe:

```sh
curl -fsSL https://raw.githubusercontent.com/tomorrow-dev/tomorrow-code/main/release/install.sh | TMRW_CHANNEL=stable sh
```

Channels and versions are explained in [Updates and releases](guides/updates-and-releases.md).

## 2. Connect a model

Pick the line that matches what you already have.

| You have | Run |
| --- | --- |
| A Claude subscription | `tmrw login` |
| A Claude Code login on this machine | Nothing: `tmrw` uses it. `tmrw auth import` registers it as a named account. |
| A ChatGPT subscription | `tmrw login --provider openai` |
| A Google account (Gemini) | `tmrw login --provider gemini` |
| An Anthropic API key | `tmrw login --api-key` (billed per token) |
| Ollama running on this machine | Nothing to log in: start with `tmrw --model ollama/<model>`, for example `tmrw --model ollama/qwen3:8b`. |

`tmrw login` prints a URL. Open it, sign in, and paste the code the page shows back into the terminal. The ChatGPT and Google logins are experimental: the browser comes back to `tmrw` on its own, or you paste the code or the address it shows.

To check what `tmrw` found:

```sh
tmrw auth list
```

Several accounts, failover between them, API keys for other providers and compatible endpoints are covered in [Models and subscriptions](guides/models-and-subscriptions.md).

## 3. Run a first session in the terminal

1. Go to a project folder:

   ```sh
   cd ~/code/my-project
   ```

2. Start the terminal UI:

   ```sh
   tmrw
   ```

3. The first time you open a folder, `tmrw` asks whether you trust it. If it is your code, choose **Yes, I trust this folder**: `tmrw` can then read, edit and run files there, and the folder's own configuration applies.

4. Type a request, for example `explain how this project is built and tested`, and press Enter.

The agent asks before it edits files or runs commands. Shift+Tab cycles the permission modes. If you skipped step 2, type `/login` in the session.

If you already use Claude Code, your `CLAUDE.md`, settings, hooks, skills, plugins and MCP servers carry over. See [Coming from Claude Code](guides/coming-from-claude-code.md).

## 4. Open the web client

The daemon serves a web client on this machine, at `http://127.0.0.1:7420`. A browser needs to be paired once before it can use it.

1. Open it with a one-time pairing link:

   ```sh
   tmrw web
   ```

   `tmrw` opens your browser on the link and also prints it. The link is valid for five minutes, once.

2. In the web client, choose **New session**, pick a project and describe the task. The session runs under the daemon, in the background: close the tab and it keeps working.

Prefer a window of its own? `tmrw desktop` opens the same client in a Chromium app window.

> [!NOTE]
> You can also start a background session from the terminal with `tmrw --bg "<your task>"`, then follow it with `tmrw attach <id>` or `tmrw logs <id>`. `tmrw agents` lists the live sessions.

## 5. Check everything

```sh
tmrw doctor
```

`tmrw doctor` reports the machine, the logins, the settings files, the daemon and the update status, and lists anything wrong. It exits with code 1 when it finds a problem. See [Troubleshooting](troubleshooting.md) for what each section means.

## Next

- [Run it on a VPS](guides/self-host-vps.md): the recommended setup, with agents that keep working while you sleep.
- [Web and phone](guides/web-and-phone.md): reach the web client from your phone.
- [Models and subscriptions](guides/models-and-subscriptions.md): accounts, failover and local models.
