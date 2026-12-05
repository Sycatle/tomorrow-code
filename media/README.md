# Showcase media

The GIFs and screenshots in the READMEs and guides come from this folder: the real `tmrw` binary, driven on demo
data, with a scripted model. Run it again whenever the interface changes (at least at each phase closing), and
commit what changed in `docs/assets/media/`.

```sh
media/record.sh all                      # terminal GIFs and web screenshots, dark and light
media/record.sh tui                      # only the terminal GIFs
media/record.sh web                      # only the web screenshots
media/record.sh skills --skills ../tomorrow-skills   # the Tomorrow Skills GIF, into that repository
media/record.sh world                    # a demo world to explore by hand, until Ctrl-C
```

`--bin target/debug/tmrw` records an existing binary; without it the script builds a release with the web client.
Run one recording at a time: the scripted model listens on port 8765 and the demo daemon on 7431
(`DEMO_PROVIDER_PORT`, `DEMO_WEB_PORT`).

## What is real and what is not

- **Real:** the binary, its terminal and web interfaces, the tools it runs (files are read and edited, `npm test`
  runs), the daemon, the journal, the pairing.
- **Scripted:** the model's replies. `provider.py` is a small OpenAI-compatible server (`/v1/chat/completions`,
  streamed) that replays the turns of `demo/scripts/*.json`, chosen by a phrase of the first prompt. tmrw reaches it
  as the `demo` endpoint, so the model shows as `demo/model`.
- **Made up:** the data. `demo/invoice-api` is a small TypeScript project with a discount bug and a backlog;
  names, customers and amounts are invented. The System page reads its CPU, memory, disk and uptime from
  `demo/host.json` (`TMRW_DEMO_HOST`, read by the daemon only), never from your machine.

## How it stays clean

Each recording runs in a throwaway world under `/dev/shm`: a `bwrap` namespace where the home folder is
`/home/demo`, the host name `demo-box`, and the settings know only the scripted endpoint. Your own settings,
accounts and journal are never read. Nothing is installed system-wide: VHS, ttyd, gifski, oxipng, JetBrains Mono
and Playwright are fetched once, pinned and checked, into `~/.cache/tmrw-media` (`TMRW_MEDIA_CACHE`). Chromium comes
from the Playwright cache (`~/.cache/ms-playwright`), or `CHROME`.

## Files

| File | Role |
| --- | --- |
| `record.sh` | The pipeline: tools, world, scripted model, recordings, conversions |
| `provider.py` | The scripted model |
| `demo/` | The demo project, its settings and the scripts of the model |
| `tapes/*.tape`, `tapes/*.json` | The terminal scenes (VHS) and the two terminal themes, from the web client's colors |
| `web.mjs` | The web screenshots (Playwright): desktop 1440×900 and phone 390×844 |
| `trim.py` | Cuts still screens to 1.2 s in the GIFs, holds the last one 3 s |

GIFs stay under 3 MB: `record.sh` lowers the quality, then the width, until they fit.
