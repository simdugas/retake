# retake-cli

The [Retake](https://github.com/simdugas/retake) command-line tool, packaged as a Python
wheel. Installing it puts the `retake` binary on your `PATH`; no Rust toolchain is needed.

```sh
pip install retake-cli
retake --version
```

Most Python users install it indirectly through
[`pytest-retake`](https://pypi.org/project/pytest-retake/), which depends on it.

Retake records real LLM API exchanges into take files and replays them deterministically
in tests. See the [guide](https://simdugas.github.io/retake/) for how to use it.

Wheels are built for macOS (arm64, x86_64) and Linux (x86_64, aarch64). Windows is not
supported yet. The version of this package is the version of Retake it contains.

Licensed under either of the Apache License, Version 2.0 or the MIT licence, at your
option.
