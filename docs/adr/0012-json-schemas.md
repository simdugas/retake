# 0012. JSON Schemas

- Status: Accepted
- Date: 2026-12-05
- Deciders: project owner

## Context

ADR 0001 left a full JSON Schema for take files as a follow-up, and ADR 0011 versions the
take format with one integer. Retake's pitch is "any language": other tools (linters, viewers,
plugins, reimplementations) need a precise contract for takes, not just prose. `retake.toml`
and the `--json` output of `retake check` and `retake ls` (ADR 0010) are also read and
written by people and scripts.

## Decision

1. **The schemas are a contract, not only documentation.** `retake check` (ADR 0010 #6)
   validates every take against the schema for its format version, and other tools may rely
   on the schemas.

2. **Schemas are written by hand** (JSON Schema draft 2020-12), with descriptions for every
   record type and field, and **tested against the code**: Retake's test suite validates
   every take it writes, and every `retake.toml` and `--json` output its tests produce,
   against the schemas, so drift between code and schema fails CI.

3. **Schemas live in the repository under `schema/`**, one file per surface and version:

   | File | Describes |
   |---|---|
   | `schema/take-v1.schema.json` | One line (record) of a format-1 take |
   | `schema/retake-toml.schema.json` | `retake.toml` |
   | `schema/check-v1.schema.json` | `retake check --json` output, `"version": 1` |
   | `schema/ls-v1.schema.json` | `retake ls --json` output, `"version": 1` |

   Each has a stable `$id` URL. **Takes do not reference their schema** (no `$schema`
   field): the `format` field already identifies it, and ADR 0010 keeps take metadata to a
   minimum.

4. **The take schema accepts exactly what Retake accepts** (ADR 0011 #2): extra fields on
   known records are allowed, and an unknown record `type` is rejected. Validating every
   record Retake writes against the schema costs a copy of each record, so it runs only
   in debug builds (the test suite); constraints that matter for safety are checked in
   every build, when a record is written and when it is read. So far that is a
   `resource` record's `provider`, `kind` and `id`, which must not be empty: a take that
   breaks it is refused, and `retake reap` skips such a record.

5. **Rules a per-line schema cannot express are documented next to it** and enforced by
   `retake check`: the header is the first line and the footer the last; exchange numbers
   are unique and referenced consistently by `response`, `event`, `stream_end` and
   `dropped` records (a `response` follows its `request`; `dropped.exchange` and
   `retried_by` name exchanges that exist); blob references resolve (ADR 0009 #5).

6. **A format bump adds a new take schema** (`take-v2.schema.json`); the previous one stays
   for as long as Retake reads that format (ADR 0011 #3). The same applies to the `--json`
   output versions. `retake.toml` has a single schema that changes with the release rule in
   ADR 0011 #6–7.

7. **Editor support for `retake.toml`**: the guide (its JSON Schemas page) shows how to
   associate the schema (e.g. a Taplo directive or settings entry), so editors
   autocomplete and validate it.

## Alternatives considered

- **Documentation and editor support only.** Leaves other tools without a contract and lets
  the schema rot.
- **Generating schemas from Rust types (`schemars`).** Always matches the code, but the
  output is harder to read and describe; hand-written plus tests gives both.
- **Hand-written without tests.** Drifts from the code silently.
- **A `$schema` URL in every take.** Redundant with `format`, and more metadata in every
  committed file.
- **A schema stricter than Retake** (rejecting extra fields). Tools would disagree with
  Retake about which takes are valid.
- **A schema for takes only.** `retake.toml` and JSON output would lack editor support and
  a contract for scripts.

## Consequences

- Positive: takes are a documented, machine-checked format that other languages and tools
  can build on; `retake.toml` gets editor completion; CI catches schema drift.
- Negative: four schemas to maintain by hand; cross-line rules live in prose and code rather
  than in the schema.
- Follow-ups: none. The stable `$id` host is the documentation site on GitHub Pages
  (ADR 0013 #5), e.g. `https://simdugas.github.io/retake/schema/take-v1.schema.json`.
