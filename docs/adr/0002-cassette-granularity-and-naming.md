# 0002. Cassette granularity and naming

- Status: Accepted
- Date: 2026-11-30
- Deciders: project owner

## Context

A test suite contains many tests, often parametrized, often run in parallel (e.g.
`pytest-xdist`). Retake must decide which recordings go in which file, how files are
named, and what happens when no test-runner plugin is installed and Retake has no idea
which test sent a request.

## Decision

1. **One cassette per test case.** Each parametrized case is its own file, inside a
   directory named after the test function:

   ```text
   tests/takes/test_refund.py/test_partial/
     case-full.take
     case-half.take
     case-0b1d9f.take
   ```

2. **Names are derived from the test ID by default.** The case ID is sanitized into a slug.
   If the ID contains unsafe characters or is too long (Windows path limits), the name
   becomes the slug plus a short hash of the full ID. A name is a pure function of the
   test ID, so a subset run names files as a full run does. Two IDs that differ only in
   letter case would share a file on case-insensitive file systems: the proxy refuses the
   second test to begin in the run (`409`, `retake_name_collision`) instead of hashing its
   name, which would make names depend on which tests ran.

3. **The full original test ID is stored in the header record.** Tooling relies on that ID,
   never on the file name.

4. **Tests may set an explicit cassette name**, which overrides the derived name.

5. **`retake prune`** removes cassettes whose tests no longer exist. **`retake mv`** moves
   or renames cassettes when tests are moved or renamed.

   *Not yet implemented.*

6. **Without a plugin, recordings go to `_main.take`:**
   - It is scoped to a single `retake` invocation.
   - A recording run **replaces** it; it is never appended to. Recording a subset of tests
     (e.g. `pytest -k refund`) therefore deletes the other tests' recordings. This is
     documented.
   - In interactive runs, Retake warns and asks for confirmation at the start of a run that
     would replace an existing `_main.take`.
   - In headless runs (no TTY), Retake **refuses** to replace it unless `--yes` or
     `RETAKE_ASSUME_YES=1` is given.
   - It is always kept, even when the wrapped command fails. The wrapped command's exit
     code is recorded in the take's `footer` record (`run_exit`, ADR 0001), and replay
     **warns** (does not fail) when replaying a cassette recorded from a failing run. A
     shared take completed by `retake finalize` after a crash has `"run_exit": null` (the
     run never exited), and replay warns about it the same way.

7. **With a plugin active, requests that carry no test ID go to `_session.take`.** These come
   from session-scoped fixtures and module-level clients. The file is replaced by every
   recording run that makes such requests, **without** a confirmation prompt or a
   headless refusal, since it only holds session-scoped calls; a run that makes none
   keeps it (see ADR 0006 item 15).

8. **`_resource.take` collects `resource` records from recordings whose take will not
   keep them**: discarded or refused recordings, takes replaced or removed by a new
   recording, and `.partial` files `retake clean` deletes (ADR 0003). It is a normal take
   file containing only a header and `resource` records. It **accumulates across runs** as
   a reap worklist. `retake reap` records what it reaped only here (committed takes are
   never modified), including reaped resources that came from committed takes.
   `retake init` adds it to `.gitignore`, since it describes the recording account's
   state, not test behaviour.

## Alternatives considered

- **One file per test function, with a section per case.** Parallel workers would write to
  the same file at once, bringing back locking and merge problems. Re-recording one case
  would touch a file shared with others.
- **Slug plus hash for a name that collides case-insensitively** (the first version of
  item 2). Which test got the hash would depend on which tests ran, so a subset run could
  name a take differently from a full run.
- **One file per run.** Huge files, every re-record touches everything, and no link between
  tests and their recordings.
- **Appending to `_main.take` across runs.** Stale exchanges pile up, and content-based
  matching becomes more ambiguous with every re-record.
- **Merging re-recorded conversations into `_main.take`.** Avoids losing data on subset
  runs, but brings back the complexity that replacing avoids.
- **Discarding `_main.take` when the wrapped command fails.** One failing test would throw
  away every other test's good recordings.
- **Silently replacing in headless mode.** The scheduled re-record job in CI is exactly
  where an unnoticed wipe hurts most.
- **Sending session-scoped calls to `_main.take` when a plugin is active.** Any project with
  an LLM call in a session fixture would get a confirmation prompt on every recording run.

## Consequences

- Positive: one test case maps to one file, so re-recording affects only that file; works
  with parallel runners; the stored ID keeps `prune` and `mv` correct even with hashed names.
- Negative: many small files for heavily parametrized tests; renaming a test without
  `retake mv` orphans its cassette until `retake prune` runs; `_main.take` subset runs lose
  data by design.
- Follow-ups: exact slug and hash algorithm, length limits, and the cassette root directory
  layout; how explicit names are declared in each plugin.
