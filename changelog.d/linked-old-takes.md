### Fixed

- `retake record` refuses to record over a take that is a symbolic link, or that it may
  not read, before it sends any request. It used to replace the take, and `retake reap`
  could no longer find the resources recorded in it.
- `retake record` warns when the take it replaces holds lines it cannot read, since
  `retake reap` cannot list a resource recorded there.
