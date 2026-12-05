# Updates and releases

Choose how fast you get new versions of Tomorrow Code, let the daemon install them for you, freeze a version when you need to, and check a release's signature by hand.

## Channels

Every release is a static Linux binary for x86_64 and aarch64, signed with minisign. You follow one of two channels:

| Channel | What you get |
| --- | --- |
| `latest` (default) | The nightly builds. A build is checked every three hours when the main branch has moved, and published only when the full guard passes on it: formatting, lints and the whole test suite. Published as GitHub prereleases. |
| `stable` | Releases marked stable, published less often, when a development phase closes. |

You can also pin one version, such as `0.9.0`. See [Freeze a version](#freeze-a-version).

Pick the channel at install time with `TMRW_CHANNEL`:

```sh
curl -fsSL https://raw.githubusercontent.com/tomorrow-dev/tomorrow-code/main/release/install.sh | TMRW_CHANNEL=stable sh
```

Or switch later:

```sh
tmrw config set autoUpdatesChannel stable
```

## Automatic updates

The installed daemon, the one that runs as the systemd user service `tmrw.service`, keeps `tmrw` up to date. A daemon started any other way (in the foreground, or on demand by a client) does not update anything.

1. It checks your channel five minutes after it starts, then every hour.
2. When the channel holds a version other than the one it runs, it downloads the binary for your architecture and checks its minisign signature against the public key built into `tmrw`. A release with a bad signature is never installed.
3. It writes the new binary beside the current one and runs it with `--version`, to make sure it starts and names the expected version.
4. It waits until no session is in the middle of a turn.
5. It keeps the current binary as `tmrw.previous`, puts the new one in its place and restarts on it. Background sessions keep running and the new daemon adopts them.

If the new version fails to stay up for two minutes, three starts in a row, the daemon puts the previous binary back on the next start. A version that is rolled back, or that fails its `--version` check, is never taken again.

Two settings control it, in your user settings:

| Setting | Default | Effect |
| --- | --- | --- |
| `autoUpdates` | `true` | `false` freezes the installed version. |
| `autoUpdatesChannel` | `latest` | The channel that `tmrw update` and the daemon follow: `latest` or `stable`. |

`DISABLE_AUTOUPDATER`, as in Claude Code, also turns automatic updates off when it is set to anything but empty or `0`. The daemon reads it from its own environment, which is the service's, not your shell's. To set it for the service, add it with `systemctl --user edit tmrw`:

```ini
[Service]
Environment=DISABLE_AUTOUPDATER=1
```

Then restart the daemon with `tmrw daemon restart`. The setting `autoUpdates` is simpler and does the same.

Nothing is fetched when a session starts: only the installed daemon and the commands below go to the network for updates.

### See the update status

- In the web client: **System**, then **Maintenance**. The update row shows the running version, the last check, a release that waits for the sessions to rest, or the last error. Its **Update** button asks the daemon to check now, even when automatic updates are off.
- In the terminal: `tmrw doctor`, section **Updates**.
- In the daemon log: lines that start with `[update]`, with `tmrw daemon logs`.

## Update by hand

```sh
tmrw update
```

`tmrw update` replaces the binary you run with the newest release of your channel, after checking its signature. It says `tmrw <version> is up to date` when there is nothing newer.

A running daemon keeps its old version in memory until it restarts. After a manual update, restart it:

```sh
tmrw daemon restart
```

## Install a specific version

```sh
tmrw install 0.9.0
```

`tmrw install` downloads a signed release, `stable`, `latest` or a version (with or without the leading `v`), and puts it in `~/.local/bin/tmrw`. Without an argument, it installs the newest release of `autoUpdatesChannel`.

## Freeze a version

1. Install the version you want:

   ```sh
   tmrw install 0.9.0
   ```

2. Turn automatic updates off:

   ```sh
   tmrw config set autoUpdates false
   ```

3. Restart the daemon on that version:

   ```sh
   tmrw daemon restart
   ```

The installer does steps 1 and 2 when you give it a version: `TMRW_CHANNEL=0.9.0`. To follow a channel again, run `tmrw config set autoUpdates true`.

## Verify a release by hand

Releases are signed with minisign. The public key is in the repository, in [`crates/tmrw/minisign.pub`](../../crates/tmrw/minisign.pub):

```text
RWQvmsEeD/H4yeZNL6KkQ9FjdbfBDNIfE97HanMNGnWqUvtfgdaLh4aM
```

Each release on GitHub carries, for each architecture, the binary and its signature:

| Asset | Content |
| --- | --- |
| `tmrw-x86_64-unknown-linux-musl` | The binary for x86_64 |
| `tmrw-x86_64-unknown-linux-musl.minisig` | Its signature |
| `tmrw-aarch64-unknown-linux-musl` | The binary for aarch64 |
| `tmrw-aarch64-unknown-linux-musl.minisig` | Its signature |

1. Download the binary and its signature, here version `0.9.0` for x86_64:

   ```sh
   v=0.9.0
   base=https://github.com/tomorrow-dev/tomorrow-code/releases/download/v$v
   curl -fsSLO "$base/tmrw-x86_64-unknown-linux-musl"
   curl -fsSLO "$base/tmrw-x86_64-unknown-linux-musl.minisig"
   ```

2. Verify it:

   ```sh
   minisign -V -P RWQvmsEeD/H4yeZNL6KkQ9FjdbfBDNIfE97HanMNGnWqUvtfgdaLh4aM -m tmrw-x86_64-unknown-linux-musl
   ```

minisign prints `Signature and comment signature verified`, then the trusted comment, which names the version, the target and the commit the release was built from:

```text
Trusted comment: tmrw 0.9.0 x86_64-unknown-linux-musl <commit>
```

## Uninstall

1. Remove the background service. This stops the daemon, removes `tmrw.service`, and turns lingering off if the install turned it on:

   ```sh
   tmrw daemon uninstall
   ```

2. Remove the binary:

   ```sh
   tmrw uninstall
   ```

   This removes `~/.local/bin/tmrw`. Add `--purge` to also remove the data, state and settings folders of `tmrw`: `~/.local/share/tmrw`, `~/.local/state/tmrw` and `~/.config/tmrw` (or their `XDG_*` equivalents).

> [!WARNING]
> `--purge` deletes the session journal, its backups, your `tmrw` logins and your `tmrw` settings. Claude Code's own files, such as `~/.claude`, are left alone.

## Next

- [Run it on a VPS](self-host-vps.md): the setup where automatic updates matter most.
- [Security model](../concepts/security-model.md): signed releases and the rest of the trust chain.
- [Troubleshooting](../troubleshooting.md): update errors and the daemon log.
