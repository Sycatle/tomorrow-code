# Your agents, running while you sleep: a VPS in 10 minutes

Set up a small Linux server that runs Tomorrow Code around the clock, reachable privately from your laptop and your phone, and that keeps itself up to date. Plan on ten minutes once the server exists.

## Why a VPS

Your laptop sleeps, travels and runs out of battery. A server does not. With `tmrw` on a VPS:

- **It is always on.** Background sessions and ticket work keep going at night and while your laptop is closed.
- **It is isolated from your laptop.** The agents work on a machine that holds only the code and the logins you put there, not your personal files.
- **You reach it from anywhere.** The web client is served privately over Tailscale, so you can follow sessions and answer the agents' questions from your phone.
- **It updates itself.** The daemon takes each signed release when no session is in a turn, and rolls back on its own if a release fails to start.
- **Your subscriptions work while you do not.** The Claude, ChatGPT or Google subscriptions you already pay for can serve agents that pick up tickets overnight. See [Autonomous work](autonomous-work.md).

Here is what you build. Nothing on the server listens on a public port except SSH:

```mermaid
flowchart LR
    phone[Phone] -- tailnet --> serve
    laptop[Laptop] -- tailnet --> serve
    laptop -- SSH --> vps
    subgraph vps[VPS]
        serve["Tailscale Serve (HTTPS)"] --> web["tmrw daemon, web client on 127.0.0.1:7420"]
    end
```

## What you need

- A VPS running a Linux distribution with systemd, on x86_64 or aarch64. Debian and Ubuntu are used in the examples below.
- An SSH key on your laptop, and SSH access to the server as `root` or a user with `sudo`.
- A [Tailscale](https://tailscale.com) account, with Tailscale installed on your laptop and your phone.
- The subscription or API key you want the agents to use.

## 1. Pick a server

`tmrw` itself is one static binary. What sizes the server is what your agents run: builds, test suites, language servers, and how many sessions work at once. Each background session that works in its own git worktree keeps its own copy of the build output.

| Resource | What drives it |
| --- | --- |
| CPU | Compiling and testing your project, multiplied by the number of sessions that build at the same time. |
| Memory | Your build and test tools, and your language servers. When available memory falls under the reserve `tmrw` keeps, subagents run one at a time. |
| Disk | One worktree and one build directory per parallel session, plus the session journal. |

Start with what you would want for building your project by hand on a remote machine, and grow from there. A project with heavy builds, Rust for example, needs more memory and disk than a small script repository. After the install, `tmrw doctor` shows what `tmrw` detected and the values it derived from it.

You do not need a GPU: models run at your provider. Running a local model with Ollama on the same server is possible, but it needs far more memory than `tmrw` does.

## 2. Create a user

Run `tmrw` as a regular user, not as `root`.

1. Log in as `root`:

   ```sh
   ssh root@<server-ip>
   ```

2. Create the user and give it `sudo`:

   ```sh
   adduser dev
   usermod -aG sudo dev
   ```

3. Copy your SSH key to it:

   ```sh
   rsync --archive --chown=dev:dev ~/.ssh /home/dev
   ```

4. Log out, and from now on log in as that user, directly over SSH:

   ```sh
   ssh dev@<server-ip>
   ```

> [!IMPORTANT]
> Log in as the user over SSH rather than switching to it with `su` or `sudo -u`. The installer needs the systemd user session that an SSH login creates. Without one, it installs the binary but not the background service.

## 3. Install the prerequisites

```sh
sudo apt update
sudo apt install curl git bubblewrap
```

`bubblewrap` is the sandbox that confines the agent's commands. Optional tools that `tmrw` uses when they are present: `minisign` (the installer then verifies the first download), `ripgrep` (faster search) and `gh` (pull requests).

> [!WARNING]
> Ubuntu 24.04 and later restrict unprivileged user namespaces, which `bubblewrap` needs. If commands fail with "the sandbox cannot start a command", see [Troubleshooting](../troubleshooting.md#the-sandbox-cannot-start-a-command).

## 4. Install Tomorrow Code

1. Run the installer:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/tomorrow-dev/tomorrow-code/main/release/install.sh | sh
   ```

   It downloads the signed binary to `~/.local/bin/tmrw`, installs the systemd user service `tmrw.service` and starts the daemon. [Getting started](../getting-started.md#what-the-installer-does) explains each step and the `TMRW_CHANNEL` and `TMRW_NO_DAEMON` variables.

2. If the installer asks you to add `~/.local/bin` to your `PATH`, do it and log in again.

3. Check that the daemon runs:

   ```sh
   tmrw daemon status
   ```

## 5. Keep the daemon running when you log out

Without lingering, systemd stops your user services when your last SSH session ends. `tmrw daemon install`, which the installer runs, turns lingering on when it is off and prints `enabled linger` when it did.

1. Check it:

   ```sh
   loginctl show-user "$USER" --property=Linger
   ```

2. If it says `Linger=no`, enable it with `sudo`:

   ```sh
   sudo loginctl enable-linger "$USER"
   ```

## 6. Connect your subscriptions

The server has no browser. Each login prints a URL that you open on your laptop or phone; the way the result gets back to the server depends on the provider.

### Claude

```sh
tmrw login
```

Open the URL, sign in, and paste the code the page shows into the SSH terminal. Nothing needs to reach the server, so this works as is.

### ChatGPT (experimental)

The simplest way on a server is the device login:

```sh
tmrw login --provider openai --device-auth
```

`tmrw` prints a page and a one-time code. Open the page on any device, enter the code, and approve. If the command says the device login is not available, use the regular login instead:

```sh
tmrw login --provider openai
```

After you sign in, the browser tries to return to `http://localhost:1455/...` on your laptop and fails, because the login waits on the server. Copy the whole address from the browser's address bar and paste it into the SSH terminal. You can also forward the port so the browser reaches the server directly: connect with `ssh -L 1455:127.0.0.1:1455 dev@<server-ip>` before you run the login.

### Google (experimental)

```sh
tmrw login --provider gemini
```

The browser returns to a random local port that the laptop cannot reach. Copy the address the browser shows and paste it into the SSH terminal.

### API keys

```sh
tmrw login --api-key
```

This stores an Anthropic API key, billed per token; the key is read from the terminal. Keys for OpenAI and Gemini go into a named account: `tmrw login --provider openai --api-key --account <name>`.

The ChatGPT and Google logins wait five minutes for the browser or the paste. Check what you connected:

```sh
tmrw auth list
```

To keep several accounts and fail over between them when a quota runs out, see [Models and subscriptions](models-and-subscriptions.md).

## 7. Serve the web client over Tailscale

The daemon's web client listens on `127.0.0.1:7420` only. Tailscale Serve publishes it over HTTPS to the devices of your tailnet, and to nobody else.

1. Install Tailscale on the server and connect it to your tailnet:

   ```sh
   curl -fsSL https://tailscale.com/install.sh | sh
   sudo tailscale up
   ```

   Open the URL it prints to add the server to your tailnet.

2. Let your user operate Tailscale, so that `tmrw` can read what is served and show it in the web client:

   ```sh
   sudo tailscale set --operator="$USER"
   ```

3. Serve the web client:

   ```sh
   tailscale serve --bg http://127.0.0.1:7420
   ```

   If Tailscale asks you to enable HTTPS certificates for your tailnet, follow the link it prints, then run the command again. It prints the address, `https://<machine>.<tailnet>.ts.net`.

   The daemon notices the Tailscale name on its own: no restart needed.

> [!WARNING]
> Use `tailscale serve`, never `tailscale funnel`, for the web client. Funnel publishes to the whole internet. The web client refuses every request that arrives through Funnel, except the read-only `/share/...` links you publish on purpose.

No Tailscale? Reach the web client through an SSH tunnel instead. See [Web and phone](web-and-phone.md#ssh-tunnel).

## 8. Pair your phone and your laptop

Every browser must be paired once with a one-time code.

1. In your SSH session on the server, ask for a code:

   ```sh
   tmrw web pair
   ```

   It prints a QR code, a `Code:` line and a `Link:` line, all on the Tailscale address. The code is valid for five minutes, once.

2. On your phone, with Tailscale connected, scan the QR code with the camera and open the link. The phone is paired.

3. On your laptop, which is on the same tailnet, open the `Link:` line in your browser, or pair it from the phone: **System**, then **Pair a device** shows a new QR code and link.

4. Install the web client as an app on the phone: in Safari, **Share**, then **Add to Home Screen**; in Chrome, the menu, then **Add to Home screen** or **Install app**.

Paired devices are listed by `tmrw web devices` and in **System**; `tmrw web revoke <name>` removes one.

On the phone, the overview shows what waits for your answer, and **Sessions** what the agents are doing:

<p>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../assets/media/web-overview-phone-dark.png">
    <img alt="The overview on a phone, with a decision waiting for you" src="../assets/media/web-overview-phone-light.png" width="240">
  </picture>
  &nbsp;
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../assets/media/web-sessions-phone-dark.png">
    <img alt="The sessions on a phone" src="../assets/media/web-sessions-phone-light.png" width="240">
  </picture>
</p>

## 9. Harden the server

The goal: nothing reachable from the internet except SSH.

1. Close every inbound port except SSH. With `ufw`:

   ```sh
   sudo ufw allow OpenSSH
   sudo ufw enable
   ```

   Tailscale connects outward and needs no inbound rule. If your provider has a cloud firewall, apply the same rule there.

2. Check what listens:

   ```sh
   sudo ss -ltnp
   ```

   `tmrw` should only appear on `127.0.0.1:7420`. The daemon itself talks to its clients over a Unix socket that only your user can open. During a ChatGPT login, `tmrw` also listens on `127.0.0.1:1455` until the login ends.

3. Keep the web client off the internet: no Funnel, no reverse proxy on a public port, no `0.0.0.0` forward.

4. Keep the sandbox working: `tmrw doctor` reports a problem when `bwrap` is missing.

The [Security model](../concepts/security-model.md) explains the sandbox, the permissions and how releases are signed.

> [!TIP]
> Once you reach the server over Tailscale, you can also SSH to it by its tailnet name and close the public SSH port. Keep your provider's web console at hand in case you lock yourself out.

## 10. Verify

```sh
tmrw doctor
```

Check that:

- **Detected machine** lists `git` and `bwrap`.
- **Auth** lists the accounts you connected.
- **Daemon** says `Service: installed` and `Daemon: running`, with origin `service`.
- **Updates** says `automatic, by the installed daemon`.
- There is no **Problems** section. The command exits with code 0 when there is none.

## What happens next

The daemon checks your release channel five minutes after it starts and every hour after that. When a new signed release is out, it downloads and verifies it, waits until no session is in a turn, and restarts on it. If the new version fails to start, it goes back to the previous one. You can follow this in the web client, under **System**, **Maintenance**, and switch to the `stable` channel or freeze a version at any time: see [Updates and releases](updates-and-releases.md).

Now give the agents work. Point a project at its backlog or its GitHub issues, choose how much autonomy they get, and let them deliver pull requests while you sleep: see [Autonomous work](autonomous-work.md).

From your laptop, you can also drive the server's daemon without opening the web client: `tmrw remote add <host>` registers it over SSH, and `tmrw attach <id> --remote <host>` opens one of its sessions in your terminal.

## Next

- [Autonomous work](autonomous-work.md): tickets, autonomy levels and parallel agents.
- [Web and phone](web-and-phone.md): everything about the web client and phone access.
- [Updates and releases](updates-and-releases.md): channels, freezing and rollback.
