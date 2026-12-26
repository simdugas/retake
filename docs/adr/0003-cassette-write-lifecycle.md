# 0003. Cassette write lifecycle

- Status: Accepted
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
   to `<name>.take`, replacing the previous cassette. (Exception: in runs where
   `_session.take` has dependents, all renames happen at the end of the run, ADR 0007.)
   Until then the previous cassette is untouched, so a crash keeps the last good version.

3. **Recordings from failed tests are discarded** by default, and the previous cassette is
   kept.
   - `--keep-failed` keeps them, with `"outcome": "failed"` in the take's footer record
     (per-test takes end with `{"type":"footer","outcome":"passed"|"failed"}`; the
     header is written before the outcome is known, so the outcome cannot go there without
     a rewrite).
   - Replay refuses a cassette marked `outcome: failed` unless `--allow-failed` is given.
   - A passing test that makes no requests while recording has its previous take deleted,
     since that take is stale; a failing or skipped one keeps it (ADR 0006).

4. **Errors caused by the recording environment are not stored as truth.** Errors are
   classified by status and by error type (below):
   - *Account errors* (`401`, `402`, `403`, and account error types such as
     `billing_error` for exhausted credit): the recording is **refused**.
   - *Transient errors* (`429`, any `5xx`, streams the provider cut off (ADR 0004), and
     requests that never reached the provider because the connection failed):
     if the same request (same path, canonical body)
     is then retried successfully, the error exchange is **dropped** from the cassette and
     listed in the recording summary. If it is not retried successfully, the recording is
     refused.
   - *Request errors* (any other `4xx`, e.g. `400`): kept, since a test may cover them,
     unless their error type is stricter.

   *Error types*: a `200` stream can carry an `error` event (e.g. `overloaded_error`, the
   in-band equivalent of a `529`), and a non-streamed error response (status `400` or
   above) usually has a JSON body naming its type in `error.type` (e.g. a `400` with
   `billing_error` when the credit balance is too low). Both are classified with one
   table; message text is never matched:

   | Error type | Class |
   |---|---|
   | `overloaded_error`, `api_error`, `rate_limit_error`, any type not listed here | Transient |
   | `authentication_error`, `permission_error`, `billing_error` | Account |
   | `invalid_request_error`, `not_found_error`, `request_too_large` | Kept (request error) |

   - Any `error` event anywhere in a stream classifies the exchange by its error type,
     also when the client then closed the stream.
   - OpenAI has its own table (decision log row OA7): an error's kind is its `code` when
     that code is classified, else its `type`. `insufficient_quota`, `invalid_api_key`
     and the spend- and usage-limit codes are account errors, so a `429` out of quota
     refuses the recording; `invalid_request_error`, `model_not_found` and
     `context_length_exceeded` are kept; anything else is transient. An OpenAI stream's
     error event is a `data` object with an `error` member, and a `2xx` Chat Completions
     stream closed without `data: [DONE]` is classified as one the provider cut off
     (decision log row OA6). A Responses API stream ends with its own events instead
     (decision log rows RSE1 and RSE2).
   - For a non-streamed response, the status's class and the error type's class combine
     by severity (account, then transient, then kept, then success): the more severe
     wins, so the body can make the class stricter, never milder. A `400` with
     `billing_error` is an account error, a `400` with `overloaded_error` is transient,
     and a `401` with `invalid_request_error` stays an account error. A body that is not
     JSON, or has no `error.type`, is classified by its status alone.

   The take format is unchanged: the class is derived from the recorded events and
   bodies, and `stream_end` keeps its meaning (ADR 0004).

   A failed write to the take (a full disk, a `_blobs/` directory that cannot be written)
   also refuses the recording: no later write is attempted and the test fails. This
   includes the end of the recording: a footer that cannot be written, flushed or synced,
   or a `.partial` that cannot be reread for the final scan, refuses it like any other
   write, and a footer already written is dropped from the kept `.partial`.

   A refused recording is treated like a failed test (previous cassette kept), except that
   its `.partial` is kept for debugging like any leftover (item 5), unless the final
   redaction scan found a secret in it (ADR 0005 #8), in which case it is deleted. The
   kept `.partial`'s header is rewritten with an optional `refused` field holding the
   reason (redacted, then covered by the final scan), even when the resources it created
   cannot be saved to `_resource.take` (item 9); a `.partial` that cannot be marked is
   deleted rather than left looking like a crash's leftover. `retake finalize` never
   finalizes a marked `.partial`: a refused `_session.take.partial` makes it finalize
   nothing and exit 1, and other refused leftovers are listed as refused. Leftovers
   written before the field existed are unmarked and look like a crash's. Refusal
   is decided at the end of the run (or test), never by stopping the run early. Compressed
   error responses are not recorded and so not classified; this is left to the
   binary-content ADR. Tests opt out per status or error type with the `expect_errors`
   option in `begin` (ADR 0006), e.g. `expect_errors: [429]` keeps a real `429` and its
   retry. An error type name matches the error however it arrives, in a stream or in a
   non-streamed body: `expect_errors: ["overloaded_error"]` keeps a `529` with that type
   and an in-band overload, and `["billing_error"]` a `400` or `402` billing error. A
   status keeps a non-streamed error of that status even when its body's error type is
   stricter: `expect_errors: [400]` keeps a `400` with `billing_error`. A status does not
   name an `error` event in a stream. In `_main.take` mode,
   `--allow-errors` does the same for the whole run. The footer lists the exchanges whose
   account or transient errors were kept this way (`kept_errors`, an optional field, so
   no format change under ADR 0011 #1), and `retake check` warns only about such errors
   that are not listed: takes recorded before the field existed, or edited by hand.
   Transient-error exchanges are appended like any other; when a retry succeeds, a `dropped`
   record marks the earlier exchange so replay ignores it (ADR 0001). No rewrite and no
   in-memory holding are needed.

5. **Leftover `.partial` files are kept** until `retake clean` removes them, for debugging.
   `retake init` adds `*.take.partial` to `.gitignore`. A `.partial` is rewritten (marked
   refused, completed by `retake finalize`) through a temporary copy next to it
   (`.take.partial.refusing`, `.take.partial.completing`), which is removed if the rewrite
   fails. `.gitignore` does not cover such a copy and the final scan never read it, so one
   left by a run that stopped mid-rewrite is a leftover too: `retake check` warns about it
   and `retake clean` removes it. A temporary copy is always created under a name
   nothing holds: whatever a stopped run (or a commit) left at that name is removed
   first, never written through.

6. **The plugin tells the proxy when a test ends, and its outcome, through an HTTP control
   endpoint on the proxy** (ADR 0006). If that signal never arrives (the plugin crashed, the
   runner was killed), the `.partial` stays a `.partial`. If an exchange is still in flight
   when the in-flight timeout expires, completed exchanges are finalized and the unfinished
   one is dropped. After the wrapped command exits, the proxy instead waits a fixed
   shutdown grace of 10 seconds, not the in-flight timeout, since nothing is left to
   finish the exchange (ADR 0006 #11).

7. **Records are written in arrival order.** Parallel sub-agents in one test may interleave
   differently between runs.

8. **Reproducibility is semantic, not byte-for-byte.** Re-recording identical behaviour may
   produce a file with different bytes, so `git diff --exit-code` is not a drift check.
   Semantic drift detection is a planned follow-up (ADR 0010 #8); `retake check` validates
   takes statically.

9. **Server-side resources created while recording are tracked in the take file.** Provider
   adapters recognise endpoints that create and delete resources (files, stored responses,
   sessions, batches, vector stores, containers) and append a `resource` record (ADR 0001).
   - The run summary lists resources the recording created and did not delete.
   - **`retake reap`** (named apart from `retake clean`, which only deletes local files)
     deletes leftover resources, using the user's own credentials,
     after confirmation (refused in headless mode unless `--yes`, as in ADR 0002). It only
     deletes IDs found in `resource` records, never anything else in the account.
     - A resource already gone (404) counts as reaped. A batch is cancelled first, then
       deleted; one still cancelling makes `reap` exit 1 ("run `retake reap` again later").
     - Credentials: `ANTHROPIC_API_KEY`, or `ANTHROPIC_AUTH_TOKEN` as the SDK accepts it;
       `OPENAI_API_KEY`, with `OPENAI_ORG_ID` and `OPENAI_PROJECT_ID`. A provider without
       a credential or a usable destination fails only its own deletions (decision log
       row OA13).
     - Tracked kinds in v0.1: Anthropic files and message batches, and OpenAI files
       (decision log row OA12). Other kinds (Skills, Managed Agents objects, files
       created inside code execution, OpenAI uploads and vector stores) are listed in the
       guide as not tracked yet; each provider's endpoint table is built to add them.
   - Recordings are **not** refused for leaving resources behind: tests may create state on
     purpose and remove it in teardown.
   - **When a recording is discarded or refused, or a take or `.partial` holding
     `resource` records is replaced or removed, those records are first appended to
     `_resource.take`** (ADR 0002), so `retake reap` can still find every resource a run
     created. When they cannot be saved, nothing that names them is removed: a discarded
     recording keeps its `.partial`, marked refused (item 4) for that reason, a take is
     not replaced and the new recording stays a `.partial`, and `retake clean` keeps
     a leftover. The command reports it and fails. A take that cannot be opened (a
     symbolic link, item 10, or a file Retake may not read) is such a case, and a
     recording refuses to start over it, before it makes any request. One that can be
     opened but holds lines that cannot be read (a hand edit, a merge conflict, a
     compressed take) is replaced, since re-recording is how it is repaired. The records
     that can be read are saved, and a warning names the take and counts the other lines.
   - A record is appended to `_resource.take` on a line of its own: if the file does not
     end with a newline (a write was interrupted), one is written first, so the torn line
     never swallows the new record.

10. **Files in a takes directory are never followed through symbolic links.** A takes
    directory is committed, so a pull or a checkout can put a symbolic link at any name
    Retake reads or writes there: a take, a `.partial`, a blob, `_resource.take`, or a
    temporary copy (item 5). Retake refuses to read or write a take, `.partial`, blob or
    `_resource.take` that is a symbolic link (or is not a regular file), naming it, and
    creates temporary files only where nothing exists (item 5), so a link can neither
    redirect a write to a file elsewhere nor make a read never end (a link to
    `/dev/zero`).

    **No directory inside a takes directory may be a symbolic link either**, `_blobs/`
    included: a commit can link one to a directory elsewhere, and a recording would then
    write or replace files there. Retake refuses every path through such a link, whether
    it reads, writes, creates, renames or removes it, and creates no directory through
    it. This holds wherever the link leads, also back into the takes directory. The
    error names the linked directory (escaped, ADR 0015 item 7). The takes directory
    itself, and the directories above it, may be links: the user chose that path.

    All these operations go through one type (`TakesDir` in `src/take/files.rs`), which
    looks at each directory between the takes directory and the file before using the
    path. That is sound for a link in the repository, which is there before Retake
    starts. Not covered:

    - A process that swaps a directory for a link between the check and the use. It can
      already write as the user.
    - Hard links and mounts, which a commit cannot hold.
    - A take that `retake show` is given by a path outside `--takes-dir`. Retake cannot
      tell where its takes directory begins, so only the file itself may not be a link.
      `show` only reads.

    What the commands do with links:

    - A link that leads nowhere is still a link, not a missing file: at every name Retake
      looks for, it is treated as one that leads to a file there.
    - `retake check`, `retake ls`, `retake show`, `retake upgrade`, `retake clean`,
      `retake reap` and `retake finalize` search a takes directory without following any
      link in it.
    - `check` reports a linked take, `.partial`, `_resource.take` or directory as an
      error. A link that leads nowhere, at a name Retake does not look for, counts as a
      linked directory, since Retake cannot tell what it was meant for.
    - `ls` and `show` treat a linked take as unreadable, and warn about a linked
      directory, as `reap` and `finalize` do.
    - `record` refuses to start over a linked `_main.take` or `_session.take`, and refuses
      the test whose take is linked, wherever the link leads. A take that becomes a link
      during the run is not replaced, by the run or by `finalize`. Its resources cannot be
      saved to `_resource.take` without following the link (item 9).
    - `reap` also warns about each linked take, since it cannot list the resources in
      it. It refuses a linked `_resource.take`, wherever the link leads, and then deletes
      nothing: it could not record there what it deleted. It reads no `.partial`, linked
      or not.
    - `finalize` also warns about each linked `.partial`, which it does not finalize. It
      fails when `_session.take.partial` is a link, wherever it leads.
    - `upgrade` reports linked takes and directories, and fails.
    - `clean` removes a linked `.partial`, or a link at the name of a temporary copy,
      like any leftover (item 5). It removes the link, never its target, and saves no
      resources from it (item 9). A linked take or directory makes `clean` fail, after
      it has removed the other leftovers. It then removes no blobs, since a take it does
      not read may use them. A linked `.partial` does not stop it: a `.partial` keeps no
      blob, linked or not (ADR 0009 item 4). Nor does a linked `_resource.take`, which
      refers to none. `clean --dry-run` reports the same and exits with the same code.
    - `check` warns about a link at the name of a temporary copy of a `.partial`, which
      Retake never reads and removes before writing.

## Alternatives considered

- **Buffer in memory and write at the end.** Simple and atomic, but memory grows with
  request size and turn count, and a crash loses everything.
- **Append directly to `<name>.take`.** A crash replaces a good cassette with half a file.
- **Keep failing recordings by default.** A misbehaving run would become the truth that
  replay serves.
- **Refuse any account or transient error.** Strict, but one provider blip during a large
  re-record job refuses that test's recording.
- **Keep transient errors with a warning.** Faithful, but on replay the SDK honours the
  recorded `retry-after` and actually sleeps, so replays become slow and depend on what
  happened during the recording.
- **Refuse recordings that leave server-side resources behind** (rig-cassette's approach).
  Too strict for tests that create state on purpose and clean it up in their own teardown,
  which runs after Retake decides.
- **Keep discarded recordings' resources only in the run summary,** or in a sidecar next to
  each test's take. A summary line is easily missed, and per-test sidecars scatter a
  reap worklist across the tree.
- **Track resources without a reap command.** Leaves users to find and delete leftovers
  by hand, so in practice nobody does.
- **No error handling beyond failed tests.** A resilient agent that degrades gracefully on
  an expired key or exhausted quota passes its test, and the error becomes the recorded truth.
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
