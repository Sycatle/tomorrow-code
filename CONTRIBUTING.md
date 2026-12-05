# Contributing to Tomorrow Code

This page tells you how to build `tmrw`, run the checks a change must pass, and get a pull request merged.

Before you start, read the [Code of Conduct](CODE_OF_CONDUCT.md). To report a vulnerability, follow
[SECURITY.md](SECURITY.md) instead of opening an issue.

## Where to talk

- **Questions and ideas:** [GitHub Discussions](https://github.com/tomorrow-dev/tomorrow-code/discussions). Talk about
  a large change there before you write it, so you do not build something that will not be merged.
- **Bugs and feature requests:** [issues](https://github.com/tomorrow-dev/tomorrow-code/issues/new/choose), through
  the issue forms.

## Good first issues

Issues labeled
[`good first issue`](https://github.com/tomorrow-dev/tomorrow-code/labels/good%20first%20issue) are small, well
scoped and need little context. Leave a comment on the issue before you start, so two people do not work on the same
thing.

## Build

Tomorrow Code is a Rust workspace (edition 2024, Rust 1.88 or newer) that runs on Linux, x86_64 and aarch64.

You need:

- a Rust toolchain from [rustup](https://rustup.rs);
- `clang` and `mold` on x86_64: `.cargo/config.toml` links with them;
- `sccache`: `.cargo/config.toml` uses it as the compiler wrapper. To build without it, set `RUSTC_WRAPPER=` (empty);
- `pnpm` and Node.js, only if you change the web client in `web/app`.

Build the binary:

```sh
cargo build -p tmrw
```

The dev profile keeps line numbers only, so a debug build stays small.

## Checks

Run the checks that match your change before you open a pull request.

| When | Command |
| --- | --- |
| Every change, on the crates you touched | `nice -n 19 cargo check -j 6 -p <crates> --all-targets` |
| Every change | `cargo fmt --all --check` |
| Every change | `nice cargo clippy --workspace --all-targets -- -D warnings` |
| Every change | `nice cargo test --workspace --no-fail-fast -- --test-threads=4` |
| `web/` or `crates/tmrw-web-types` changed | `pnpm -C web/app check && git diff --exit-code web/app/src/gen` |
| The `/api/v1` HTTP API changed | `tmrw api openapi \| diff - sdk/openapi.json` |

The second web command fails when the TypeScript types generated from the Rust crates are not committed. The tests
of `tmrw-web-types` write them; run them and commit `web/app/src/gen` with your change:

```sh
cargo test -p tmrw-web-types
```

When the OpenAPI schema changes on purpose, write it back and commit it:

```sh
tmrw api openapi > sdk/openapi.json
```

A change to the core commands also reaches the web client: `crates/tmrw/tests/web_bindings.rs` fails when a variant
of `tmrw_core::Command` is missing from `web/app/src/core/bindings.ts`.

## Repository layout

[docs/concepts/architecture.md](docs/concepts/architecture.md) explains the crates, the core loop, the daemon and the
journal. The short version: `tmrw-core` runs the agent loop, `tmrw-provider` talks to the models, `tmrw-tools`,
`tmrw-sandbox` and `tmrw-policy` run and guard the tools, `tmrw-tui` and `web/app` are the two interfaces, and `tmrw`
is the command line that ties them together.

`docs/internal/` holds the maintainers' working notes (decisions, specs, parity), in French. You do not need them to
contribute.

## Commits

Write commit messages in English with [Conventional Commits](https://www.conventionalcommits.org/): `feat`, `fix`,
`docs`, `refactor`, `perf`, `test`, `style`, `chore`, with the crate or area as scope when it helps.

```text
feat(doctor): tmrw doctor says whether the updates are automatic or frozen
```

One commit is one change. A pull request can hold several commits when each one stands on its own.

## Pull requests

1. Fork the repository and branch from `main`.
2. Make one change per pull request, with a test when you change behavior and a regression test when you fix a bug.
3. Run the checks above.
4. Open the pull request and fill in the template.

The repository has no CI on GitHub. A maintainer reads every pull request, runs the checks on it, and either merges
it or asks for changes. Expect questions on design: the code follows the object and SOLID guidelines of the project,
and a reviewer checks each diff against them.

### How maintainers deliver

Maintainers push their own work straight to `main`, one commit per change, after `cargo check` on the crates they
touched. Every 3 hours the release machine runs the full guard on `main` (format, clippy, the whole test suite). When
it is green, that commit is published as a signed nightly on the `latest` channel. A `stable` release closes each
phase of the roadmap.

Your pull request goes through the same guard once it is merged, so a red check after merge is fixed on `main`, not
in your branch.

## Licensing of contributions

Tomorrow Code is Fair Source under the [Functional Source License 1.1, Apache 2.0 future license](LICENSE)
(FSL-1.1-ALv2). By submitting a contribution, you license it under the same terms as the project (inbound = outbound):
FSL-1.1-ALv2 today, and Apache 2.0 two years after each release, as the license states. You confirm that you have the
right to submit it.

## Next

- [Code of Conduct](CODE_OF_CONDUCT.md)
- [Security policy](SECURITY.md)
- [Architecture](docs/concepts/architecture.md)
