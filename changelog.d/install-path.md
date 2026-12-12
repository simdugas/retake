### Changed

- The shell installer puts `retake` in `~/.local/bin` (or `$XDG_BIN_HOME`, if set) instead
  of `~/.cargo/bin`, and adds that folder to your `PATH`. `RETAKE_INSTALL_DIR` now
  installs straight into the folder you name, not into a `bin` folder inside it. The
  [installation guide](https://simdugas.github.io/retake/installation.html) shows how to
  choose another folder or leave your shell profiles alone.
- If you used the installer before, its old copy stays in `~/.cargo/bin` and may still be
  the one your shell runs; the installer warns that `retake` is "shadowed". Delete it with
  `rm ~/.cargo/bin/retake`.
