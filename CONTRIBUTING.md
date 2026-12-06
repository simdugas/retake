# Contributing to Retake

Thanks for your interest. This file covers how the project is organised, how to build and
test it, and what a change needs before it can be merged.

## How decisions are made

Design decisions are recorded as Architecture Decision Records in
[`docs/adr/`](docs/adr/README.md), with the reasoning behind each answer in
[`docs/adr/decision-log.md`](docs/adr/decision-log.md). Read the ADRs that touch your change
first. If a change contradicts an ADR, or the ADRs do not cover it, open an issue to discuss
it before writing code; accepted changes update the ADR in the same pull request.

## Repository layout

| Path | Contents |
|---|---|
| `src/` | The `retake` binary and library (Rust) |
| `tests/` | Integration tests that run the real binary against local mocks |
| `python/pytest-retake/` | The pytest plugin (Python) |
| `examples/` | Example agents and their recorded takes |
| `schema/` | JSON Schemas for takes, `retake.toml` and `--json` output |
| `docs/adr/` | Architecture Decision Records |

## Building and testing

You need Rust 1.88 or later (the MSRV, `rust-version` in `Cargo.toml`), a C compiler (for
`aws-lc-rs`), and [uv](https://docs.astral.sh/uv/) for the Python
plugin.

```sh
cargo build --bins --examples
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test

cd python/pytest-retake
uv run ruff check . && uv run ruff format --check .
uv run pytest
```

CI runs the same checks on Linux and macOS, on the minimum supported Rust version and on the
latest stable.

## Rules for tests

- **No live API calls.** Tests use local mock servers (`127.0.0.1`). A change that makes a
  test reach a real provider, even by accident, will not be merged.
- **No real secrets**, not even revoked ones. Use obviously fake values that still match the
  pattern under test.
- **Committed takes under `examples/` must keep replaying** and must pass `retake check`.
  Re-recording them needs a real API key and is done by a maintainer.
- Every take, `retake.toml` and `--json` output written in tests is validated against the
  schemas in `schema/`; keep the schemas in step with the code.

## Pull requests

- Keep commits small and focused; each commit should build and pass the tests on its own.
- Describe what changed and why, and link the ADR or issue it relates to.
- Add an entry under `Unreleased` in [`CHANGELOG.md`](CHANGELOG.md) for user-visible
  changes.
- Security problems: see [`SECURITY.md`](SECURITY.md) instead of opening a pull request or
  issue.

## Licence

Retake is licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT licence](LICENSE-MIT), at your option. Unless you explicitly state otherwise, any
contribution you intentionally submit for inclusion in the work, as defined in the Apache-2.0
licence, is dual licensed as above, without any additional terms or conditions.
