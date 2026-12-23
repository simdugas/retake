# 0008. Matcher normalization rules

- Status: Accepted
- Date: 2026-12-04
- Deciders: project owner

## Context

ADR 0007 matches a request to a recorded exchange when their canonical JSON bodies are
equal. Real agents put content in requests that legitimately differs between runs: dates
in system prompts that time freezing cannot reach (ADR 0006), UUIDs and nonces the agent
generates, temporary paths, tool lists built from unordered sets, JSON serialized into
strings by different libraries, and Windows line endings. Without normalization these are
mismatches. With normalization that is too loose, Retake serves the wrong response
silently. These rules must balance both risks.

Take files are raw (ADR 0001), so normalization happens at replay time and changing a rule
affects every existing take immediately.

## Decision

### Mechanism

1. **Rules normalize values; they do not remove fields.** A rule is a regex replacement
   applied to string values before comparison. Ignoring a field entirely is a rule that
   replaces the whole value with a constant.
2. **Rules are applied to both sides alike**: the recorded request and the incoming request
   are normalized the same way, then compared.
3. **Placeholders are numbered by first appearance, counted per request.** The first
   distinct value a rule replaces becomes `<UUID_1>`, the next distinct value `<UUID_2>`,
   and repeats of the same value reuse the same number. This keeps *which values are equal*
   while ignoring *what they are*, so an agent that wrongly generates a new ID where it
   should reuse one still mismatches. Numbering is computed separately on each side.
4. **Regex syntax is that of the Rust `regex` crate**: matching is guaranteed linear-time,
   and look-around and backreferences are not supported. This is documented.

### Where rules point

5. **Rules select locations in Retake's normalized model**, which is provider-neutral:
   `system`, `user_messages`, `assistant_messages`, `tool_results`, `tool_call_args`,
   `tool_definitions` (the initial set). Each provider maps its request body onto them;
   OpenAI's mapping is decision log row OA5.
6. **Raw-body paths are an escape hatch** for fields the normalized model does not
   represent. Raw paths are provider-specific.

### Where rules live

7. **Rules live only in `retake.toml`.** There are no per-test or per-take rules.
8. **Each rule may limit itself to tests** with an optional `tests` list of globs on test
   IDs; without it, a rule applies to all tests.

```toml
[[match.rules]]
name    = "prompt-date"
select  = "system"
pattern = '\d{4}-\d{2}-\d{2}'
replace = "DATE"                                  # becomes <DATE_1>, <DATE_2>, ...
tests   = ["tests/agent/test_booking.py::*"]      # optional

[[match.rules]]
name      = "price-noise"
select    = "tool_results"
tolerance = 1e-9                                  # numeric tolerance, see item 13
```

### Built-in normalizers

9. **Built-ins ship on by default and can be turned off or re-scoped in `retake.toml`:**

   | Built-in | Default |
   |---|---|
   | `uuid` | On, everywhere |
   | `iso-timestamp` | On, except in `user_messages` |
   | `temp-path` (`/tmp/…`, `/var/folders/…`, Windows temp) | On, everywhere |
   | `iso-date` | Off |
   | `unix-timestamp` | Off (any 10-digit number would match) |

### Structural normalization

10. **Line endings: CRLF is normalized to LF in every string, on by default.** Other
    whitespace is compared exactly.
11. **Embedded JSON in tool results is canonicalized, on by default.** A string in
    `tool_results` that parses as a JSON object or array is parsed into the request tree
    and compared in canonical form, so rules and numeric tolerance (item 13) see its
    individual strings and numbers rather than one serialized string. So is a string in
    OpenAI's `tool_call_args`, where `function.arguments` holds JSON (decision log
    row OA5). Other strings are not parsed. JSON is parsed inside at most **4 strings
    deep** (a string in embedded JSON in embedded JSON, and so on), and only while the
    whole body stays within **128 nested
    arrays and objects**, the limit `serde_json` sets for a body itself; a string past
    either limit is compared as text. Without them a take could nest JSON in strings until
    normalizing it overflows the stack and aborts replay or `retake check`.
12. **`tool_definitions` is compared as an unordered collection, on by default.** Users can
    declare other arrays unordered (`unordered = ["…"]`).
13. **Numeric tolerance is opt-in per rule** (`tolerance = …`), applies to JSON numbers
    only, and is never on by default.

### Pipeline

14. **Overlapping rules are resolved in a single pass, longest match wins.** Each string is
    scanned once. At each position, the match that starts earliest is used; among matches
    starting at the same position, the longest wins; equal lengths go to user rules over
    built-ins, then to the rule earlier in `retake.toml`. Rules never see each other's
    output, so a placeholder is never re-matched and the result does not depend on rule
    order except to break exact ties.

15. **Every request is normalized by the same five steps**, on both sides:

    ```text
    1. Structural  CRLF → LF; canonicalize JSON inside tool results
    2. Replace     single pass (item 14); matches become unnumbered tokens (⟨UUID:…⟩)
    3. Sort        unordered arrays, comparing tokens by kind only, never by value
    4. Number      walk the document in canonical JSON order (keys sorted, arrays in
                   their post-sort order); first distinct value of each kind → _1, next → _2
    5. Compare     canonical equality, plus numeric tolerance where configured
    ```

    Numbering only has to be identical on both sides; canonical order achieves that
    independently of serializer key order and provider.

    Text in a request never stands for a token, marker or placeholder: step 2 escapes the
    private-use characters the pipeline uses to delimit tokens and tolerance markers where
    the request itself holds them, and step 4 marks every placeholder it writes, so a
    literal `<UUID_1>` in one request does not equal a UUID replaced in another. Diffs and
    `--verbose` output show placeholders and escaped characters plainly.

### Guards and visibility

16. **A rule that makes different recordings indistinguishable is an error.** When a take
    is loaded, Retake normalizes every recorded request. If two requests with different
    raw bodies and different responses normalize to the same value, replay refuses and
    names the rule(s) and the two exchanges. The fix is to narrow the rule (e.g. with
    `tests`). Redaction is exempt: it cannot be narrowed without weakening ADR 0005, so
    requests that differ only in which secret they carry are treated as identical requests
    and served in recorded order (ADR 0007).
17. **Rule-dependent matches are reported.** The run summary counts exact matches and
    matches that needed rules, per rule. `--verbose` shows each raw difference a rule hid.
    A rule counts for a match when the match would fail without it. Redaction is not
    counted: its placeholders differ from the incoming secrets on every replay, so counting
    it would say nothing about the request.
18. **Rules that never fire are not reported.**
19. **`retake diff` shows normalized values only.** Differences hidden by rules do not
    appear in diffs; `--verbose` replay output is where they can be inspected.
    *Not yet implemented:* `retake diff` (ADR 0014).

## Alternatives considered

- **Separate "drop field" rules.** Two mechanisms where one suffices.
- **Raw-body paths as the main form.** Precise but provider-specific: a team using two
  providers writes every rule twice.
- **Rules that apply to every string with no location.** Easiest to write and easiest to
  make too broad.
- **Per-test rules (plugin decorators) or per-take rules (take header).** More local, but
  scatters matching behaviour across code and files; the `tests` filter gives locality
  inside one file.
- **Built-ins off by default.** Safest, but every new user hits mismatch errors before
  configuring anything. Risky built-ins (`iso-date`, `unix-timestamp`) are off instead.
- **Plain placeholders (`<UUID>`).** Would hide bugs where an agent should reuse an ID but
  generates a new one.
- **A regex dialect with look-around and backreferences.** More expressive, but without a
  linear-time guarantee a pathological pattern can hang a test run.
- **Applying rules sequentially** (built-ins first, or user rules first, in file order).
  Adding or reordering a rule could silently change what other rules do; e.g. a date rule
  run before `iso-timestamp` would leave the time part of a timestamp un-normalized.
- **Numbering in document order as received.** Serializers that order keys differently
  would number the same values differently on each side.
- **Numbering in normalized-model order** (system, messages, tools, then other fields).
  Easier to read in `--verbose` output, but depends on the model for every provider;
  `--verbose` shows raw values anyway.
- **Warning about rules that never fire.** Considered for catching typos in selectors and
  patterns; rejected as noise.
- **Warning only when rules collapse different recordings.** Would still serve the wrong
  response in exactly the case the check detects.
- **`retake diff` showing raw values with rule-hidden differences dimmed and labelled**, or
  normalized values with `--show-hidden`. Considered; normalized-only diffs were chosen.
- **Canonicalizing embedded JSON everywhere.** Would also erase formatting differences in
  user and system text, where they may matter.
- **Trimming trailing whitespace by default.** Occasionally meaningful in exact-format
  prompts.
- **A default numeric tolerance.** Would hide real changes to amounts and quantities.

## Consequences

- Positive: common sources of flaky replays (dates, UUIDs, temp paths, set ordering,
  serializer differences, CRLF) work without configuration; the provably dangerous case
  (rules collapsing distinct recordings) is an error; one file holds all matching behaviour.
- Negative: built-ins on by default can hide a meaningful change that happens to look like
  a UUID, timestamp or temp path; reviewers cannot see rule-hidden differences in
  `retake diff`, only in `--verbose` replay output; a typo in a rule fails silently (no
  unused-rule warning); numeric tolerance cannot be applied by normalizing to a single
  value, so candidate lookup must compare pairwise when tolerance rules are active.
- Settled during implementation (decision log N1):
  - Raw-body paths are JSON Pointers with `*` wildcards; `unordered = [...]` takes raw paths.
  - Built-ins are turned off or re-scoped in `[match.builtins]`, each either a bool or
    `{enabled, select, except, tests}`; `crlf`, `embedded-json` and
    `unordered-tool-definitions` can be switched off there. Rules may also take `except`.
  - Numeric tolerance is absolute.
  - Rules apply to body values only; keys, path, query and headers get redaction only.
  - Rules limited by `tests` never apply to `_main.take` or `_session.take`. Which take is
    which, and the test ID the globs see, come from how the run opened the take (ADR 0007
    item 9), never from the take's header.
  - The guard (item 16) compares responses by status and body (`request-id` always differs).
- Follow-ups: selector mappings for providers other than Anthropic.
