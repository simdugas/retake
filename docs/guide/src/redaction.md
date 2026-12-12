# Redaction

Retake keeps secrets out of takes in two ways:

- It records only allow-listed headers, so API keys, other credential headers and cookies
  are never written.
- It replaces anything that matches a secret pattern with a placeholder, before it writes
  a single byte to disk.

Retake never writes content it can't scan, such as an image, unless you opt in with
`--allow-unscanned`. See [Binary content](binary-content.md).

## What Retake scans

Retake scans every record before it adds the record to the take, `.partial` files
included. It scans:

- the request path and query
- the values of allow-listed request and response headers
- request and response bodies: every JSON string, object keys included, every JSON
  number, and text that isn't JSON
- stream events

A JSON number that contains a match is stored as a string with the placeholder in it, for
example `"acct": "<redacted:acct:1>"`. On replay, the same number in the request still
matches it. A redacted number in a response is replayed as that string.

### JSON escapes

Retake also reads text through JSON escapes. This matters for raw JSON text, such as a
streamed tool call's `partial_json`, an NDJSON body, or JSON text inside a string.

- A key right after an escape such as `\n`, `\t` or `\"` is redacted as if the escape
  were a space.
- A key spelled with escapes, such as `ghp_…`, or with `\/` for a slash, is redacted
  whole. It gets the same placeholder as the same key written plainly.

Retake reads JSON nested in JSON strings up to three levels of escaping deep. It doesn't
find a secret escaped more often than that. It doesn't decode other encodings, such as
percent-encoding or HTML entities, and it doesn't read images or PDFs.

## Placeholders

A secret becomes `<redacted:NAME:N>`. `NAME` is the pattern's name, and `N` counts the
different values of that pattern in the take. The same value always gets the same
placeholder within a take.

Placeholders contain no quotes or backslashes, so they are safe inside JSON strings and
JSON fragments. Nothing in a placeholder comes from the secret. Retake never matches a
placeholder that is already in a take.

On replay, your command sends the real secret again. Retake redacts the incoming request
the same way, then renumbers the placeholders on both sides by where they first appear in
the request, with object keys in sorted order. Then it compares them.

So the value of a secret doesn't matter for matching, but which values are equal does. A
request that uses one key where the recording used two different keys doesn't match.
Mismatch descriptions only ever show placeholders.

For example, here is a shortened take of a request that sent a key, and a streamed reply
that echoed it across three events. Retake trimmed the rest of the key from the second and
third events:

```text
{"type":"request","exchange":0,...,"body":{"messages":[{"content":"my key is <redacted:anthropic-api-key:1>","role":"user"}],...}}
{"type":"event","exchange":0,"offset_ms":3,"event":"content_block_delta","data":{"delta":{"text":"Key: <redacted:anthropic-api-key:1>","type":"text_delta"},"index":0,"type":"content_block_delta"}}
{"type":"event","exchange":0,"offset_ms":3,"event":"content_block_delta","data":{"delta":{"text":"","type":"text_delta"},"index":0,"type":"content_block_delta"}}
{"type":"event","exchange":0,"offset_ms":4,"event":"content_block_delta","data":{"delta":{"text":" done","type":"text_delta"},"index":0,"type":"content_block_delta"}}
```

## Built-in patterns

The built-in patterns are on by default. Each one starts with a fixed, distinctive
prefix, so ordinary prompt text doesn't trigger them.

| Name | Matches |
|---|---|
| `anthropic-api-key` | Anthropic API and admin keys (`sk-ant-api03-…`, `sk-ant-admin01-…`) |
| `openai-api-key` | OpenAI `sk-proj-`, `sk-svcacct-` and `sk-admin-` keys, and legacy 48-character `sk-` keys |
| `aws-access-key-id` | AWS access key IDs (`AKIA…`, `ASIA…`, `ABIA…`, `ACCA…`, 20 characters) |
| `github-token` | GitHub tokens (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`) |
| `slack-token` | Slack tokens (`xoxb-`, `xoxp-`, `xoxa-`, `xoxo-`, `xoxs-`, `xoxr-`) |
| `google-api-key` | Google API keys (`AIza…`, 39 characters) |
| `pem-private-key` | PEM private key blocks from `BEGIN` to `END` (RSA, EC, OpenSSH, PKCS#8, encrypted), up to 6 KiB, with real newlines or `\n` escapes |
| `retake-token` | The run's own `RETAKE_TOKEN`. This one is always on. |

AWS secret access keys, passwords and personal data have no reliable format. Add your own
patterns for them.

## `retake.toml`

Retake reads `retake.toml` from the current directory. To use another file, pass
`--config FILE` or set `RETAKE_CONFIG`. Every key is optional, and an unknown key is an
error. The file's JSON Schema is
[`schema/retake-toml.schema.json`](https://simdugas.github.io/retake/schema/retake-toml.schema.json).
See [Editor support](schemas.md#editor-support-for-retaketoml).

```toml
[redact]
builtins = true                      # false turns every built-in pattern off
disable  = ["google-api-key"]        # or turn some off by name

[[redact.patterns]]
name    = "employee-id"              # a-z, 0-9 and `-`; used in the placeholder
regex   = 'EMP-[0-9]{6}'             # Rust `regex` syntax
# max_len = 64                       # bytes; required when the regex is unbounded

[headers]
request  = [{ name = "x-tenant", match = true }]   # `match` is required
response = [{ name = "x-ratelimit-remaining" }]
```

The `[match]` table holds normalization rules. See
[Normalization rules](normalization.md).

### Your own patterns

Patterns use the syntax of Rust's `regex` crate, which always runs in linear time. It has
no look-around and no backreferences.

Retake works out the longest possible match of each pattern. It refuses a pattern when the
file loads in two cases:

- The regex has no upper bound, as with `+`, `*` or `{n,}`, and the pattern doesn't
  declare `max_len`.
- The regex can match an empty string anywhere, as `x*`, `\b` and `^` can.

A match longer than a declared `max_len` is still redacted when Retake sees it whole, but
it may get past the stream window. The final scan then fails the recording.

When matches of two patterns overlap, the whole stretch they cover becomes one
placeholder, so no part of either secret is left in clear. The placeholder is named after
the match that starts first. If two start at the same place, the longer one wins. If they
are also the same length, a user pattern wins over a built-in one.

### Extra headers

`[headers]` adds headers to the allow-lists:

- Each request header you add says whether replay matching uses it. With `match = true`,
  Retake compares its value exactly, after redaction.
- You can't add credential headers or cookies, such as `authorization`, `x-api-key`,
  `cookie` or `set-cookie`.
- Retake redacts the values of added headers like everything else. A header that carries
  a secret in no known format is recorded as it is, so add a pattern for it.

## Streams

A secret can be split across server-sent events. Retake handles this with a window for
each content block:

1. Retake holds the block's deltas back from the take until the text after the oldest
   held delta is at least as long as the longest possible match of any active pattern, or
   the block ends. With the built-in patterns, that length is 6 KiB, because of PEM
   blocks. A JSON escape counts as the character it stands for.
2. Retake writes the whole placeholder into the event where the secret starts, and trims
   the rest of the secret from the events after it. An event can end up with empty text.
3. On replay, your command reassembles the block with the placeholder in place of the
   secret.

Retake scans `input_json_delta` fragments as raw JSON, and the reassembled JSON stays
valid. It writes other events in the order they arrived, behind any held deltas.

Holding deltas back only delays writes to the take. Your command receives every byte as
the provider sends it, and Retake buffers nothing beyond the window.

## Final scan

Before Retake finalizes a take, it reads the `.partial` file back. It scans every string,
and each content block's text joined across events.

If it finds a match outside a placeholder, the recording fails. Retake deletes the
`.partial` file and keeps the previous take. The message names the pattern and the line,
never the secret.

Retake scans a refused recording's `.partial` file the same way before keeping it for
debugging, and deletes the file if the scan finds anything.
