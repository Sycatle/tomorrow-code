# Web and phone

Follow and steer your agents from a browser or from your phone, through the web client that the `tmrw` daemon serves. This page covers opening it, pairing devices, private access from elsewhere and installing it as an app.

## Where the web client runs

The web client is part of the daemon: whenever the daemon runs, it serves the client on `http://127.0.0.1:7420`. It listens on the loopback interface only, so nothing outside the machine reaches it unless you set up one of the access methods below.

Two settings in your user file, `~/.config/tmrw/tmrw.jsonc`, change it:

```jsonc
{
  "web": {
    // The port, 7420 by default.
    "port": 7420,
    // Host names admitted besides localhost and 127.0.0.1.
    "allowedHosts": ["my-box.example-tailnet.ts.net"]
  }
}
```

Restart the daemon after a change with `tmrw daemon restart`. These settings are read from your user file only; a repository cannot change them.

> [!NOTE]
> Keep the port fixed once you use the client. The port is part of the address your browser and your installed app know, and of the cookie that pairs them. A new port means pairing again.

## Open it on this machine

```sh
tmrw web
```

`tmrw web` starts the daemon if it is not running, opens your browser on a one-time pairing link and prints the link. The link is valid for five minutes, once. After that, the browser stays paired and `http://127.0.0.1:7420` opens the client directly.

To open it in a window of its own (Chromium in app mode):

```sh
tmrw desktop
```

## Sessions in the browser

Sessions you start from the web client, with **New session**, run under the daemon in the background: close the tab, put your phone away, and they keep working. The client follows them live and lists what waits for your answer.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/media/web-session-desktop-dark.png">
  <img alt="A finished session in the web client: the prompt, the files read, the edit and the test run, then the summary" src="../assets/media/web-session-desktop-light.png" width="800">
</picture>

The same background sessions are reachable from the terminal:

| Command | What it does |
| --- | --- |
| `tmrw --bg "<task>"` | Starts a background session from the current folder. |
| `tmrw agents` | Lists the live sessions, interactive and in the background. |
| `tmrw attach <id>` | Opens a background session's terminal (Ctrl+Z detaches). |
| `tmrw logs <id>` | Prints its recent terminal output. |
| `tmrw stop <id>` | Stops it; its conversation is kept. |

## Pair a device

Every browser that talks to the daemon is a paired device. Pairing spends a one-time code (five minutes, one use) and leaves a cookie in the browser; the daemon keeps only a hash of it.

| Where you are | How to pair |
| --- | --- |
| On the machine that runs the daemon | `tmrw web` opens a pairing link. |
| In a paired browser | **System**, then **Pair a device**: a QR code for the address you are browsing. |
| In a terminal, without a screen | `tmrw web pair` prints a QR code and the code itself. |

When Tailscale Serve covers the daemon's port, the QR code and link of `tmrw web pair` use the `https://<machine>.<tailnet>.ts.net` address, so a phone can scan them. Otherwise they point at `127.0.0.1`, which only works on the machine itself: from another device, open your access address followed by `/pair#<code>`.

Manage devices:

```sh
tmrw web devices
tmrw web revoke <name>
```

`tmrw web pair --token <name>` gives a script a token for the HTTP API instead; see [Headless and CI](headless-and-ci.md).

## Reach it from another device

The web client never listens on a public interface. To reach it from your phone or another computer, use Tailscale Serve or an SSH tunnel. **System**, under **Phone access**, shows which one is in place and the command to run.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../assets/media/web-system-desktop-dark.png">
  <img alt="The System page: the host and its load, the paired devices, phone access and the sandbox" src="../assets/media/web-system-desktop-light.png" width="800">
</picture>

| Method | Good for | HTTPS | Install as an app |
| --- | --- | --- | --- |
| Tailscale Serve | Your phone, any device on your tailnet, all the time | Yes | Yes |
| SSH tunnel | A laptop, now and then, with no extra software | No, plain HTTP on `127.0.0.1` | Depends on the browser |

### Tailscale Serve

Tailscale Serve publishes the client over HTTPS to the devices of your tailnet only.

1. Install Tailscale on the machine and connect it to your tailnet.

2. Serve the web client:

   ```sh
   tailscale serve --bg http://127.0.0.1:7420
   ```

3. Restart the daemon, so that it admits the machine's Tailscale name:

   ```sh
   tmrw daemon restart
   ```

4. Open `https://<machine>.<tailnet>.ts.net` from any device on your tailnet, and pair it.

The daemon reads the Tailscale name when it starts. If the client answers `403 Forbidden` on the `ts.net` address, restart the daemon, or add the name to `web.allowedHosts`.

The full walk-through, with the operator setting and HTTPS certificates, is in [Run it on a VPS](self-host-vps.md#7-serve-the-web-client-over-tailscale).

### SSH tunnel

1. From the device, forward the port to the machine:

   ```sh
   ssh -L 7420:127.0.0.1:7420 <host>
   ```

2. Open `http://127.0.0.1:7420` on the device.

3. To pair it, run `tmrw web pair` in that SSH session and open the printed link on the device: through the tunnel, `127.0.0.1` is the machine.

### What is refused

Tailscale Funnel publishes a port to the whole internet. The web client refuses every request that comes through Funnel, except the read-only shared links (`/share/<token>`) that the `/share` command publishes on purpose, on a separate port (8443). If the Funnel is on for the machine, **System** warns you and tells you how to turn it off.

The client also refuses requests whose `Host` is not `localhost`, `127.0.0.1`, the machine's Tailscale name or a name in `web.allowedHosts`, and requests whose `Origin` names another site. A page on another website cannot drive your daemon.

## Install it as an app

The web client is a progressive web app: installed on a phone, it opens full screen, from its own icon. Installing needs HTTPS, which Tailscale Serve provides.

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

1. Open your Tailscale address on the phone and pair it.
2. Add it to the home screen:
   - iPhone and iPad, in Safari: **Share**, then **Add to Home Screen**.
   - Android, in Chrome: the menu, then **Add to Home screen** or **Install app**.

## Notifications

The web client can show a system notification when something happens out of sight: a decision that waits for you, a routine that finishes or fails. It does so only when it runs as an installed app or in the `tmrw desktop` window, while its window is hidden, and outside the quiet hours. There is no push notification service: a phone that suspends the app gets nothing until you open it again.

To be told on your phone while the app is closed, have the daemon post to a webhook of a service that relays to your phone. In `~/.config/tmrw/tmrw.jsonc`:

```jsonc
{
  "channels": {
    // `${ENV}` is expanded when the daemon posts, so the URL can hold a secret.
    "webhooks": [
      { "url": "https://example.com/hooks/${MY_HOOK_TOKEN}", "events": ["decision_request", "notice"] }
    ],
    // immediate, grouped (every 15 minutes) or never.
    "notify": "grouped",
    // No notifications in these hours; false for none. 22:00 to 08:00 by default.
    "quietHours": { "from": "22:00", "to": "08:00" }
  }
}
```

Each event is posted as JSON. `events` filters them; leave it empty for all. The [settings reference](../reference/settings.md) lists the `channels` section in full, including channel servers that can also take your answers.

## Next

- [Run it on a VPS](self-host-vps.md): the always-on setup this client is made for.
- [Autonomous work](autonomous-work.md): what the agents do while you are away.
- [Troubleshooting](../troubleshooting.md): pairing, ports and the daemon.
