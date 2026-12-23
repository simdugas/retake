<p align="center">
  <img src="docs/assets/banner.svg" alt="retake: a vintage film reel unwinding film that a pair of scissors is cutting" width="75%">
</p>

<p align="center">
  <a href="https://github.com/simdugas/retake/actions/workflows/ci.yml"><img src="https://github.com/simdugas/retake/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://crates.io/crates/retake"><img src="https://img.shields.io/crates/v/retake?cacheSeconds=3600" alt="crates.io"></a>
  <a href="https://pypi.org/project/pytest-retake/"><img src="https://img.shields.io/pypi/v/pytest-retake?cacheSeconds=3600" alt="PyPI"></a>
  <img src="https://img.shields.io/badge/MSRV-1.88-blue" alt="MSRV 1.88">
  <a href="#licence"><img src="https://img.shields.io/badge/licence-MIT%20OR%20Apache--2.0-blue" alt="Licence: MIT OR Apache-2.0"></a>
</p>

# Retake

Retake records real LLM API exchanges into "take" files and replays them
deterministically in tests, for any language or SDK.

Test runs that call a live LLM API are flaky because the model may answer differently from
run to run. They are slow, cost money, and need an API key. Retake runs your tests once
against the real API and records every exchange. After that, the `retake` command replays
the recording. No request reaches the API, and no API key is needed. You get the same
responses on every test run.

## How it works

Retake spins up a local proxy around any command, such as a pytest runner, a script, or a
binary. This command must honour `ANTHROPIC_BASE_URL` or `OPENAI_BASE_URL`. Secrets
matching a configured pattern are redacted before any bytes are written to disk.

## Quick start

This quick start guide uses examples available in the repository. Clone it to follow
along.

```sh
git clone https://github.com/simdugas/retake.git
cd retake
```

Install Retake from crates.io. For other methods, see
[Installation](docs/guide/src/installation.md).

```sh
cargo install --locked retake
```

**Replay** the committed take of [`examples/refund`](examples/refund/main.rs), an agent
that uses tools to look up and refund an order. It needs no API key, and no request
reaches the API.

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

**Record** your own takes. This makes real API calls, billed to your key, and writes take
files.

```sh
ANTHROPIC_API_KEY=... ANTHROPIC_MODEL=claude-haiku-5-5 \
  retake record -- <your-command>
```

### Next steps

More features are available as shown in the documentation listed below, including a pytest
plugin.

Other examples, including pytest suites and a curl client, are in
[`examples/`](examples).

## Development status

Retake is a new project in active development. It currently supports the Anthropic
Messages API and the OpenAI Chat Completions API on macOS and Linux. The take format may
change before 1.0; `retake upgrade` can migrate older takes. For more details, see
[Status](docs/guide/src/introduction.md#status).

## Documentation

- [Retake User Guide](https://simdugas.github.io/retake/)
- [Architecture Decision Records](docs/adr/README.md): why Retake works the way it does.
- [CHANGELOG](CHANGELOG.md), [CONTRIBUTING](CONTRIBUTING.md), [SECURITY](SECURITY.md).

## Licence

Licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT licence](LICENSE-MIT), at your option.
