# Faster merges (2026-12-08)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| FM1 | CI triggers | `pull_request`, `push` to `main` only, `merge_group`, a nightly `schedule` and `workflow_dispatch`; not tags, which the Release workflow checks itself | Accepted → ADR 0016 item 1 |
| FM2 | macOS on pull requests | One job, the Rust tests on stable; the other three macOS jobs run on `main`, in a merge group, nightly and by hand. Job names do not depend on the event, so they can be required checks | Accepted → ADR 0016 item 2 |
| FM3 | Cancelling runs | A pull request's new push cancels its older run; any other run is never cancelled, not even while waiting (a group of its own) | Accepted → ADR 0016 item 3 |
| FM4 | Rust caches | Saved by runs on `main` only; pull requests restore them. Branch and pull request caches had pushed the repository past the 10 GB limit, evicting `main`'s | Accepted → ADR 0016 item 4 |
| FM5 | Changelog entries | One fragment per change in `changelog.d/`, assembled into `[Unreleased]` when preparing a release; a release tag with fragments left fails. Existing `[Unreleased]` entries stay where they are | Accepted → ADR 0016 item 5 |
| FM6 | Decision log | New rounds are files in `docs/adr/decisions/`; `decision-log.md` keeps the earlier rounds and points to the directory; citations are checked by a test | Accepted → ADR 0016 item 6 |
