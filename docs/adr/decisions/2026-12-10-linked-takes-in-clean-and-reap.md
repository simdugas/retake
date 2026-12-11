# Linked takes in clean, reap and finalize (2026-12-10)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| LC1 | `clean` and linked takes | As for a linked directory (LD3): the other leftovers are removed, no blobs are, and the command fails. Ignoring the link deleted blobs that only that take used, and someone who replaced the link with the real file had lost them | Accepted → ADR 0003 item 10 |
| LC2 | `clean` and other links | A linked `.partial` does not stop blobs being removed, so LD5 stands: a `.partial` keeps no blob even when it is a real file. Nor does a linked `_resource.take`, which refers to none | Accepted → ADR 0003 item 10 |
| LC3 | `reap` and `finalize` | `reap` warns about each linked take and `finalize` about each linked `.partial`; the exit code does not change. `reap` says nothing of a linked `.partial`, as it reads none | Accepted → ADR 0003 item 10 |
| LC4 | `reap` and a linked `_resource.take` | Refused wherever the link leads, before anything is deleted. A broken link had passed for a missing file, and recording what was deleted would have replaced it | Accepted → ADR 0003 item 10 |
| LC5 | `clean --dry-run` | Names the resources `clean` would save to `_resource.take`, and fails when it could not save them, so the two agree | Accepted → ADR 0003 items 9 and 10 |
