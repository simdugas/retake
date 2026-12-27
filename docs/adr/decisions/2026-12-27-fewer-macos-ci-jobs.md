# Fewer macOS CI jobs (2026-12-27)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| MCI1 | macOS on pushes to `main` | None; narrows FM2. Pull requests keep their one job (the Rust tests on stable), and merge groups, the nightly run and manual runs keep all four. GitHub is short of macOS runners and cancels a job that waits about 15 minutes for one, so all eight runs on `main` from 22 to 26 December failed without a test failing (24 of their 32 macOS jobs never started). The nightly run tests the same commits once a day. Dropping macOS from pull requests instead was not chosen: it is the only macOS check before a merge | Accepted → ADR 0016 item 2 |
