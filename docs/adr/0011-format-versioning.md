# 0011. Format versioning

- Status: Accepted
- Date: 2026-12-05
- Deciders: project owner

## Context

Every take's header carries `"format": 1`, and decision S2-4 kept it at 1 until the first
release, with a policy to be decided before v0.1. Once v0.1 is published, takes are committed
to other people's repositories and read by whatever Retake version their teammates and CI
run, so the format number becomes a promise. The control protocol already has its own rule
(ADR 0006: the proxy supports the current and previous version). `retake.toml` and the
`--json` output of `retake check` and `retake ls` (ADR 0010) are also read by people and
scripts across versions.

## Decision

### The take format number

1. **The format version is a single integer, raised only for breaking changes**: changes an
   older Retake would misread. Additive changes that readers can safely ignore (a new
   optional field) do not raise it. The format version is independent of the Retake version
   (`retake_version` in the header, ADR 0010). A new `provider` value is additive too: takes
   without it are unchanged, and an older Retake refuses a take that uses it, since it
   cannot serve that provider (decision log row OA11).
2. **Unknown fields are ignored; unknown record types are refused.** A record type can change
   which exchanges are replayed (as `dropped` does), so ignoring one could misreplay
   silently. An unknown record type refuses the take (exit 2), naming the type and asking
   the user to upgrade Retake. Adding a record type therefore always raises the format
   version.

### Reading other formats

3. **Retake reads the current and the previous format.** A take in the previous format is
   read with a warning. **`retake upgrade [--takes-dir DIR]`** rewrites older takes to the
   current format, changing their bytes but not their meaning; formats older than the
   previous one must be upgraded with a Retake release that still reads them.
4. **A take in a newer format is refused** (exit 2) with a message naming both versions and
   what to do, e.g. "recorded with format 3 by Retake 0.6.0; this is Retake 0.5.2, which
   reads formats 1–2; upgrade Retake".
5. **Retake always writes the current format.** Re-recording a take upgrades it.

### When the format may change

6. **Before 1.0, any minor Retake release may raise the format version**, provided it reads
   the previous format and ships `retake upgrade` for it. **From 1.0, only major releases
   may.** Patch releases never change the format.

### Other versioned surfaces

7. **`retake.toml` has no version key.** Unknown keys are already an error. Breaking changes
   follow item 6's release rule and come with error messages that say what replaces what.
8. **The `--json` output of `retake check` and `retake ls` carries `"version": 1`** and
   follows item 1: only breaking changes raise it. Within one version of a JSON contract
   (`check-v1`, `ls-v1`, and any later one), new enum values and new optional fields are
   compatible additions; consumers must ignore values and fields they do not know.
   Removing or renaming a field or a value needs a new version.
9. **The control protocol keeps its own versioning** (ADR 0006 #4–#6).

## Alternatives considered

- **`major.minor` format versions.** The minor number would carry no action, since readers
  ignore additive changes anyway.
- **Tying the format to the Retake version.** Every release would look like a format change.
- **Ignoring unknown record types.** Silent misreplay, e.g. of a `dropped` exchange.
- **Refusing unknown fields.** Every new optional field would be a breaking change.
- **Reading every older format forever.** Old readers accumulate indefinitely.
- **Reading only the current format.** Forces `retake upgrade` immediately after every bump,
  with no release cycle to adapt.
- **Best-effort reading of newer formats.** Unpredictable; a clear refusal tells people what
  to do.
- **Format changes only in major releases, starting now.** Too rigid while early users are
  still finding gaps.
- **A version key in `retake.toml`.** Gets copied around without being read; strict key
  checking already catches mistakes.

## Consequences

- Positive: a clear promise for committed takes; older takes keep working for a full release
  cycle; mismatches fail with actionable messages; scripts can rely on the JSON output.
- Negative: every new record type is a format bump; `retake upgrade` must be written and
  tested with each bump; takes more than one format behind need an intermediate Retake
  release to upgrade.
- Follow-ups: the JSON Schema for take files, versioned with the format (one schema per
  format version).
