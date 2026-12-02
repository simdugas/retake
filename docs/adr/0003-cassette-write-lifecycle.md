# 0003. Cassette write lifecycle

- Status: Proposed
- Date: 2026-11-30
- Deciders: project owner

## Context

Recordings must not hold whole exchanges in memory: agent requests can reach hundreds of
kilobytes per turn and streams can be long. A crash or a failing test during recording must
not destroy a good existing cassette, and must not quietly produce a bad one. Only the test
runner knows when a test ends and whether it passed; the proxy cannot see either.

## Decision

1. **Append as you go.** Each record is written to disk as soon as it is complete (after
   redaction, see ADR 0005). Exchanges are not buffered in memory.
2. **Write to `<name>.take.partial`.** When a test finishes successfully, the file is renamed
   to `<name>.take`, replacing the previous cassette. Until then the previous cassette is
   untouched, so a crash keeps the last good version.
3. **Recordings from failed tests are discarded** by default, and the previous cassette is
   kept.
   - `--keep-failed` keeps them, with `outcome: failed` in the header.
   - Replay refuses a cassette marked `outcome: failed` unless `--allow-failed` is given.
4. **Leftover `.partial` files are kept** until `retake clean` removes them, for debugging.
   `retake init` adds `*.take.partial` to `.gitignore`.
5. **The plugin tells the proxy when a test ends, and its outcome, through an HTTP control
   endpoint on the proxy** (ADR 0006). If that signal never arrives (the plugin crashed, the
   runner was killed), the `.partial` stays a `.partial`. If an exchange is still in flight
   when the in-flight timeout expires, completed exchanges are finalized and the unfinished
   one is dropped.
6. **Records are written in arrival order.** Parallel sub-agents in one test may interleave
   differently between runs.
7. **Reproducibility is semantic, not byte-for-byte.** Re-recording identical behaviour may
   produce a file with different bytes. Drift is detected with `retake check`, not
   `git diff --exit-code`.

## Alternatives considered

- **Buffer in memory and write at the end.** Simple and atomic, but memory grows with
  request size and turn count, and a crash loses everything.
- **Append directly to `<name>.take`.** A crash replaces a good cassette with half a file.
- **Keep failing recordings by default.** A misbehaving run would become the truth that
  replay serves.
- **Deterministic ordering (one temp file per conversation, concatenated at the end).**
  Gives stable bytes, but adds files and a finalize step for little gain, since `retake diff`
  ignores order.
- **Finalization without a control endpoint:**
  - *The plugin renames files itself.* Every plugin would have to repeat the proxy's naming
    rules exactly, in four languages.
  - *Read the runner's JUnit XML after the run.* Test names in JUnit differ from plugin IDs
    and vary by runner; JUnit output must be enabled.
  - *An outcome file written by the plugin.* Avoids HTTP, but is still a channel, only
    asynchronous and through a file.

## Consequences

- Positive: memory stays bounded; crashes never destroy good cassettes; bad runs are not
  silently recorded as correct; failures can still be captured on purpose.
- Negative: plugins and proxy share a small control protocol that must be versioned; byte
  diffs of re-recorded cassettes can be noisy; leftover `.partial` files build up until
  `retake clean` runs.
- Follow-ups: none for the lifecycle itself; protocol details, including late requests,
  are in ADR 0006.
