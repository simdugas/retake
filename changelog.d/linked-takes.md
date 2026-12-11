### Fixed

- `retake clean` no longer deletes a blob that only a linked take uses. When a take is a
  symbolic link, it names the link, removes no blobs and exits 2. It still removes
  leftover `.partial` files.
- `retake clean --dry-run` says which resources `retake clean` would save, and exits 2 if
  it could not save them.
- `retake reap` warns about each take that is a symbolic link, since it cannot list the
  resources in it.
- `retake reap` exits 2 when `_resource.take` is a broken link, as it does for any other
  link there.
- `retake finalize` warns about each `.partial` file that is a symbolic link, which it
  does not finalize.
