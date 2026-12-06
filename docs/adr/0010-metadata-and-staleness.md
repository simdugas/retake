# 0010. Metadata and staleness

- Status: Accepted
- Date: 2026-12-05
- Deciders: project owner

## Context

A take's header records the format version, the test ID and `recorded_at`; its footer
records how the run or test ended (`run_exit` or `outcome`) and any parts stored unscanned.
ADR 0007 #14 says a different `anthropic-version` makes a take **stale**, reported by replay
and by `retake check`, and ADR 0003 #8 pointed drift detection at `retake check`, but neither
`retake check` nor staleness was defined.

Takes are committed to repositories that may be public, so any metadata Retake adds is
published with them. The owner's guiding rule for this ADR: **record as little as
possible**, and nothing that identifies a person or a machine.

## Decision

### What a take records

1. **The header gains `retake_version`**, the version of Retake that recorded the take.
   It is known when recording starts, so it goes in the header (as `recorded_at` does).
2. **Nothing else is added.** In particular, Retake does not record:
   - the SDK identity (`user-agent`, `x-stainless-*` headers stay off the allow-list,
     ADR 0005 #2);
   - the git commit, branch or dirty state of the repository;
   - hostname, username, operating system or any other machine detail.
3. **Models are not copied into metadata.** The requested model is already in every
   request body and the serving model in every response body; tools that show models
   (`retake ls`, `retake check`) read them from the stored exchanges.

### Staleness

4. **A take is stale when:**
   - the API version header recorded with a request differs from the one the client sends
     on replay (ADR 0007 #14; known only during replay), or
   - it was recorded by an older Retake **minor** version before 1.0 (e.g. 0.3 vs 0.4), or
     an older **major** version from 1.0 on. Patch releases never make a take stale.

   Age alone never makes a take stale, and there is no `stale_after` setting.

5. **Staleness is a warning.** `--fail-on-stale` (or `RETAKE_FAIL_ON_STALE`) on `retake
   replay` and `retake check` turns it into a failure (exit 1), for teams that want it in
   CI. A secret that an older Retake failed to redact is not a staleness question: `retake
   check` re-scans every take with the current patterns (item 6).

### Commands

6. **`retake check [--takes-dir DIR]`** statically checks the committed takes, without
   running tests or calling any API. For every take it verifies that:
   - every line parses and the take has a footer (ADR 0001);
   - every blob it refers to exists and matches its hash (ADR 0009 #5);
   - the guard passes with the current `retake.toml` (ADR 0008 #16);
   - the redaction scan with the current patterns finds no secret (ADR 0005), which
     catches hand edits and patterns added after recording;

   and it reports stray `.partial` files (not scanned for secrets: they are gitignored),
   takes recorded from failing or unfinished runs (`run_exit` non-zero or null, `outcome:
   failed`), and staleness by Retake version. API-version staleness is known only during
   replay. A take replay would refuse (e.g. an unknown record type, exit 2 on replay) is an
   error finding in `check`. Errors exit 1; warnings do not, unless `--fail-on-stale`
   applies. `--json` emits the findings for scripts. It needs no API key and is fast
   enough for a pre-commit hook.

7. **`retake ls [--takes-dir DIR] [--json]`** lists every take with its test ID, its age
   (from `recorded_at`), the Retake version that recorded it, the models in its exchanges,
   its outcome or exit code, and any stale reason. An unreadable take is listed as such and
   makes `ls` exit 1, after listing everything readable.

### Drift

8. **Drift detection is a planned follow-up, not part of v0.1.** Comparing a fresh
   recording (e.g. from a scheduled CI job) with the committed takes semantically, through
   normalization, would answer "has the model's behaviour changed since we recorded?". It
   is designed in ADR 0014 (`retake diff` and `retake drift`); `retake check` stays static.
   ADR 0003 #8 is amended to point here.

## Alternatives considered

- **Recording SDK identity, git commit and model summaries.** Useful for debugging, but
  each is more published metadata; the owner chose the minimum. Models are derivable anyway.
- **Recording hostname, username or OS.** Leaks personal details into public repositories.
- **Metadata in the footer only.** The Retake version is known at the start; the header is
  where a reader looks first.
- **Age-based staleness (`stale_after`), on or off by default.** Age says nothing concrete
  about whether a take is wrong; a default would turn quiet projects' CI yellow.
- **Staleness on any version difference, or on internal normalizer/redaction version
  numbers.** The first flags every take after every patch release; the second adds metadata
  and bookkeeping, and the redaction concern is covered by re-scanning.
- **Always failing on staleness, or never allowing it to fail.** Teams differ; a flag lets
  each choose.
- **`retake check` replaying the test suite.** `retake replay` already does that; a static
  check is fast and needs no test environment.

## Consequences

- Positive: takes carry almost no metadata beyond what the exchanges already contain;
  `retake check` gives a fast, offline guard for CI and pre-commit; staleness has a precise,
  predictable meaning.
- Negative: a take does not say which SDK or code revision produced it, so debugging an old
  recording relies on the repository history; drift between model versions is not detected
  until the follow-up lands.
- Follow-ups: drift detection (item 8), to be designed soon after v0.1 work; the format
  versioning policy (which also decides how `retake_version` and the format version relate).
