# 0007. Identity and replay matching

- Status: Accepted
- Date: 2026-12-03
- Deciders: project owner

## Context

On replay, Retake receives a request and must decide which recorded exchange answers it.
Several earlier decisions constrain this:

- Take files store raw, full requests; structure is derived at replay time (ADR 0001).
- Records are written in arrival order, so parallel sub-agents interleave differently
  between recordings (ADR 0003).
- Stateless APIs (Anthropic Messages, OpenAI Chat Completions) send the whole history every
  turn. Stateful APIs (e.g. OpenAI Responses with `previous_response_id`) send only new
  input plus a reference to state kept by the provider.
- Responses contain IDs issued by the provider (`msg_…`, `toolu_…`, `resp_…`, `file_…`)
  that later requests refer to.
- SDK upgrades change headers such as `anthropic-version` regularly.

## Decision

### Conversations

1. **Conversations are derived at replay time, never stored.** A request continues a
   conversation when:
   - (stateless APIs) its messages begin with an earlier request's messages followed by that
     request's response, or
   - (stateful APIs) it references an earlier response's ID (e.g. `previous_response_id`).
2. **A request that rewrites history** (compaction, context editing, truncation) does not
   continue any conversation, so it **starts a new one**.
3. **Derived conversations are used only for display and tooling**: `retake diff`, error
   messages, and re-recording from a given turn. They are **not** used to choose which
   exchange to serve, so a wrong derivation can mislead a diff but never serve a wrong
   response.
   *Not yet implemented:* conversation derivation and what uses it (`retake diff`,
   re-recording from a given turn). Mismatch errors name the closest candidate by
   message prefix (item 8) without it.

### Choosing an exchange

4. **A request matches a recorded exchange** when method, path and query string are equal,
   the canonical JSON bodies are equal (ADR 0001), after normalization rules (ADR 0008), and
   the headers that count for matching agree (items 13–16).
5. **Candidates are all unused exchanges in the take, in any order.** Ordering is not
   required, so parallel sub-agents replay correctly.
6. **Identical candidates are served in recorded order.** When several unused exchanges
   match the same request, the earliest recorded is served first.
7. **More calls than recorded fail.** When every matching exchange has been used, the
   request fails with an "exhausted" error stating how many were recorded. Replay never
   serves an exchange twice.
8. **No match fails, with a diff against the closest candidate**: the unused exchange whose
   request shares the longest common message prefix with the incoming request, ties going
   to the earliest recorded. The diff therefore starts where the conversations diverge.
9. **Unused exchanges at the end of a test:**
   - In a per-test take, the test **fails**: the agent made fewer calls than recorded.
   - In shared takes (`_main.take`, `_session.take`), a **warning** is reported, since
     subset runs and unused fixtures leave exchanges unused legitimately.
     `--fail-on-unused-shared` makes it a failure for full-suite runs.
     *Not yet implemented:* `--fail-on-unused-shared`.
   - Whether a take is shared comes from how the run opened it (`_main.take` without a
     plugin, `_session.take`, or the take of the test `test/begin` named), not from the
     take's header. Replay refuses a take whose header says it was recorded as another kind
     (a test's take claiming `_session`, a shared take claiming a test), and `retake check`
     reports `_main.take` and `_session.take` that do; a test's take recorded under
     another test ID is replayed as the test that opened it, with a warning.

### IDs issued by the provider

10. **Provider-issued IDs are returned verbatim** on replay. Later requests refer to them
    (e.g. a `tool_result` naming a `toolu_…` ID), so fresh IDs would break matching.
11. **IDs are never used to match across take files.** Separately recorded takes can share
    an ID by coincidence, and IDs only mean something within the recording that produced them.
12. **IDs from `_session.take` referenced by test takes are a re-record constraint.** Session
    fixtures run again on every recording run and receive new IDs, so a test take that
    references an old session ID breaks unless it is re-recorded in the same run.
    - Retake finds dependents by searching test takes' requests for IDs that appear in
      `_session.take` responses or `resource` records.
    - At the start of a recording run where `_session.take` has dependents, Retake warns and
      asks for confirmation; headless runs need `--yes` (as in ADR 0002).
    - In such a run, **takes are finalized at the end of the run, not per test**
      (overriding ADR 0003 decision 2). If every dependent take was re-recorded, all
      `.partial` files are renamed. Otherwise none are; the run fails and lists the tests
      that must be included.
    - After a crash, `retake finalize` performs the end-of-run step on the `.partial` files,
      also for runs whose `_session.take` had no dependents.
    - An **ID** is a whole JSON string value in a `_session.take` response (bodies and stream
      event data) that is a prefixed provider ID (2–20 lowercase letters, `_` or `-`, then
      16 or more ASCII letters and digits with at least one of each) or a canonical UUID.
      Model names, stop reasons and event types never match. IDs from `resource` records
      count whatever their shape, but only from 8 characters long: a shorter one (an empty
      ID above all) would be found in almost every request. A test take is a dependent
      when a request contains such an ID in its path, query or body.
    - A dependent is **re-recorded** when it ran in this run and left a new `.partial`,
      including one kept with `--keep-failed`.
    - A run that makes **no requests outside tests keeps `_session.take`** (ADR 0006
      item 15), so its dependents' IDs stay valid: the run is finalized without them.
      `retake finalize` does the same when the crashed run's `_session.take.partial`
      has no exchanges.
    - Known limit: a take removal pending at the end of a deferred run (ADR 0003 #3, a
      passing test that made no requests) is lost if the run crashes; the old take then
      fails replay as unused, so it does not go unnoticed.

### Headers

13. **Transport headers** (`accept`, `content-type`) **do not count** for matching. The body
    already says whether a response is streamed.
14. **API version headers** (e.g. `anthropic-version`) **do not fail** matching. A different
    value is reported as a warning and the take is reported as **stale** by replay (only
    replay knows the version the client sends now; `retake check` reports staleness by
    Retake version, ADR 0010). Breaking request changes from a new version show up in the
    body. OpenAI has no such header, so its exchanges are never stale by version
    (decision log row OA10).
15. **Beta flag headers** (`anthropic-beta`, `openai-beta`) **must match**, compared as
    unordered sets of comma-separated, trimmed values.
16. **User-added headers** (ADR 0005) must declare whether they count for matching when they
    are added, e.g. `request = [{ name = "x-tenant", match = true }]` under `[headers]`
    in `retake.toml`. Their values are scanned by the redaction patterns like any other
    value, but not redacted unconditionally.

### Redacted values

16a. **Recorded placeholders match the real secret.** On replay the incoming request is
    first put in stored form by the same redaction and withholding policy, then both sides
    are renumbered per request in canonical order (ADR 0008 numbering, with redaction as a
    built-in rule), so the recording's per-take placeholder numbers never need to line up.
    The equality pattern still counts: two different keys never match one.

### Resources

17. **`resource` records are informational during replay.** Nothing is created on the
    provider; replay serves the recorded responses with their recorded IDs, and
    `retake reap` ignores replay runs.

## Alternatives considered

- **Store `conv` and `turn` on each request.** Readable without derivation, but a mistake
  made while recording would be on disk permanently, and better derivation could not fix
  old takes.
- **Strict order (Nth request gets Nth exchange).** Simple and rig-cassette's default, but
  breaks with parallel sub-agents, whose order varies between runs.
- **Order within a conversation, free across conversations.** Most faithful, but makes
  matching depend on conversation derivation, which fails on rewrites.
- **Treat identical requests with different responses as ambiguous.** Would make tests of
  non-deterministic calls (e.g. a classifier at temperature > 0) unrecordable.
- **Serve the last exchange again when exhausted.** Hides agents stuck in loops.
- **Warn instead of failing on unused exchanges in per-test takes.** An agent that stopped
  calling a safety-check tool would pass a test that only checks the final answer.
- **Linking rewritten history by weaker signals** (same system prompt and tools). Friendlier
  diffs, but only display is affected, so the simpler rule wins.
- **Rewrite provider IDs to stable placeholders across takes.** Solves cross-take references
  fully, but needs placeholder translation in both directions for every ID-bearing field;
  kept as a possible future design.
- **Replay `_session.take` during partial re-records to keep IDs stable.** Breaks when a
  re-recorded test needs the resource to really exist on the provider.
- **Fail at end of run but keep per-test renames.** Leaves the repository inconsistent until
  the dependents are re-recorded.
- **Match all allow-listed headers exactly** (rig-cassette). Every SDK upgrade would
  invalidate every take, pushing teams to disable Retake or pay to re-record everything.
- **Match no headers.** Responses recorded with different beta features would be served.
- **Fail on API version changes.** Same cost as matching all headers, for a signal that is
  usually about staleness rather than correctness.
- **User-added headers count (or not) by default.** Retake cannot know what a custom header
  means; the user can.

## Consequences

- Positive: parallel sub-agents replay correctly; loops, skipped calls and changed behaviour
  fail visibly; mismatch errors point at the divergence; SDK upgrades do not invalidate
  every take; cross-take ID breakage is caught before it reaches the repository.
- Negative: content matching is stricter than order matching for intentionally varied
  requests not covered by normalization rules (ADR 0008); runs with
  session dependents finalize late, so a crash needs `retake finalize`; partial re-records
  are refused when they would break dependents.
- Follow-ups: query-string
  comparison rules (parameter order); how `retake diff` presents derived conversations;
  ID-placeholder rewriting as a later option.
