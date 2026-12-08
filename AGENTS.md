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
cd python/pytest-retake
uv run ruff check . ../../examples/pytest_refund ../../examples/pytest_docs
```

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
