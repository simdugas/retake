# Binary content

Retake can only redact secrets in text. It can't look inside an image, a PDF or an audio
file, so it never writes such content to a take unless you allow it. This page explains
what Retake does with binary content, compressed responses and file uploads.

## Content Retake can't scan

Retake withholds three kinds of content:

- binary media types, such as `image/*`, `audio/*`, `video/*`, `font/*`,
  `application/octet-stream`, `application/pdf` and `application/zip`
- bodies that aren't valid UTF-8
- bodies compressed with an encoding Retake can't decode

### Withheld requests

Retake stores a withheld request body as its hash, size and media type, under the key
`body_withheld`:

```json
{"withheld":"sha256:…","bytes":48213,"media_type":"image/png"}
```

A JSON body can hold base64 blocks, such as images and PDFs in messages. A base64 block
looks like `{"type":"base64","media_type":…,"data":…}`. Retake treats each block as a part
of its own. If it can't scan a block, it replaces the block's `data` with `"withheld"` and
`"bytes"`, the hash and size of the decoded content.

On replay, Retake withholds the incoming request the same way and matches on the hash. So
a test that sends the same image still replays. Only the hash, size and media type reach
the disk.

### Withheld responses

Retake withholds the whole response body. A JSON response with a base64 block that Retake
can't scan is withheld whole too.

On replay, Retake answers that exchange with a `502` of type `retake_withheld`, and the
run fails with exit code 1, as for an unmatched request. The replay summary counts the
exchange as withheld. With a test-runner plugin, the test that made the request fails.
Retake never serves made-up content in place of a withheld body.

In a streamed response, Retake withholds such a block in its `event` record, keeping only
the hash and size, and withholds the whole stream on replay. While recording, your command
still gets every event as it arrives.

### Storing it anyway

`--allow-unscanned <media types>`, or the `RETAKE_ALLOW_UNSCANNED` environment variable,
stores content of those media types without scanning it, in streamed events too. For
example:

```sh
retake record --allow-unscanned 'image/*,application/pdf' -- pytest
```

Retake stores this content in blob files. See [Blobs](#blobs).

So that reviewers can see what was stored unscanned, the take's header lists the media
ranges you allowed. Its footer lists every part stored unscanned in `unscanned`, with its
exchange, whether it was in the `request`, the `response` or an `event`, its JSON Pointer,
media type, size and blob hash.

## Text inside base64

Retake decodes base64 blocks whose media type is text, such as `text/*`,
`application/json`, `application/xml`, and types ending in `+json` or `+xml`. It redacts
the text like any other text and stores it readable, with `text` in place of `data`:

```json
{"type": "base64", "media_type": "text/plain", "text": "deploy token: <redacted:github-token:1>\n"}
```

On replay, Retake encodes the text as base64 again, so your command gets the same format
it was sent. In requests, Retake compares the decoded text, so normalization rules and
redaction apply to it.

A payload that doesn't decode as UTF-8 stays unscannable. Retake never decodes images or
PDFs to scan them. They stay hash-only unless you allow them with `--allow-unscanned`.

## Blobs

Retake puts content stored with `--allow-unscanned` in one directory, `_blobs/`, at the
root of the takes directory. Every take shares it:

```text
tests/takes/
  _blobs/
    sha256-3f1c…9a2e.png
    sha256-77b0…c41d.pdf
  _main.take
  tests/test_agent.py/test_screenshot.take
```

Each file holds the decoded content. Its name is its SHA-256 hash plus an extension from
its media type, or `bin` if the type is unknown, so a reviewer can open it. A take refers
to a blob by its hash, either as a whole body, under `body_blob`, or in place of a base64
block's `data`:

```json
{"type": "base64", "media_type": "image/png", "blob": "sha256:3f1c…9a2e", "bytes": 48213}
```

Retake stores each blob once, even if a conversation sends the same image on every turn or
several tests send it.

Retake writes a blob before the record that refers to it. When Retake loads a take, every
blob the take refers to must exist and match its hash. Otherwise replay refuses the take
with exit code 2 and names the missing or changed blob, and `retake check` reports it.

`retake clean` removes blobs that no take refers to. If any take is a symbolic link, it
removes no blobs, because it doesn't read linked takes.

`_blobs/` must be a real directory. Retake refuses a `_blobs/` that is a symbolic link.

### Committing blobs

Commit `_blobs/` with the takes. Git diffs of binary files aren't useful, so mark the
blobs as binary in `.gitattributes`. `retake init` adds the first line below. For large
blobs, consider Git LFS:

```text
tests/takes/_blobs/** binary
# or, with Git LFS installed:
tests/takes/_blobs/** filter=lfs diff=lfs merge=lfs -text
```

## Compressed responses

Retake asks the provider for uncompressed bodies, with `accept-encoding: identity`. If a
response is compressed anyway with gzip, br or zstd, Retake decodes it while recording.
This works for streamed responses too: Retake decodes a stream before it parses the
events.

Retake then treats the decoded response like any other. It classifies errors, redacts
secrets and stores the response. So a compressed `401` refuses the recording, just as an
uncompressed one does.

Your command receives the decoded response. On replay, Retake serves it uncompressed,
without a `content-encoding` header. Retake passes other encodings through and withholds
them.

## Uploads

Retake parses `multipart/form-data` requests, such as uploads to the Files API, and stores
them part by part under `body_multipart`. It leaves out the boundary, which is random on
every run, and stores the `content-type` as plain `multipart/form-data`:

```json
"body_multipart": [
  {"name": "purpose", "text": "user_data"},
  {"name": "file", "filename": "shot.png", "media_type": "image/png", "withheld": "sha256:…", "bytes": 48213}
]
```

A part with no filename, or with a text media type, is a text field. Retake redacts text
fields and stores them as text. It redacts field names and filenames too. Every other
part is binary, so Retake stores only its hash, or a blob with `--allow-unscanned`.

For matching, Retake compares the parts as the JSON document `{"multipart": [...]}`. So a
new boundary still matches, and rules can select parts with `all` or with raw paths such
as `/multipart/0/text`.

An upload returns a file ID in an ordinary JSON response. If a session fixture uploads a
file that tests then refer to, those tests depend on `_session.take`, as with any other
ID. See [Session IDs and dependent takes](session-dependents.md).
