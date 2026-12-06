# Installation

Retake is one binary, `retake`. It runs on macOS (Apple Silicon and Intel) and Linux
(x86_64 and arm64). Windows is not supported yet: forwarding signals to the wrapped
command uses Unix calls.

> **Not released yet.** The packages below are what the first release will publish
> ([ADR 0013](https://github.com/simdugas/retake/blob/main/docs/adr/0013-release-and-distribution.md)).
> Until then, build from source.

## With the pytest plugin (Python)

```sh
pip install pytest-retake
```

`pytest-retake` depends on `retake-cli`, a wheel that contains the `retake` binary, so
this installs both and needs no Rust toolchain. `pip install retake-cli` installs the
binary alone. The two packages and Retake share one version number.

## Prebuilt binaries

Each [GitHub Release](https://github.com/simdugas/retake/releases) has archives for every
platform, with checksums, and a shell installer:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/simdugas/retake/releases/latest/download/retake-installer.sh | sh
```

The installer puts `retake` in `$CARGO_HOME/bin` (`~/.cargo/bin`). The Linux binaries are
statically linked (musl) and run on any distribution.

## Homebrew

Each GitHub Release has a Homebrew formula, `retake.rb`, among its files. There is no
Homebrew tap yet, so `brew install retake` does not find it; you can add the formula to a
tap of your own (`brew tap-new`), or use the shell installer above.

## From crates.io

```sh
cargo install --locked retake
```

## From source

Retake needs Rust 1.88 or later (the minimum supported version, `rust-version` in
`Cargo.toml`) and a C compiler: the HTTP client uses reqwest's rustls backend, which
depends on `aws-lc-rs`.

```sh
git clone https://github.com/simdugas/retake
cd retake
cargo build --release
./target/release/retake --version
```

The pytest plugin's tests run pytest under the `retake` binary built with `cargo build`:

```sh
cargo build
cd python/pytest-retake
uv sync
uv run pytest
```

See [`CONTRIBUTING.md`](https://github.com/simdugas/retake/blob/main/CONTRIBUTING.md) for
the full set of checks.
