### Fixed

- `retake check` no longer skips a take or `.partial` file that is a symbolic link. It
  reports an error and exits 1. `retake ls` and `retake show` no longer skip a linked take
  either.
- The error for a take that cannot be opened names the file once. It named it up to three
  times.
