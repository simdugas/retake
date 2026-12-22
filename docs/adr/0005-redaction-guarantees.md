# 0005. Redaction guarantees

- Status: Accepted
- Date: 2026-11-30
- Deciders: project owner

## Context

Cassettes are committed to git. They pass through API keys, auth headers and whatever
personal data the prompts contain. Records are appended as they arrive (ADR 0003), so
redaction cannot wait for a complete file. In streams, a secret can be split across two
events, and inside tool-call deltas it appears as fragments of escaped JSON.

## Decision

1. **The guarantee, as stated in the README:**
   > "Secrets matching a configured pattern are redacted before any byte is written to disk.
   > Content Retake cannot scan is never written unless you opt in with `--allow-unscanned`."
2. **Headers are recorded from an allow-list, in both directions.** Only headers named in
   advance are recorded; every other header is dropped. The list is curated per provider
   (e.g. requests: `accept`, `content-type`, `anthropic-version`, `anthropic-beta`;
   responses: `content-type`, `request-id`, `retry-after`, `location`; OpenAI's are in
   decision log row OA9) and can be extended
   in `retake.toml`; user-added headers declare whether they count for matching
   (ADR 0007). Auth headers and cookies are never on the list.
3. **Every record is redacted before it is appended.** Known key formats and user patterns
   are redacted in bodies and in the values of allow-listed headers. Matches that overlap
   (a user pattern running into a built-in key, or two built-ins) are redacted as one
   span covering their union, named after the first match (earliest start, then longest,
   then user patterns first), so no tail of a longer secret is left in clear.
   JSON numbers are scanned as their exact text (precision is kept, decision log F1); a
   number that contains a match is stored as a string with the match replaced by its
   placeholder (`123456789012` becomes `"<redacted:acct:1>"`), and matching treats an
   incoming number that contains a match the same way, so replay still matches. A
   redacted number in a response is replayed as a string; this is accepted because its
   value is already a placeholder.
4. **Split secrets in streams are caught with a sliding window per content block.** Retake
   holds back a content block's events until the text after the oldest held event covers
   the window (item 6), or the block ends, so a secret spanning two or more events (models
   often stream one token per event) can be redacted before any of them is written. Only
   writes to the take wait; the client receives every event as it arrives. The whole
   placeholder is written in the earlier event, and the rest of the secret is trimmed from
   the later one (ADR 0004).
5. **The window scans both decoded text and raw JSON fragments** (e.g. `input_json_delta`).
   Every scan (the window, each record, the final scan, matching, `retake check`) also
   reads through JSON escapes, in stream fragments, NDJSON or other non-JSON text bodies,
   and JSON text inside a string. In raw JSON fragments a match is widened to whole escape
   sequences, and an escape sequence split between two deltas is written whole in the
   later one, so the reassembled JSON stays valid. Other encodings (percent-encoding,
   HTML entities, `\x67`) are not decoded. A text that holds a backslash is scanned as it
   is and in the ways below, and the matches of all are redacted, merged as in item 3:
   - with each escape sequence (`\n`, `\t`, `\"`, `\uXXXX`, ...) replaced by spaces of the
     same length, so an escape letter such as the `n` of `\n` cannot hide the start of a
     key (built-ins begin with `\b`);
   - with each escape sequence decoded, so escapes that spell out the secret itself
     (`\u0067hp_…`, `\/`) cannot hide it. A match there is redacted as the whole escape
     sequences that spell it. Malformed sequences are left as they are, and a lone
     surrogate reads as U+FFFD;
   - with the result decoded again, and once more. JSON inside a JSON string is escaped
     twice, so three times covers JSON text two strings deep in raw JSON, or three deep
     in a body Retake parses. **A secret escaped more than three times is not found.**
6. **The window size is the longest possible match across all active patterns.**
   - Built-in patterns have known maximum lengths.
   - For user regexes, Retake computes the maximum match length. A regex without an upper
     bound (`.*`, `\w+`) is **rejected when the config loads**, unless it declares
     `max_len`.
   - The window is measured in the text with its escapes decoded (item 5), since each
     byte of a match may take six to write (`\u0067`), and six times that per string it
     is nested in. A text without escapes is held back only for the longest match, and
     one made of nothing but escapes at most 216 times that (1.4 MB with the built-ins),
     so memory stays bounded. A context or tail kept for a later scan is measured the
     same way.
   - A regex that can match an empty string anywhere in a text (`x*`, `\b`, `^`) is
     rejected when the config loads too: an empty match redacts nothing, and the scan
     would find it again at the same place.
7. **Placeholders are consistent and JSON-safe.** The same value always gets the same
   placeholder within a cassette, so matching still works on replay. A value found through
   JSON escapes (item 5) is compared decoded, so it gets the placeholder of the same value
   written plainly. Placeholders contain no quotes or backslashes.
8. **A final scan runs before a cassette is finalized.** If it finds a secret, the recording
   fails. It is a backstop, not the primary mechanism.
9. **Content Retake cannot scan is withheld, not written.** This covers compressed bodies
   that arrive despite `accept-encoding: identity` in an encoding Retake cannot decode
   (gzip, br, and zstd are decoded, ADR 0009 #10), binary bodies, the file parts of
   multipart uploads (which are parsed, their text fields scanned and redacted, ADR 0009
   #11), base64 payloads whose decoded content cannot be scanned, and invalid UTF-8.
   - *Requests:* unscannable parts are replaced by a content hash, e.g.
     `{"withheld": "sha256:…", "bytes": 48213, "media_type": "image/png"}`. Matching
     compares hashes, so replay still works.
   - *Responses:* the body is withheld. Replaying that exchange returns an explicit error
     (`502`, type `retake_withheld`), and the run fails (exit 1), as for an unmatched
     request.
   - *Opt-in:* `--allow-unscanned <media types>` (e.g. `image/*`) stores matching content
     as-is. The take header lists the allowed media types and the footer lists every part
     stored unscanned, so reviewers can see it (the header is written before any part is
     known, ADR 0003).
   - Which base64 media types can be decoded and scanned (e.g. `text/plain` documents) is
     left to the binary-content ADR.
10. **What Retake prints is redacted too.** The run's patterns are applied to what it
    prints on stderr (the recording destination at the start and in the summary, the
    lines reporting a failed upstream request) and to the message of the `502` error it
    returns when the provider cannot be reached. The userinfo of a URL
    (`user:password@`) is never printed: everything from the scheme's `//` to the last `@`
    before the next whitespace is dropped, so a password holding `/`, `?` or `#` is
    dropped too. A path or query holding an `@` is then dropped up to it as well
    (`http://h/a@b` prints as `http://b`); printing less is the safe side.

## Alternatives considered

- **Deny-list for headers (record everything except known secrets).** Every new
  secret-carrying header (gateway tokens, corporate proxy cookies) leaks until someone adds
  it to the list, and SDK telemetry headers add noise. A header wrongly left off the
  allow-list fails loudly on replay; a header wrongly left off a deny-list leaks silently.
- **Allow-list for requests only.** Keeps more response fidelity, but response headers can
  carry secrets too (e.g. `set-cookie`).
- **Allow-list plus forced redaction of user-added headers.** Considered as an extra
  safeguard; not adopted for now.
- **Write unscannable content with a warning.** Fidelity first, but the security promise
  would need an exception nobody reads.
- **Refuse any recording containing unscannable content.** Every vision or audio agent
  would become unrecordable.
- **Withhold without an opt-in.** Keeps the promise absolute, but agents whose model
  returns images or audio could never be replayed.
- **Fixed window size (e.g. 512 bytes).** Simple, but a longer user pattern can slip through
  a split with no warning, so the guarantee would be false.
- **Allow unbounded user patterns with a warning, and apply them only outside stream
  boundaries.** Less friction for users, but forces the weaker promise "redacted before the
  cassette is finalized".
- **Window sized for the longest escaped match** (six times the longest match, per level
  of nesting). Simpler than measuring decoded text, but every stream, with escapes or
  not, would be held back six times as long or more: with the PEM pattern, up to the
  block's end nearly always.
- **Redact only at finalization.** Secrets would sit on disk, in the working directory, for
  the duration of the run.

## Consequences

- Positive: a strong, testable security promise; consistent placeholders keep replay
  matching working.
- Negative: the header allow-list must be curated per provider and kept current, and a
  user extension can reintroduce a secret header; users must write bounded patterns or
  declare `max_len`; holding back one event per content block delays writes slightly;
  split points change where a secret spans events.
- Follow-ups: list of built-in patterns; placeholder syntax; encodings the window does not
  cover (e.g. secrets inside base64 content); test suite of split-secret cases. Settled
  since: `\u` escapes that spell out a secret are decoded (item 5).
