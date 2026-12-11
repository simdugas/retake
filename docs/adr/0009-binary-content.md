# 0009. Binary content

- Status: Accepted
- Date: 2026-12-05
- Deciders: project owner

## Context

Takes are text (ADR 0001), and nothing reaches disk unless redaction can scan it (ADR 0005).
LLM traffic still carries content that is not text:

- images and PDFs sent inline as base64 blocks in messages, often re-sent on every turn of
  a conversation, since requests are stored in full (ADR 0001);
- base64 payloads that are text underneath (`text/plain`, `text/csv`, `application/json`);
- file uploads (`multipart/form-data`, e.g. the Files API), whose boundary string is random
  on every run;
- binary responses (generated images, file downloads) from other providers and APIs;
- responses compressed despite `accept-encoding: identity`.

Before this ADR, unscannable request parts were replaced by a hash and size, unscannable
responses were withheld (replay fails, ADR 0005 #9), `--allow-unscanned` stored content inline
as base64, multipart bodies could never match on replay, and compressed error responses were
not classified (ADR 0003 #4). A binary whose bytes change between runs (screenshots,
re-encoded uploads, PDFs with a creation date) could never match.

## Decision

### Matching

1. **Binary parts match by exact hash by default** (of the decoded bytes, so the same
   content matches however it is base64-encoded). A part is stored as
   `{"withheld": "sha256:…", "bytes": N, "media_type": "…"}` (ADR 0005 #9), or as a blob
   reference (item 4), and two parts match when their hashes are equal.

2. **A normalization rule can relax binary matching** for chosen locations to "any content
   of a matching media type". It is written as an ordinary rule (ADR 0008) with `media` and
   `match` instead of `pattern` and `replace`; a rule has one pair or the other, never both:

   ```toml
   [[match.rules]]
   name   = "screenshots"
   select = "user_messages"
   media  = "image/*"
   match  = "any"
   tests  = ["tests/test_screenshot_*"]   # optional, as for any rule
   ```

   Such rules share `select`, `tests` and `except` with text rules, are covered by the guard
   (ADR 0008 #16), and are counted in the run summary (ADR 0008 #17). Perceptual ("visually
   similar") matching is not offered.

### Storage

3. **Binaries stored by opt-in go to blob files, not inline.** With `--allow-unscanned`
   (ADR 0005 #9), matching content is written to a content-addressed file and the take
   refers to it by hash:
   `{"blob": "sha256:…", "bytes": N, "media_type": "image/png"}`. Takes stay pure text,
   a binary repeated across turns or tests is stored once, and reviewers see a real image
   in code review.
4. **One `_blobs/` directory at the root of the takes directory**, shared by all takes, with
   files named `sha256-<hex>.<ext>` (extension from the media type, `bin` when unknown).
   Blobs are written before the record that refers to them, so a finalized take never refers
   to a missing blob. `retake clean` also removes blobs that no take refers to (a
   `.partial` is not a take), unless a take or directory is a link, which it does not read
   (ADR 0003 item 10). Since the
   directory is shared, moving or pruning takes (`retake mv`, `retake prune`, when they exist)
   needs no blob changes; `retake clean` removes what becomes unreferenced. `retake init`
   adds a `.gitattributes` entry marking `_blobs/` files as binary; Git LFS is optional and
   documented.
5. **Blobs are verified when a take is loaded.** Every blob a take refers to must exist and
   match its hash, or the take is refused (exit 2) naming the missing or changed blob, as
   for a take without a footer (ADR 0001). A blob is read no further than its recorded
   size and one byte, and one that is a symbolic link, or in a
   linked `_blobs/`, is refused (ADR 0003 item 10).
   Each distinct blob is read and verified once per load, and its content is shared by
   every reference to it. The content all of a take's references stand for, counted
   once per reference, may not exceed 1 GiB: a take whose references would expand to
   more is refused, so a few hundred kilobytes of take naming one large blob many
   times cannot make a load allocate gigabytes.
6. **Content not opted in stays hash-only**: nothing but the hash, size and media type
   reaches disk (ADR 0005 #9 unchanged).

### Text inside base64

7. **Text-like base64 payloads are decoded and scanned.** For `text/*`, `application/json`
   and `application/xml` (and `+json` / `+xml` types), Retake decodes the payload, redacts
   it (ADR 0005), and stores it as readable text with a marker, e.g.
   `{"type": "base64", "media_type": "text/plain", "text": "…"}`. Replay re-encodes it,
   so the wire format is unchanged; matching compares the decoded text, so redaction and
   normalization rules apply to it. Payloads that do not decode as UTF-8 stay
   unscannable.
8. **Images and PDFs are never decoded to scan them.** They stay hash-only unless opted in.
   Extracting PDF text would need a heavy dependency, and "no secret found in the extracted
   text" is a weaker promise than the README guarantee.

### Responses

9. **Binary responses stay withheld unless opted in** with `--allow-unscanned`; opted-in
   content goes to blobs (item 3). Replay never serves stand-in content (e.g. a blank image)
   for a withheld part: tests must not pass on fake data unnoticed. This also applies to
   base64 blocks inside streamed events.
10. **Compressed responses are decompressed while recording** (gzip, br, zstd), then
    treated like any other response: classified (ADR 0003 #4), redacted, and stored decoded.
    Replay serves them uncompressed, without `content-encoding`. This also applies to
    compressed streams, which are decoded before SSE parsing.
    - *One encoding:* several `content-encoding` header lines are one list of layered
      encodings (as `gzip, br` on one line), and layered encodings are not decoded: the
      body is withheld (ADR 0005 #9), and a stream is passed through without being
      recorded.
    - *Size limit:* a body decodes to at most 64 MiB. Past that, decoding fails as for a
      corrupt body: a body that is not streamed is withheld and passed to the client as
      sent, and a stream is cut off as `upstream_error` (ADR 0004 #5). A small compressed
      body could otherwise expand without bound in memory.

### Uploads

11. **Multipart requests are parsed.** Text fields are compared as text, with redaction and
    normalization; file parts are compared as binary parts (items 1–2) and stored as
    hash-only or blobs (items 3, 6), as `body_multipart`. The boundary string is ignored for
    matching; replay never rebuilds a request body, so it is not needed there.
12. **File IDs returned by uploads are ordinary JSON** in the response. When a session
    fixture uploads a file that tests refer to, the reference is a `_session.take`
    dependency like any other ID (ADR 0007 #12).

## Alternatives considered

- **Exact hash only (no relaxed rule).** Screenshots and re-encoded uploads could never be
  replayed without re-recording every run.
- **Perceptual hashing.** Complex, and its fuzziness is hard to reason about in tests.
- **Inline base64 for opted-in binaries.** A 2 MB image re-sent on ten turns becomes
  ~27 MB of take, and diffs become unreadable.
- **One blob directory per take.** Self-contained, but duplicates shared fixtures; moves and
  deletions already go through Retake commands that can follow references.
- **Checking blobs only when served.** Fails late, in the middle of a run, instead of at load.
- **Storing decoded text re-encoded as base64.** Faithful to the wire, but unreadable in
  review, against ADR 0001's first requirement.
- **Extracting PDF text to decide whether a PDF may be stored.** Heavy, and a weaker
  guarantee.
- **Stand-in content for withheld responses.** Tests would pass on fake data.
- **Always storing response binaries.** Responses echo user content, and generated images
  can contain anything that was prompted.
- **Leaving multipart unsupported.** Uploads could never be replayed.
- **Keeping compressed responses withheld.** Leaves compressed account errors unclassified.

## Consequences

- Positive: images, documents and uploads replay; repeated binaries cost nothing extra;
  takes stay text and readable; compressed responses no longer hide errors.
- Negative: a take is no longer always a single file when binaries are opted in (blobs must
  be committed with it, possibly via Git LFS for large ones); relaxed binary rules can
  hide a real change in an image; multipart parsing adds surface area.
- Follow-ups: the take format changes (blob references, decoded-text marker) are part of
  format version 1 until the first release (decision S2-4); the format versioning policy and
  JSON Schema are separate topics.
