### Fixed

- `retake record` refuses to record over a take that is a symbolic link, or that it may
  not read, before it sends any request. It used to replace the take, and `retake reap`
  could no longer find the resources recorded in it.
- `retake record` warns when the take it replaces holds lines it cannot read, since
  `retake reap` cannot list a resource recorded there.
- A symbolic link that leads nowhere no longer passes for a missing file. At
  `_session.take` it hid the takes that depend on it from `retake record` and
  `retake finalize`, which now exit 2. At a take's name, `retake replay` now says that it
  is a link. `retake finalize` exits 2 when `_session.take.partial` is one.
- Messages that name a file in the takes directory escape its name, so a file committed
  there cannot send control sequences to the terminal or forge a line of output.
