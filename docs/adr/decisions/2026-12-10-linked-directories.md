# Linked directories (2026-12-10)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| LD1 | Directories that are links | Refused at any level inside the takes directory, `_blobs/` included, for every read and write. The takes directory itself and those above it may be links. A takes directory is committed, so a pull request could make a recording write outside it | Accepted → ADR 0003 item 10 |
| LD2 | How it is enforced | One type, `TakesDir`, checks each directory below the takes directory before a path is used. A change made between the check and the use is not covered: a commit cannot make one | Accepted → ADR 0003 item 10 |
| LD3 | Reporting linked directories | Supersedes LT2. `check` reports an error and exits 1, since replay now refuses them. `ls`, `show`, `reap` and `finalize` warn; `upgrade` and `clean` fail. A link that leads nowhere is reported the same way | Accepted → ADR 0003 item 10 |
| LD4 | `upgrade` and linked takes | Reported, not followed, and the command exits 1. Skipping them said that nothing was left to upgrade | Accepted → ADR 0003 item 10 |
| LD5 | `clean` and linked `.partial` files | The link is removed, never its target, as a write already does with a link at a temporary name. It saves no resources, since reading them would follow the link | Accepted → ADR 0003 item 10 |
