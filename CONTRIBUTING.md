# Contributing to Retake

Thanks for your interest. This file covers how the project is organised, how to build and
test it, and what a change needs before it can be merged.

## How decisions are made

Design decisions are recorded as Architecture Decision Records in
[`docs/adr/`](docs/adr/README.md), with the reasoning behind each answer in the decision
log: [`docs/adr/decision-log.md`](docs/adr/decision-log.md) for the earlier rounds, and
one file per round since ADR 0016 in
[`docs/adr/decisions/`](docs/adr/decisions/README.md). Read the ADRs that touch your change
first. If a change contradicts an ADR, or the ADRs do not cover it, open an issue to discuss
it before writing code; accepted changes update the ADR in the same pull request.

## Repository layout

| Path | Contents |
|---|---|
| `src/` | The `retake` binary and library (Rust) |
| `tests/` | Integration tests that run the real binary against local mocks |
| `python/pytest-retake/` | The pytest plugin (Python) |
| `python/retake-cli/` | The Python wheel that bundles the `retake` binary (maturin) |
| `examples/` | Example agents and their recorded takes |
| `schema/` | JSON Schemas for takes, `retake.toml` and `--json` output |
| `docs/guide/` | The user guide (mdBook) |
| `docs/adr/` | Architecture Decision Records |

## Building and testing

You need Rust 1.88 or later (the MSRV, `rust-version` in `Cargo.toml`), a C compiler (for
`aws-lc-rs`), and [uv](https://docs.astral.sh/uv/) for the Python plugin.

```sh
cargo build --bins --examples
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
python3 .github/scripts/check-escape-hatches.py   # comment rules in AGENTS.md
python3 .github/scripts/changelog.py check        # changelog fragments

cd python/pytest-retake
uv run ruff check . && uv run ruff format --check .
uv run pytest
```

The user docs run an installed `retake` (`cargo install retake`). When you work on Retake,
test your own build instead: run `./target/debug/retake` (or `cargo run -- ...`) where the
docs say `retake`, e.g.
`./target/debug/retake replay --takes-dir examples/refund -- ./target/debug/examples/refund`.
A `retake` on your `PATH` is a released version and does not include your changes. The
tests do not use it: the Rust integration tests run the binary Cargo builds, and the
plugin's end-to-end tests run `$RETAKE_BIN`, else `target/debug/retake`.
Likewise, the docs' pytest commands take the plugin from PyPI (`uv run --with
pytest-retake`); use `--with ./python/pytest-retake` to run your checkout's plugin, which
also builds `retake-cli` from the working tree (see the plugin's README).

CI runs the same checks on Linux and macOS, on the minimum supported Rust version and on the
latest stable (formatting and clippy on stable only). On a pull request, macOS runs only
the Rust tests on stable; pushes to `main` run on Linux only; the nightly run and a manual
run (Actions → CI → "Run workflow") run every combination
([ADR 0016](docs/adr/0016-merging-pull-requests.md)). A new push to a pull request cancels
its previous run. In `python/pytest-retake`, uv builds
the `retake-cli` dependency from the working tree; see the plugin's README.

The guide is built with [mdBook](https://rust-lang.github.io/mdBook/); CI also checks its
links with [lychee](https://lychee.cli.rs/):

```sh
docs/guide/cli-reference.sh       # after changing a command's help text
docs/guide/build.sh               # builds docs/guide/book/
lychee --offline --include-fragments 'docs/guide/src/*.md' README.md
```

Markdown files are linted with [rumdl](https://github.com/rvben/rumdl), configured in
`.rumdl.toml` (90-column prose, `-` bullets, ATX headings, fenced code blocks). CI runs
rumdl 0.3.10 (`.github/scripts/install-guide-tools.sh`); use the same version locally, e.g.
`uv tool install rumdl==0.3.10` or `cargo install --locked rumdl@0.3.10`:

```sh
rumdl check     # what CI runs
rumdl fmt       # fixes most findings; rewrap overlong lines by hand
```

To run it before every commit, add `rumdl check` to `.git/hooks/pre-commit`.

User-visible behaviour is documented in the guide (`docs/guide/src/`); keep it in step with
the code.

## Rules for tests

- **No live API calls.** Tests use local mock servers (`127.0.0.1`). A change that makes a
  test reach a real provider, even by accident, will not be merged.
- **No real secrets**, not even revoked ones. Use obviously fake values that still match the
  pattern under test.
- **Committed takes under `examples/` must keep replaying** and must pass `retake check`.
  Re-recording them needs a real API key and is done by a maintainer.
- Every take, `retake.toml` and `--json` output written in tests is validated against the
  schemas in `schema/`, as are the guide's `retake.toml` examples; keep the schemas in step
  with the code.

## Pull requests

- Keep commits small and focused; each commit should build and pass the tests on its own.
- Describe what changed and why, and link the ADR or issue it relates to.
- For a user-visible change, add a changelog fragment, `changelog.d/<short-slug>.md`,
  instead of editing [`CHANGELOG.md`](CHANGELOG.md): a section heading (`### Added`,
  `### Changed`, `### Deprecated`, `### Removed`, `### Fixed` or `### Security`), a blank
  line, and the entry's bullets ([`changelog.d/README.md`](changelog.d/README.md)).
  `python3 .github/scripts/changelog.py check` checks it, as CI does.
- A new round of design decisions goes in a new file in
  [`docs/adr/decisions/`](docs/adr/decisions/README.md), not at the end of
  `decision-log.md`.
- Security problems: see [`SECURITY.md`](SECURITY.md) instead of opening a pull request or
  issue.

## Licence

Retake is licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT licence](LICENSE-MIT), at your option. Unless you explicitly state otherwise, any
contribution you intentionally submit for inclusion in the work, as defined in the Apache-2.0
licence, is dual licensed as above, without any additional terms or conditions.

## Releasing

Maintainers only. Retake, `retake-cli` and `pytest-retake` share one version
([ADR 0013](docs/adr/0013-release-and-distribution.md)):

1. Set the version in `Cargo.toml` and in `python/pytest-retake/pyproject.toml` (its
   `version` and its `retake-cli==` dependency); `retake-cli` takes the crate's version.
2. Run `python3 .github/scripts/changelog.py assemble`, which moves the fragments in
   `changelog.d/` into `## [Unreleased]` in `CHANGELOG.md` and deletes them; read the
   result. Then rename `## [Unreleased]` to `## [X.Y.Z] - YYYY-MM-DD`; that section
   becomes the release notes. Commit both and merge them before tagging: the Release
   workflow refuses a tag while fragments remain.
3. Run the Release workflow by hand (a dry run that publishes nothing) and check it
   passes.
4. Push the tag `vX.Y.Z`. The Release workflow builds everything, then, after a reviewer
   approves the `release` and `release-pytest` environments in the run's "Review
   deployments" dialog, creates the GitHub Release and publishes to crates.io and PyPI by
   trusted publishing (`pytest-retake` after `retake-cli`). Its last job, after the
   GitHub Release, calls the Pages workflow, which deploys the guide, with the schemas, to
   <https://simdugas.github.io/retake/>, so the site always matches the latest approved
   release.

**The guide's site** is deployed by `.github/workflows/pages.yml`, which the Release
workflow calls when it publishes; pushing a tag does not run it directly. It deploys only
the newest release tag (pre-release tags, and patch tags on an older line, do not). To
redeploy, for example after the deployment failed, run the Pages workflow by hand and
choose the newest release tag under "Use workflow from"; this does not rerun the release.
Run on a branch, it only builds. A documentation fix reaches the site with the next
release. Before the first release the owner, once:

1. In Settings → Pages, sets Source to "GitHub Actions" (this also creates the
   `github-pages` environment).
2. In Settings → Environments → `github-pages`, under "Deployment branches and tags",
   chooses "Selected branches and tags" and adds a tag rule `v*` (removing any branch
   rule), so only release tags can deploy.

Until then, the Pages workflow's `deploy` job fails at `configure-pages` and nothing is
deployed; in a release, that marks the Release run failed after everything else is
published.

**The first crates.io release** is different: crates.io only accepts trusted publishing for
a crate that already exists. For 0.1.0 the owner publishes `retake` once by hand, from the
commit to be tagged, with a short-lived API token (scope `publish-new`, expiring within a
day), then configures the crate's trusted publisher (repository `simdugas/retake`, workflow
`release.yml`, environment `release`) and revokes the token. Do this before pushing the tag:
the Release workflow's `publish-crates` job skips a version already on crates.io. From the
next release on, the workflow publishes the crate.

**PyPI** needs no manual upload, but each project gets a pending trusted publisher before
its first release, and PyPI allows only one per repository, workflow and environment, so
each has its own environment. The owner, once:

1. Adds the pending publisher for `retake-cli`: repository `simdugas/retake`, workflow
   `release.yml`, environment `release`.
2. Adds the pending publisher for `pytest-retake`: the same, with environment
   `release-pytest`.
3. Creates the `release-pytest` environment in Settings → Environments like `release`: a
   required reviewer, and under "Deployment branches and tags" a tag rule `v*`.

One "Review deployments" dialog approves both environments: tick both. If
`release-pytest` is not listed yet (its job waits for `retake-cli`'s), approve it there
when it appears.
