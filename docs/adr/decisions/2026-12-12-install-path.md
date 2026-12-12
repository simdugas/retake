# Where the shell installer puts `retake` (2026-12-12)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| IP1 | Default folder | `$XDG_BIN_HOME`, else `$XDG_DATA_HOME/../bin`, else `~/.local/bin`, as uv's installer does; was `$CARGO_HOME/bin`. `~/.cargo/bin` is Cargo's folder, and people who never use Cargo should not get one | Accepted → ADR 0013 item 1 |
| IP2 | Choosing a folder | Documented in the guide: `RETAKE_INSTALL_DIR` (binary straight into that folder, `PATH` set up), `RETAKE_UNMANAGED_INSTALL` (same, no profile changes; for CI and containers) and `RETAKE_NO_MODIFY_PATH=1` (usual folder, no profile changes). These come with cargo-dist's installer; Retake adds none of its own | Accepted → ADR 0013 item 1 |
| IP3 | Earlier installs | The installer does not move or delete the copy an earlier one put in `~/.cargo/bin`: that file may be Cargo's. The guide and the changelog tell people to delete it, and the installer warns when it shadows the new copy | Accepted → ADR 0013 item 1 |
