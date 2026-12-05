# Changelog

Release notes for each version of Tomorrow Code live in
[GitHub Releases](https://github.com/tomorrow-dev/tomorrow-code/releases). This file explains the channels and lists
what `main` has gained since the last release notes were written.

## Channels

| Channel | What it gets | When |
| --- | --- | --- |
| `latest` | A signed nightly build of `main` | Every 3 hours, when `main` has moved and the full guard (format, clippy, tests) is green |
| `stable` | A signed stable release | At the close of each phase of the roadmap |

`tmrw` follows `latest` by default. Switch with the `autoUpdatesChannel` setting, or freeze a version with
`autoUpdates: false`.

## Unreleased

Since the first release, `v0.1.0-nightly.202612051353`:

- **One-line install:** `curl -fsSL https://raw.githubusercontent.com/tomorrow-dev/tomorrow-code/main/release/install.sh | sh`
  picks the build for your architecture, checks its minisign signature when `minisign` is installed, sets the channel
  or freezes a version, and installs the background service.
- **Automatic updates:** the installed background service checks its channel every hour, verifies the signature of
  the new release, and switches to it once no session is in the middle of a turn. It keeps the previous binary and
  rolls back a version that fails to start three times. `autoUpdates: false` or `DISABLE_AUTOUPDATER` freezes the
  version. In the web client, System > Maintenance shows the update state and checks now on demand.
- **`tmrw doctor`** says whether updates are automatic or frozen, and where the last check left them.
- **Nightly releases** are published only when the full guard passes on the commit.
