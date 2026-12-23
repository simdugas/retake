# Agent instructions

Read [CONTRIBUTING.md](CONTRIBUTING.md) for the layout and workflow. Design decisions are
ADRs in [`docs/adr/`](docs/adr/README.md); read the ones your change touches.

## Checks

Run these before you finish; CI runs them too:

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
python3 .github/scripts/check-escape-hatches.py
python3 .github/scripts/changelog.py check
rumdl check .
cd python/pytest-retake
uv run ruff check . ../../examples/pytest_refund ../../examples/pytest_docs \
  ../../.github/scripts/changelog.py ../../.github/scripts/test_changelog.py
```

## Changelog and decision log

Never edit `CHANGELOG.md` or append to `docs/adr/decision-log.md`: every pull request
would conflict with every other one ([ADR 0016](docs/adr/0016-merging-pull-requests.md)).

- A user-visible change adds `changelog.d/<short-slug>.md`: one heading (`### Added`,
  `### Changed`, `### Deprecated`, `### Removed`, `### Fixed` or `### Security`), a blank
  line, then the entry's bullets. One fragment per section; see
  [changelog.d/README.md](changelog.d/README.md).
- A new round of decisions is a new file, `docs/adr/decisions/YYYY-MM-DD-<slug>.md`, with
  the decision log's heading and table, and row IDs with a prefix no earlier round uses;
  see [docs/adr/decisions/README.md](docs/adr/decisions/README.md).

## Comments

- Keep `///` and `//!` doc comments: they are the public API docs.
- Keep comments that cite an ADR or decision (`// ADR 0007 item 17: ...`). If a behaviour
  needs a reason that is not recorded anywhere, add it to an ADR in `docs/adr/`, not a
  comment.
- Short labels on test cases are fine.
- Never write a comment explaining why something is left broken, temporary or skipped.
  Fix it, or stop and say what is blocking you.
- Don't write comments that restate what the code does.

These are enforced. Clippy denies `todo!`, `unimplemented!`, `dbg!` and `#[allow]`
(`[lints.clippy]` in `Cargo.toml`). `.github/scripts/check-escape-hatches.py` fails on
TODO, FIXME, HACK, XXX, "workaround" or "for now" in a Rust or Python comment (not doc
comments or docstrings), and on `#[ignore]` tests. Ruff's `FIX` and `TD` rules
(`python/pytest-retake/pyproject.toml`) also reject TODO, FIXME, XXX and HACK in Python.
Suppress a lint only when it is truly unavoidable, with `#[expect(lint, reason = "...")]`
(in Python, `# noqa: RULE` plus a reason); never to get a check to pass.
