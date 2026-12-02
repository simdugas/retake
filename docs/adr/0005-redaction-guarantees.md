# 0005. Redaction guarantees

- Status: Proposed
- Date: 2026-11-30
- Deciders: project owner

## Context

Cassettes are committed to git. They pass through API keys, auth headers and whatever
personal data the prompts contain. Records are appended as they arrive (ADR 0003), so
redaction cannot wait for a complete file. In streams, a secret can be split across two
events, and inside tool-call deltas it appears as fragments of escaped JSON.

## Decision

1. **The guarantee, as stated in the README:**
   > "Secrets matching a configured pattern are redacted before any byte is written to disk."
2. **Every record is redacted before it is appended.** Auth headers, cookies and known key
   formats are always removed. User patterns are configurable.
3. **Split secrets in streams are caught with a sliding window per content block.** Retake
   holds back one event per content block until the next one arrives, so a secret spanning
   two events can be redacted before either is written. The whole placeholder is written in
   the earlier event, and the rest of the secret is trimmed from the later one (ADR 0004).
4. **The window scans both decoded text and raw JSON fragments** (e.g. `input_json_delta`).
5. **The window size is the longest possible match across all active patterns.**
   - Built-in patterns have known maximum lengths.
   - For user regexes, Retake computes the maximum match length. A regex without an upper
     bound (`.*`, `\w+`) is **rejected when the config loads**, unless it declares
     `max_len`.
6. **Placeholders are consistent and JSON-safe.** The same value always gets the same
   placeholder within a cassette, so matching still works on replay. Placeholders contain
   no quotes or backslashes.
7. **A final scan runs before a cassette is finalized.** If it finds a secret, the recording
   fails. It is a backstop, not the primary mechanism.

## Alternatives considered

- **Fixed window size (e.g. 512 bytes).** Simple, but a longer user pattern can slip through
  a split with no warning, so the guarantee would be false.
- **Allow unbounded user patterns with a warning, and apply them only outside stream
  boundaries.** Less friction for users, but forces the weaker promise "redacted before the
  cassette is finalized".
- **Redact only at finalization.** Secrets would sit on disk, in the working directory, for
  the duration of the run.

## Consequences

- Positive: a strong, testable security promise; consistent placeholders keep replay
  matching working.
- Negative: users must write bounded patterns or declare `max_len`; holding back one event
  per content block delays writes slightly; split points change where a secret spans events.
- Follow-ups: list of built-in patterns; placeholder syntax; encodings the window does not
  cover (e.g. secrets inside base64 content, unusual JSON escapes); test suite of split-secret
  cases.
