# 0015. `retake show`

- Status: Accepted
- Date: 2026-12-06
- Deciders: project owner

## Context

A take is JSON Lines (ADR 0001): readable in principle, long in practice. Every request
repeats the whole conversation (ADR 0001 #3), a streamed reply is spread over dozens of
`event` records (ADR 0004), and binaries are hashes or blob references (ADR 0009).
Reviewing a recording, or finding out why replay refused or mismatched, meant reading raw
records. `retake diff` (ADR 0014) compares two sets of takes and is not built yet;
nothing showed one take as the conversation it recorded.

Takes are committed and may come from other people or other machines, so their content
is untrusted input to a terminal. They are also already redacted (ADR 0005), and a
viewer must not undo or weaken that.

## Decision

1. **Read-only and offline.** `retake show` reads take files and nothing else that could
   change what it shows: it calls no network service, needs no API key, and reads no
   environment variable except `NO_COLOR` (and `RETAKE_TAKES_DIR`, the takes directory,
   like every other command). Values are shown as recorded, so redacted values stay
   placeholders.
2. **Built from the records as stored.** The view is built from the take's records once
   the take parses (ADR 0001 #4), not from the exchanges replay loads. So it shows what
   replay skips: exchanges dropped for a successful retry, streams that never ended, and
   requests without a response. Blobs are shown as references (media type, size, file,
   and whether the file exists), never read; `retake check` verifies them (ADR 0009 #5).
3. **A view model separate from its renderers.** One module turns a take into a view of
   its conversation and elides nothing; a renderer turns the view into output. The
   terminal renderer is the only one now; an `--html` renderer, later, reuses the same
   view model. The view is the same for every provider: OpenAI Chat Completions maps
   onto the messages, blocks and usage Anthropic's Messages API does (decision log
   row OA14).
4. **Takes are named by file, by path, or by test ID.** Each argument is a take file's
   path, a path relative to the takes directory (with or without `.take`), or a test ID
   as `retake ls` prints it, tried in that order. Without arguments, every take in the
   takes directory is shown.
5. **No `--json`.** The take is already the machine-readable form, described by its
   schema (ADR 0012); tools read it directly.
6. **Elision belongs to renderers, is always announced, and `--full` undoes it.** Long
   parts (the system prompt after its first line, the earlier messages of a request,
   thinking, long text and JSON) are cut by the renderer, each with a note saying what
   was left out; `--full` cuts nothing.
7. **Every string from the take is escaped before display.** C0 and C1 control characters
   and DEL are shown escaped (e.g. `\x1b`), so a take cannot send control sequences to the
   terminal; so are the invisible format characters that reorder or hide text
   (bidirectional embeddings, overrides, isolates and marks such as U+202E and U+2066;
   zero-width spaces and joiners; invisible operators; the byte order mark; the soft
   hyphen; interlinear annotation; and tag characters), as `\u{202e}`. Joiners in emoji
   and some scripts are shown escaped too: what is in the take is what is seen. Newline
   and tab are kept only in text shown over several lines (messages, thinking, the system
   prompt, documents); every other value (test ID, model, path, IDs, names, error kinds
   and messages) is escaped on one line, so a take cannot forge a line of the view. The
   only escape sequences written are the renderer's own colours. `retake ls` escapes the
   cells of its table the same way, newline and tab included, so a take cannot add a row
   either. The guarantee covers every human-readable output of every command, not only
   `show` and `ls`: `check`'s findings, `reap`'s list of resources before its confirmation
   prompt, `finalize`'s lines, staleness warnings, the matcher's mismatch, staleness and
   guard messages (printed and returned to the client), and errors that quote a take. A
   message that quotes a take escapes the quoted value on one line where the message is
   built, so every consumer (terminal, `--json`, the plugin) gets it safe. The path of a
   file in the takes directory is escaped like a quoted value (`escape::path`): the
   directory is committed, so a file's name can hold what a take can. `check`'s
   findings and the error that ends a command (which may quote a take through a parse
   error) are also escaped whole as they are printed, keeping only their own line breaks.
   `--json` outputs keep the take's own values (paths, test IDs) as they are: JSON escapes
   them.

## Alternatives considered

- **Pretty-printing the JSON lines.** Still one record per exchange part, with every
  request repeating the conversation; no better than `jq`.
- **Showing the loaded take, as replay sees it.** Hides exactly what a reader debugging a
  recording needs: dropped exchanges, unfinished streams, responseless requests.
- **Reading blobs to show their content.** Images do not belong in a terminal, and
  checking blobs is `retake check`'s job.
- **A `--json` output.** A second machine-readable form of the take, with its own
  contract to version (ADR 0011 #8), for nothing the take does not already give.
- **Eliding in the view model.** Every renderer would inherit one choice of what to cut,
  and `--full` would need a second model.
- **Printing take content as is.** A take could set the terminal's title, clear the
  screen, or hide text from the reader.
- **Waiting for `retake diff`.** It compares two sets of takes; reading one take is a
  separate, everyday need.

## Consequences

- Positive: a recording can be reviewed and debugged without reading raw records, with no
  key and no network; untrusted takes cannot reach the terminal's control sequences; an
  HTML view can reuse the model.
- Negative: renderers must handle every new block or record type the take format gains;
  what counts as a request's "new turn" (the messages after the last assistant turn) is a
  heuristic, a display choice that never affects replay.
- Follow-ups: the `--html` renderer.
