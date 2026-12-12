# Installation

Retake is one binary, `retake`. It runs on macOS (Apple Silicon and Intel) and Linux
(x86_64 and arm64). Windows is not supported yet: forwarding signals to the wrapped
command uses Unix calls.

## From crates.io

```sh
cargo install --locked retake
```

This needs Rust 1.88 or later and a C compiler (see [From source](#from-source)).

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

The Linux binaries are statically linked (musl) and run on any distribution.

### Where the installer puts `retake`

The installer puts `retake` in `~/.local/bin`. If you set `XDG_BIN_HOME`, it uses that
folder instead; if you set `XDG_DATA_HOME` but not `XDG_BIN_HOME`, it uses
`$XDG_DATA_HOME/../bin`.

To make `retake` run from any folder, the installer adds that folder to your `PATH`. It
writes a small script, `~/.config/retake/env.sh` (and `env.fish` for fish), and adds a
line that runs it to `~/.profile`, `~/.zshrc`, and to `~/.bashrc`, `~/.bash_profile` and
`~/.bash_login` if they exist. For fish, it adds `~/.config/fish/conf.d/retake.env.fish`.
If the folder is already on your `PATH`, it changes none of these files.

Open a new terminal afterwards, or run the `source` command the installer prints, so your
shell finds `retake`.

### Choosing another folder

The installer reads three environment variables. Set them for the `sh` that runs it, as in
the examples.

`RETAKE_INSTALL_DIR` installs `retake` straight into the folder you name (not into a `bin`
folder inside it), and adds that folder to your `PATH` as above:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/simdugas/retake/releases/latest/download/retake-installer.sh | RETAKE_INSTALL_DIR="$HOME/bin" sh
```

`RETAKE_UNMANAGED_INSTALL` also installs `retake` straight into the folder you name, but
changes no shell profile and writes nothing else. Use it in CI and containers, where you
set `PATH` yourself. In GitHub Actions, for example:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/simdugas/retake/releases/latest/download/retake-installer.sh | RETAKE_UNMANAGED_INSTALL="$HOME/retake-bin" sh
echo "$HOME/retake-bin" >> "$GITHUB_PATH"
```

`RETAKE_NO_MODIFY_PATH=1` installs to the usual folder but leaves your shell profiles
alone. Add the folder to your `PATH` yourself:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/simdugas/retake/releases/latest/download/retake-installer.sh | RETAKE_NO_MODIFY_PATH=1 sh
export PATH="$HOME/.local/bin:$PATH"   # in your shell profile
```

### If you installed Retake 0.2.2 or earlier with the installer

Up to Retake 0.2.2, the installer put `retake` in `~/.cargo/bin`. Installing again puts
a new copy in `~/.local/bin` but leaves the old one where it was. If `~/.cargo/bin` comes
first on your `PATH`, your shell keeps running the old copy; the installer warns that
`retake` is "shadowed" when this happens. Delete the old copy so the new one runs:

```sh
rm ~/.cargo/bin/retake
```

If that copy came from `cargo install` instead, remove it with `cargo uninstall retake`.

## Homebrew

Each GitHub Release has a Homebrew formula, `retake.rb`, among its files. There is no
Homebrew tap yet, so `brew install retake` does not find it; you can add the formula to a
tap of your own (`brew tap-new`), or use the shell installer above.

## From source

Retake needs Rust 1.88 or later (the minimum supported version, `rust-version` in
`Cargo.toml`) and a C compiler: the HTTP client uses reqwest's rustls backend, which
depends on `aws-lc-rs`.

```sh
git clone https://github.com/simdugas/retake
cd retake
cargo install --locked --path .
retake --version
```

To work on Retake itself, see
[`CONTRIBUTING.md`](https://github.com/simdugas/retake/blob/main/CONTRIBUTING.md), which
covers building, the tests and the other checks.
