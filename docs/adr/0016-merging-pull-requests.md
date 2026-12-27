# 0016. Merging pull requests

- Status: Accepted
- Date: 2026-12-08
- Deciders: project owner

## Context

Pull requests merge rebase-only, and the branch ruleset requires a branch to be up to date
with `main`, so they merge one at a time: merge one, rebase the next, wait for CI, repeat.
Two things made each round slow:

- **CI.** The workflow ran on `push` to every branch and on `pull_request`, so every push
  to a pull request started two full runs. Each ran Rust (1.88 and stable) and the pytest
  plugin (Python 3.10 and 3.13) on Linux and on macOS; the macOS jobs waited 30 to 60
  minutes for a runner and were often cancelled before running a step. The Rust caches of
  every branch and pull request also pushed the repository past GitHub's 10 GB cache
  limit, evicting `main`'s caches that the next pull request would have restored.
- **Shared files.** Every pull request added to the `[Unreleased]` section of
  `CHANGELOG.md` and a dated section at the end of `docs/adr/decision-log.md`, so every
  rebase after a merge conflicted in both.

## Decision

### CI (`.github/workflows/ci.yml`)

1. **Triggers.** CI runs on `pull_request`, on `push` to `main` only, on `merge_group`
   (ready for a merge queue; it does nothing until one is enabled), nightly on a
   `schedule`, and by hand (`workflow_dispatch`). It does not run on tags: the Release
   workflow runs its own build and checks, does not wait for CI, and a release tag names a
   commit that CI already tested on `main` (on Linux; item 2).
2. **Platforms by event.** On a pull request, every Linux job runs in full (Rust 1.88 and
   stable, Python 3.10 and 3.13), and macOS runs once: the Rust tests on stable. A push to
   `main` runs the Linux jobs only: GitHub cancels a macOS job that waits about 15 minutes
   for a runner, which failed most runs on `main` without a test failing (decision MCI1).
   A merge group, the nightly run and a manual run have every macOS job (Rust 1.88 and
   stable, pytest on Python 3.10 and 3.13). The matrix excludes jobs by event; a job's
   name does not depend on the event, so the checks a pull request produces keep the same
   names everywhere and can be required.
3. **Concurrency.** A new push to a pull request cancels that pull request's older run.
   Every other run has a concurrency group of its own and is never cancelled: a shared
   group for `main` would cancel a run that is still waiting whenever a newer one queues,
   even with `cancel-in-progress: false`.
4. **Caches.** Only runs on `main` save Rust caches (`cache-save-if`); pull requests
   restore `main`'s, which GitHub lets a pull request read, and save none.

### Shared files

5. **Changelog fragments.** A change adds one file to `changelog.d/`, `<short-slug>.md`,
   holding a Keep a Changelog section heading (`### Fixed`) and its entry, instead of
   editing `CHANGELOG.md`. CI checks every fragment on each pull request
   (`.github/scripts/changelog.py check`, job `changelog`). Preparing a release, the
   maintainer runs `changelog.py assemble`, which moves the fragments into `[Unreleased]`
   in Keep a Changelog order (Added, Changed, Deprecated, Removed, Fixed, Security; within
   a section, existing entries first, then fragments by file name) and deletes them,
   before renaming the section to the version. The Release workflow refuses a tag while
   fragments remain (`check-release-versions.py`), since the release notes come from
   `CHANGELOG.md` (ADR 0013 item 6). Entries already in `[Unreleased]` when this was
   adopted stay there.
6. **Decision rounds in their own files.** A new round of the decision log is a file of
   its own, `docs/adr/decisions/YYYY-MM-DD-<slug>.md`, with the same heading and table as
   the sections of `decision-log.md`, which keeps its earlier rounds and points to the
   directory instead of listing its files, so no pull request edits it. A new round's row
   IDs use a prefix that no earlier round uses. A citation such as "decision log N1" or
   "decision-log row KE1" names a row in either place; a test (`tests/adr_citations.rs`)
   checks that every such citation in the code and the ADRs finds one.

## Alternatives considered

- **Running macOS only on `main`.** A pull request would no longer exercise macOS at all;
  one job on the most used toolchain keeps platform breakage visible before merging.
- **Dropping `push` and relying on `pull_request`.** `main` would never be tested after a
  merge, and the macOS jobs a pull request skips would never run.
- **A changelog generated from commit messages or pull request labels.** The entries are
  written for users, not for reviewers; a fragment keeps the wording reviewed with the
  change.
- **`merge=union` in `.gitattributes`.** GitHub's server-side rebase ignores it, so it
  helps only local rebases, and a union of two `[Unreleased]` edits can land an entry
  under the wrong heading.
- **A generated index of decision rounds in `decision-log.md`.** Generated content still
  changes with every round and conflicts the same way; the directory listing is the index.

## Consequences

- Positive: a push to a pull request starts one run instead of two, with one macOS job
  instead of four; a rebase no longer conflicts in `CHANGELOG.md` or `decision-log.md`.
- Negative: a failure only on macOS with Rust 1.88, or only in the pytest plugin on macOS,
  is found after merging, in the nightly run, up to a day later. The release steps gain one
  (`changelog.py assemble`). Decision rounds are spread over two places.
- Follow-ups: the required status checks in the branch ruleset are the jobs a pull request
  runs: `ubuntu-latest, Rust 1.88`, `ubuntu-latest, Rust stable`,
  `macos-latest, Rust stable`, `pytest-retake (ubuntu-latest, Python 3.10)`,
  `pytest-retake (ubuntu-latest, Python 3.13)`, `cargo-deny`, `gitleaks`,
  `escape-hatches`, `changelog`, `markdown` and `guide`.
