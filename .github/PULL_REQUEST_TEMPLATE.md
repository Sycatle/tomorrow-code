## What and why

<!-- What this changes, and why. Link the issue or discussion it comes from. -->

## How it was tested

<!-- The tests you added, and what you ran to see it work. -->

## Checklist

- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace --no-fail-fast`
- [ ] Web client changed: `pnpm -C web/app check && git diff --exit-code web/app/src/gen`
- [ ] `/api/v1` changed: `tmrw api openapi | diff - sdk/openapi.json`
- [ ] Commits follow [Conventional Commits](https://www.conventionalcommits.org/), in English
- [ ] I license this contribution under the project license (FSL-1.1-ALv2), as [CONTRIBUTING.md](https://github.com/tomorrow-dev/tomorrow-code/blob/main/CONTRIBUTING.md) describes
