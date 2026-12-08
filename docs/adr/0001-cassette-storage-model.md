# 0001. Cassette storage model

- Status: Accepted
- Date: 2026-11-30
- Deciders: project owner

## Context

A cassette stores recorded LLM API exchanges so tests can replay them deterministically.
Several forces pull against each other:

- **Readability for humans.** People must be able to see what changed between recordings.
- **Fidelity for replay.** What the SDK receives during replay must be what the provider sent.
- **Normalizer evolution.** Retake's normalized conversation model, matching rules and diffs
  will improve over time. Recordings are expensive to redo, since they cost real API money
  and need live credentials.
- **Memory limits.** Recording must not buffer whole exchanges in memory (see ADR 0003).
- **Size.** Agent conversations re-send their full history every turn, so requests grow with
  each turn.

## Decision

1. **Store raw exchanges, not Retake's normalized model.** The cassette is the source of
   truth for what crossed the wire. The normalized model, the matching and the diffs are
   **derived at replay time**. Improvements to the normalizer therefore apply to existing
   cassettes without re-recording.

2. **"Raw" means semantically exact, not byte-exact.** JSON bodies are stored as parsed JSON
   values: values are preserved, key order and whitespace are not. This applies equally to
   requests and responses. Numbers must keep their original precision (no float
   re-formatting, no loss on large integers).

3. **Requests are stored in full on every turn.** Each record stands alone, with no deltas
   against earlier turns. A corrupt or edited line affects only its own exchange.

4. **Serialization is JSONL with fine-grained records**, one record per line, not one line
   per exchange. Record types (the full schema is defined separately):
   - `header`: format version and cassette metadata (one per file, first line), including
     `recorded_at`, the wall-clock time the recording started (used to freeze time on
     replay, ADR 0006). The `.partial` a refused recording leaves for debugging also has
     an optional `refused` field, the redacted reason, so that it is never finalized
     (ADR 0003 #4); a take never has it
   - `request`: method, path, allow-listed headers (ADR 0005), body
   - `response`: status, allow-listed headers (ADR 0005), and body for non-streamed responses
   - `event`: one stream event (see ADR 0004)
   - `stream_end`: the end of a streamed response and how it ended (see ADR 0004)
   - `dropped`: marks an earlier exchange as not to be replayed, e.g. a transient error
     superseded by a successful retry (`{"type":"dropped","exchange":N,"retried_by":M}`,
     ADR 0003)
   - `footer`: the last line of a finished take, holding facts only known at the end, such
     as `run_exit` (ADR 0002) or, in a per-test take, the test's `outcome` (ADR 0003),
     and the exchanges whose errors the recording kept on purpose (`kept_errors`, ADR
     0003). A
     take without a footer is incomplete, and replay refuses it: since takes are only
     renamed from `.partial` after the footer is written (ADR 0003), a missing footer
     means damage, a hand edit, a bad merge or another writer.
   - `resource`: a server-side resource the recording created (file, stored response,
     session, batch, ...), with its provider, kind, ID, the exchange involved and an
     `action`: `created`, or `deleted` when a later exchange deleted it (a second record,
     since takes are append-only; see ADR 0003)

   Records belonging to the same exchange share an exchange index.

5. **Human readability is provided by `retake diff`**, which compares cassettes by meaning,
   at the conversation level. Readable raw `git diff` or GitHub PR diffs are not a goal.
   Fine-grained records keep raw diffs tolerable as a side effect.

   *Not yet implemented:* `retake diff` (ADR 0014). `retake show` (ADR 0015) prints one
   take readably in the meantime.

6. **Compression is optional and explicit**: `--compress zstd` writes `.take.zst`. Readers
   detect the format by both magic bytes and file extension; **magic bytes win** when they
   disagree. There is no automatic compression threshold.

   *Not yet implemented.* Retake writes only `.take` files; a take whose bytes start
   with the zstd magic number is refused as not supported yet.

7. **No size cap** on cassettes. **No content de-duplication** inside a cassette; zstd
   removes most repetition. **Git LFS** is documented as an option, not configured by Retake.

## Alternatives considered

- **Normalized model only.** Gives clean diffs and is provider-neutral, but replay has to
  rebuild provider bytes, and a bug in that rebuild changes what the agent sees. Old
  cassettes also become stuck on the normalizer version that wrote them.
- **Raw and normalized both stored.** Doubles the size, and creates a "which copy wins?"
  problem when they disagree.
- **Byte-exact raw.** Gains nothing that any known SDK depends on (key order, whitespace),
  and makes diffs unusable because minified JSON is one line.
- **Delta-encoded requests.** Smaller files with a single diff per change, but readers must
  rebuild a chain of records, corruption spreads to later turns, and history-rewriting
  features (compaction, context editing) need edit operations, not only appends.
- **Requests as JSON Patch (RFC 6902) against an earlier request**, falling back to a full
  request when the patch is not smaller. Reconsidered on 2026-12-03 with size estimates
  (e.g. a 30-turn coding agent: ~7.6 MB full vs ~0.5 MB patched). It is provider-agnostic,
  handles history rewrites and would record conversation links as verified facts, but
  lines would no longer stand alone, readers must rebuild chains, and the writer must keep
  earlier requests. Full requests were kept.
- **YAML.** Readable, but the Rust ecosystem's `serde_yaml` is archived and its forks are
  young. Implicit typing surprises people who hand-edit files.
- **Pretty-printed JSON or one line per exchange.** Either poor diffs (one line per exchange)
  or no cheap appending and no crash tolerance (a single JSON document).
- **Automatic compression threshold.** A cassette could switch between `.take` and
  `.take.zst` from one recording to the next, which git sees as a delete plus an add.
- **Content-addressed de-duplication.** Saves space, but complicates the format for a gain
  zstd mostly already provides.

## Consequences

- Positive: old cassettes benefit from every normalizer improvement; the format is simple
  to read from any language; partial writes are tolerable because a truncated last line
  can be detected and dropped.
- Negative: cassettes grow roughly quadratically with turn count; raw `git diff` is not a
  readable review surface, so reviewers must use `retake diff`; provider-specific shapes
  live in the file, so the format is only as stable as the providers' APIs.
- Follow-ups: full record schema; versioning and compatibility rules; metadata and
  staleness detection; handling of binary content (images, PDFs, audio).
