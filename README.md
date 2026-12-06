<p align="center">
  <img src="docs/assets/banner.svg" alt="retake: a vintage film reel unwinding film that a pair of scissors is cutting" width="75%">
</p>

# Retake

Retake records real LLM API exchanges into "take" files and replays them
deterministically in tests, for any language or SDK.

Tests of LLM agents that call a live API are flaky (the model answers differently from
run to run), slow, cost money on every run, and need an API key wherever they run,
including CI. Retake runs your test command once against the real API and records every
request and response. After that, the same command replays from the recording: no
network, no API key, and the same responses every time.

It works as a local proxy around any command (a test runner, a script, a binary) whose
SDK honours `ANTHROPIC_BASE_URL`, and a pytest plugin gives every test its own take.
Secrets matching a configured pattern are redacted before any byte is written to disk.
Content Retake cannot scan is never written unless you opt in with `--allow-unscanned`.

Retake is at 0.1. It supports the Anthropic Messages API on macOS and Linux. The take
format may still change before 1.0; `retake upgrade` migrates takes when it does. See
[Status](docs/guide/src/introduction.md#status).

## Quick start

Install Retake:

```sh
cargo install --locked retake
```

`pip install retake-cli`, a shell installer and prebuilt archives also work; see
[Installation](docs/guide/src/installation.md).

The example agents live in this repository, so clone it to try them (building them needs
Rust 1.88 or later and a C compiler):

```sh
git clone https://github.com/simdugas/retake
cd retake
```

**Replay** the committed take of [`examples/refund`](examples/refund/main.rs), an agent
that uses tools to look up and refund an order. No API key, and no request reaches the
API (the first `cargo run` downloads and compiles the example's dependencies):

```sh
env -u ANTHROPIC_API_KEY ANTHROPIC_MODEL=claude-haiku-5-5 \
  retake replay --takes-dir examples/refund -- cargo run -q --example refund
```

```text
> refund half of order 100
...
> Order 100 has been refunded half its total: $40.00 (4000 cents) of the $80.00 order. It had no prior refunds.
retake: replayed 3 exchange(s) from examples/refund/_main.take
retake: matches: 3 exact, 0 with rules
```

A request that differs from the recording (try `ANTHROPIC_MODEL=claude-sonnet-5-5`) gets
an error that names the difference, and the run exits non-zero.

**Record** your own (real, billed API calls; writes `my-takes/_main.take`):

```sh
ANTHROPIC_API_KEY=... ANTHROPIC_MODEL=claude-haiku-5-5 \
  retake record --takes-dir my-takes -- cargo run -q --example refund
```

**pytest:** with the [`pytest-retake`](python/pytest-retake) plugin, each test case gets
its own take. In your own project, `pip install pytest-retake` installs the plugin and
the `retake` command. To replay the example suite in
[`examples/pytest_refund`](examples/pytest_refund) (`--with ./python/pytest-retake` uses
the plugin from the clone and builds its `retake-cli` dependency from source, which takes
a minute or two the first time):

```sh
env -u ANTHROPIC_API_KEY ANTHROPIC_MODEL=claude-haiku-5-5 \
  retake replay --takes-dir examples/pytest_refund/takes \
  -- uv run --with anthropic --with pytest --with ./python/pytest-retake \
  pytest examples/pytest_refund
```

Use `retake record` with the same arguments to re-record it.

More examples: [`examples/pytest_docs`](examples/pytest_docs) (Files API upload, blobs,
normalization, redaction) and [`examples/curl`](examples/curl) (a shell script client).

## Documentation

- [The guide](docs/guide/src/SUMMARY.md): installation, how it works, pytest, the take
  file, redaction, normalization rules, binary content, server-side resources, checking
  takes, and the `retake.toml` and CLI references. Each release publishes it at
  <https://simdugas.github.io/retake/>.
- [Architecture Decision Records](docs/adr/README.md): why Retake works the way it does.
- [CHANGELOG](CHANGELOG.md), [CONTRIBUTING](CONTRIBUTING.md), [SECURITY](SECURITY.md).

## Licence

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT licence](LICENSE-MIT), at your option.
