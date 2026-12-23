# Normalization rules

Some values in a request change on every run, such as a timestamp in a system prompt, a
UUID your agent generates, a temporary path, or a tool list built from a set. Without
help, those requests would never match their recording. Normalization rules hide these
differences so the requests match.

Retake stores takes unchanged. It applies the rules at replay time, to both the recorded
request and the incoming one. So a change to a rule affects every existing take at once.

## How a rule works

A rule is a regex replacement on string values. Each match becomes a numbered
placeholder. The first value becomes `<KIND_1>`, the next different value `<KIND_2>`, and
a value that repeats keeps its number.

Retake numbers the placeholders separately for each request. So two runs that generate
different IDs still match. But a request that uses one ID where the recording used two
different IDs doesn't match.

## Selectors

A rule applies to the parts of the request that its `select` names. Selectors work the
same way for every provider:

| Selector | Anthropic Messages API | OpenAI Chat Completions API |
|---|---|---|
| `system` | the `system` field | `content` of `system` and `developer` messages |
| `user_messages` | user message content, except `tool_result` blocks | `content` of `user` messages |
| `assistant_messages` | assistant message content, except `tool_use` blocks | `content` and `refusal` of `assistant` messages |
| `tool_results` | the `content` of `tool_result` blocks | `content` of `tool` messages |
| `tool_call_args` | the `input` of `tool_use` blocks | `tool_calls[].function.arguments` |
| `tool_definitions` | the `tools` array | the `tools` array |
| `all` | the whole body | the whole body |

The deprecated OpenAI `functions`, `function_call` and `role: "function"` fields have no
selector; use raw paths for them.

For a field that no selector covers, use a raw path instead. A raw path starts with `/`.
It is a JSON Pointer in which a `*` segment matches any key or index, such as
`/metadata/user_id` or `/messages/*/content`. Raw paths depend on the provider's request
format.

A rule applies to everything inside what it selects. `except` takes selectors in the same
form and removes them from the selection.

## Built-ins

| Built-in | Default | Matches | Placeholder |
|---|---|---|---|
| `uuid` | on, everywhere | `123e4567-e89b-12d3-a456-426614174000` | `<UUID_1>` |
| `iso-timestamp` | on, except in `user_messages` | `2026-12-05T10:11:12Z`, `2026-12-05 10:11`, with optional seconds, fraction and offset | `<TIMESTAMP_1>` |
| `temp-path` | on, everywhere | `/tmp/…`, `/var/folders/…`, `/private/var/folders/…`, `C:\Users\…\AppData\Local\Temp\…`, `C:\Windows\Temp\…` | `<TEMP_PATH_1>` |
| `iso-date` | off | `2026-12-05` | `<DATE_1>` |
| `unix-timestamp` | off | any 10-digit number | `<UNIX_TIME_1>` |

Three structural built-ins are also on by default:

- `crlf` turns CRLF into LF in every string. Retake compares all other whitespace
  exactly.
- `embedded-json` compares a string in `tool_results`, or in OpenAI's `tool_call_args`,
  that parses as a JSON object or array as parsed JSON, so key order and whitespace
  don't matter. Rules then apply to the strings and numbers inside it. Retake also
  parses JSON inside such JSON, up to 4 strings deep and 128 nested arrays and objects in
  all. It compares anything deeper as text.
- `unordered-tool-definitions` compares the `tools` array in any order.

Redaction runs as one more built-in rule. You set it up in `[redact]`, not here, and
replay doesn't count it or name it in its reports. See
[Placeholders](redaction.md#placeholders).

## `[match]` in `retake.toml`

```toml
[match]
unordered = ["/metadata/tags"]       # raw paths of arrays compared in any order

[match.builtins]
iso-date  = true                     # turn an off-by-default built-in on
temp-path = false                    # or one off (crlf, embedded-json and
                                     # unordered-tool-definitions too)
uuid = { select = ["tool_results", "tool_call_args"] }   # or re-scope it
# a table also takes `except`, `tests`, and `enabled = false`

[[match.rules]]
name    = "prompt-date"
select  = "system"                   # a selector, `all`, a raw path, or a list of them
pattern = '\d{4}-\d{2}-\d{2}'
replace = "DATE"                     # becomes <DATE_1>, <DATE_2>, ...
tests   = ["tests/agent/test_booking.py::*"]   # optional

[[match.rules]]
name      = "price-noise"
select    = "tool_results"
tolerance = 0.01                     # JSON numbers within 0.01 compare equal

[[match.rules]]
name   = "screenshots"
select = "user_messages"
media  = "image/*"                   # binary parts of this media range...
match  = "any"                       # ...match any content of the range
tests  = ["tests/test_screenshot_*"] # optional, as for any rule
```

A rule does exactly one of three things:

- replace text, with `pattern` and `replace`
- allow a numeric difference, with `tolerance`
- relax binary matching, with `media` and `match`

### Names and patterns

- `name` may use a-z, 0-9 and `-`, and can't be the name of a built-in.
- `replace` may use letters, digits, `_` and `-`.
- `pattern` uses the syntax of Rust's `regex` crate, which always runs in linear time. It
  has no look-around and no backreferences. Retake checks patterns when the file loads.
- To ignore a value entirely, replace the whole value, for example with
  `pattern = '(?s).+'`.

### Tolerance

`tolerance` is an absolute difference. It applies only to JSON numbers, including numbers
in tool results that Retake parsed as JSON. No built-in uses a tolerance.

### Binary content

`media` and `match = "any"` relax how binary parts match. In the selected parts of the
request, a binary part matches any content of the same media range if its media type is
in the `media` range, such as `image/png` or `image/*`. This covers binary parts that were
withheld or stored in a blob. Use it for screenshots or re-encoded uploads whose bytes
change on every run.

Retake can't tell whether two images look alike. A media rule can therefore hide a real
change in an image, so limit it with `select` and `tests`. The guard checks media rules,
and the summary counts them, like any other rule.

### Limiting a rule to some tests

`tests` limits a rule to the takes of tests whose ID matches one of its globs. In a glob,
`*` matches any characters and `?` matches one.

Without `tests`, a rule applies to every take. With `tests`, it never applies to
`_main.take` or `_session.take`.

An unknown key is an error.

## How rules combine

Retake puts every request through the same steps, for both the recorded request and the
incoming one:

1. **Structural rules.** CRLF becomes LF, and JSON in tool results is parsed.
2. **Replace.** Retake scans each string once. At each position it uses the match that
   starts first. If several start at the same position, the longest wins. If they are the
   same length too, a user rule wins over a built-in one, and then the rule earlier in the
   file wins. Rules never see each other's output, so `iso-timestamp` takes a whole
   timestamp even when a date rule is also active.
3. **Sort.** Retake sorts the arrays that are compared in any order. When it compares
   placeholders, it looks only at their kind.
4. **Number.** Retake numbers the placeholders, walking the body with object keys sorted.
5. **Compare.** The two requests must be equal, apart from numeric tolerances that a rule
   sets.

## The guard

When Retake loads a take, it normalizes every recorded request. A rule could make two
recorded requests compare equal even though their bodies and their responses differ.
Replay could then serve the wrong response, so Retake refuses the take. Without a plugin,
the run fails with exit code 2 before your command starts. With a plugin, the test fails.

The message names the rules and both exchanges:

```text
retake: cannot load tests/takes/_main.take: normalization rule(s) any-order make recorded exchanges #0 and #1 indistinguishable: their requests differ but normalize to the same value, and their responses differ, so replay could serve the wrong one. Narrow the rule in retake.toml (e.g. with `select` or `tests`). The requests differ in:
  body system: #0 "Handle order 7", #1 "Handle order 8"
```

Redaction never triggers the guard. If two recorded requests differ only in which secret
they carry, Retake treats them as the same request and serves them in recorded order.

## What replay reports

The run summary counts the matches that were exact and the matches that needed rules,
broken down by rule:

```text
retake: replayed 7 exchange(s) from tests/takes/_main.take
retake: matches: 3 exact, 4 with rules (crlf 1, embedded-json 1, iso-timestamp 1, unordered-tool-definitions 1, uuid 1)
```

A rule counts for a match when the match would fail without it. Rules that never made a
difference aren't listed.

Redaction isn't counted. Retake numbers recorded placeholders per take and incoming ones
per request, so the numbers often differ. A match whose only difference is in redacted
values counts as exact.

`retake replay --verbose`, or `RETAKE_VERBOSE=1`, prints each difference that the rules
hid, as Retake matches the request:

```text
retake: POST /v1/messages: matched recorded exchange #0 with rule(s) iso-timestamp; differences hidden:
  body system: recorded "Now: 2026-12-01T09:00:00Z", request "Now: 2026-12-05T17:45:12Z"
```

It shows values as they are stored, with placeholders renumbered for each request.
Secrets appear as placeholders, and it leaves out placeholders that differ only in their
number.

When a request doesn't match, the description shows normalized values only:

```text
retake: no recorded response for POST /v1/messages (retake_no_match):
closest recorded exchange is #0 (first 2 of 3 message(s) identical); it differs in:
  body messages[2].content[0].content.⟨json⟩.parent: recorded "<UUID_2>", request "<UUID_1>"
```

`⟨json⟩` in a path marks JSON that Retake parsed out of a tool result string.
