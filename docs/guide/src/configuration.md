# `retake.toml` reference

Retake reads `retake.toml` from the current directory. To use another file, pass
`--config FILE` or set `RETAKE_CONFIG`.

Every key is optional, and an unknown key is an error. If the file doesn't load, the run
stops with exit code 2 before your command starts. The file has no version key.

The file's JSON Schema is
[`retake-toml.schema.json`](https://simdugas.github.io/retake/schema/retake-toml.schema.json).
See [Editor support](schemas.md#editor-support-for-retaketoml).

| Table | What it sets | Details |
|---|---|---|
| `[redact]` | Built-in redaction patterns on or off (`builtins`, `disable`) | [Redaction](redaction.md#retaketoml) |
| `[[redact.patterns]]` | Your own patterns: `name`, `regex`, `max_len` | [Redaction](redaction.md#retaketoml) |
| `[headers]` | Extra request and response headers to record (`request`, `response`) | [Redaction](redaction.md#retaketoml) |
| `[match]` | Arrays compared in any order (`unordered`) | [Normalization rules](normalization.md#match-in-retaketoml) |
| `[match.builtins]` | Built-in normalization rules on, off or re-scoped | [Normalization rules](normalization.md#built-ins) |
| `[[match.rules]]` | Your own normalization rules | [Normalization rules](normalization.md#match-in-retaketoml) |

A file using every table:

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

[match]
unordered = ["/metadata/tags"]       # raw paths of arrays compared in any order

[match.builtins]
iso-date  = true                     # turn an off-by-default built-in on
temp-path = false                    # or one off
uuid = { select = ["tool_results", "tool_call_args"] }   # or re-scope it

[[match.rules]]
name    = "prompt-date"
select  = "system"
pattern = '\d{4}-\d{2}-\d{2}'
replace = "DATE"                     # becomes <DATE_1>, <DATE_2>, ...
tests   = ["tests/agent/test_booking.py::*"]   # optional
```

## When changes take effect

Normalization rules run at replay time, so a change to `[match]` affects every existing
take the next time it is replayed.

A change to `[redact]` affects new recordings. `retake check` also scans committed takes
again with the current patterns.

The [CLI reference](cli.md) lists the command-line options and their environment
variables.
