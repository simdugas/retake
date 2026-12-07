# 0014. Drift detection

- Status: Accepted
- Date: 2026-12-05
- Deciders: project owner

## Context

Replay serves recorded answers forever, so a model update, a moved alias or a provider-side
change goes unnoticed until production. ADR 0010 #8 deferred drift detection: comparing a
fresh recording with the committed takes to answer "has the model's behaviour changed since
we recorded?". ADRs 0001 and 0008 also refer to a `retake diff` command that does not exist
yet.

Two facts shape the design. Models are nondeterministic: assistant text differs on almost
every run, while what an agent *does* (which tools it calls, how it stops) usually does not.
And differences cascade: a different first answer changes every later request, so exchanges
cannot always be paired one to one.

## Decision

*Not yet implemented:* any of it. Neither `retake diff` nor `retake drift` exists, so
none of the options, reports or exit codes below do either, and there is no
`schema/drift-v1.schema.json`.

### Commands

1. **`retake diff <dir-a> <dir-b>`** compares two sets of takes, test by test (pairing takes
   by test ID, and `_main.take` / `_session.take` by name). It is also useful on its own,
   e.g. to review a re-recording in a pull request. It shows normalized values only
   (ADR 0008 #19).
2. **`retake drift [--takes-dir DIR] -- <test command>`** records the test command into a
   fresh directory (as `retake record` would, with every recording rule unchanged: redaction,
   error classification, resources), then diffs it against the committed takes and reports.
   `retake check` stays static and offline (ADR 0010).

### What counts as drift

3. **Drift is structural by default.** Per test, compared after normalization (ADR 0008):
   - the sequence of tool calls: names, and arguments;
   - stop reasons;
   - the number of exchanges;
   - errors and refusals;
   - the test's outcome.

   Assistant text differences are listed but do not count as drift unless `--text` is
   given. Text similarity thresholds are not offered in this version.

4. **Test outcomes come first.** A test that passed when its take was recorded and fails in
   the drift run is reported before anything else: the user's own assertions define what
   matters. Structural differences follow, per test.

### Randomness

5. **One run by default; `--runs N` re-records N times** and reports how often each
   difference appeared (e.g. "3 of 5 runs called `refund_order` with a different amount"),
   at N times the cost.

### Output and exit codes

6. **Reports:** text by default; `--json` (with `"version": 1` and a schema,
   `schema/drift-v1.schema.json`, per ADR 0012); `--markdown` for a CI job summary or a pull
   request comment.
7. **Exit codes:** 1 on structural drift or an outcome change; `--report-only` always
   exits 0 (unless Retake itself fails).
8. **The fresh takes are kept** in a directory the user chooses (`--out DIR`; a temporary
   directory otherwise, printed in the report). A CI job can attach them or open a pull
   request that replaces the committed takes; Retake never commits or replaces committed
   takes itself.

### Cost and side effects

9. **`--max-requests N`** stops recording once N requests have been made, so a runaway agent
   cannot burn the budget; the remaining tests fail as unrecorded and the report says the
   cap was hit. It is off by default; the README recommends setting it in CI.
10. **Resources** the drift run created and did not delete are reported (ADR 0003 #9);
    `--reap` deletes them at the end of the run without a further prompt, since asking for
    it is the confirmation. Without `--reap`, they go to `_resource.take` for `retake reap`.

## Alternatives considered

- **Only `retake check --against <dir>`** (ADR 0010 #8's sketch). Keeps `check` from being
  static and offline, and still needs a separate recording step.
- **Only `retake drift`.** Loses the standalone `diff` for reviewing re-recordings.
- **Any response difference counts as drift.** Every run would drift, because text varies.
- **Text similarity thresholds.** Arbitrary numbers that need tuning; may come later.
- **Ignoring test outcomes.** Throws away the strongest signal the user already wrote.
- **Always several runs.** Multiplies cost for everyone; a dial suits teams that need it.
- **Discarding the fresh takes.** "Drift detected" would not be reviewable as a pull request.
- **No request cap.** A looping agent in a scheduled job could run up a large bill.

## Consequences

- Positive: scheduled CI can notice model behaviour changes; the report focuses on what
  agents do rather than wording; fresh takes become a reviewable pull request; `retake diff`
  exists for everyday review.
- Negative: drift runs cost real API calls and need a key in CI; structural comparison can
  miss meaningful wording changes unless `--text` is used; cascading differences make
  per-exchange pairing approximate after the first divergence.
- Follow-ups: how exchanges are paired after a divergence (e.g. align by tool-call sequence)
  is an implementation detail to document with the command; text similarity may be revisited.
  Drift detection is planned after v0.1 (ADR 0010 #8).
