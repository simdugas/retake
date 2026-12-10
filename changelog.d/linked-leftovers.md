### Fixed

- `retake upgrade` no longer skips takes that are symbolic links. It reports them and
  exits 1.
- `retake clean` no longer skips `.partial` files that are symbolic links. It removes the
  link and leaves its target alone.
