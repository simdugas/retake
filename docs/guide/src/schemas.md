# JSON Schemas

Retake's file formats and JSON output are described by JSON Schemas, written by hand in
draft 2020-12, in
[`schema/`](https://github.com/simdugas/retake/blob/main/schema/README.md):

| File | Describes |
|---|---|
| [`take-v1.schema.json`](https://simdugas.github.io/retake/schema/take-v1.schema.json) | One line, or record, of a format-1 take |
| [`retake-toml.schema.json`](https://simdugas.github.io/retake/schema/retake-toml.schema.json) | `retake.toml` |
| [`check-v1.schema.json`](https://simdugas.github.io/retake/schema/check-v1.schema.json) | `retake check --json` output |
| [`ls-v1.schema.json`](https://simdugas.github.io/retake/schema/ls-v1.schema.json) | `retake ls --json` output |

The schemas are a contract. `retake check` validates every take against the schema of its
format. Retake's test suite checks every take, `retake.toml` and `--json` output that
Retake produces against them.

A take doesn't name its schema. The `format` in its header says which schema applies.

Each schema's `$id` is its URL on this site,
`https://simdugas.github.io/retake/schema/<file name>`. Building the guide copies the
schemas there. The site is deployed from each release, so it serves the schemas of the
latest release. The repository's `schema/` directory has the schemas of every other
version.

## Editor support for `retake.toml`

Editors that use [Taplo](https://taplo.tamasfe.dev/), such as VS Code with the Even
Better TOML extension, can check and complete `retake.toml` with the schema. You can set
this up in two ways.

Put a directive on the first line of `retake.toml`:

```text
#:schema https://simdugas.github.io/retake/schema/retake-toml.schema.json
```

Or name the schema in a `.taplo.toml` at the root of your project:

```text
[[rule]]
include = ["retake.toml"]

[rule.schema]
path = "https://simdugas.github.io/retake/schema/retake-toml.schema.json"
```

The site serves the schema of the latest release. To match the Retake version you run,
use a local copy of the schema instead, such as `path = "./retake-toml.schema.json"`.
