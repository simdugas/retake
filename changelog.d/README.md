# Changelog fragments

Each user-visible change adds one file here instead of editing `CHANGELOG.md`, so pull
requests do not conflict over its `[Unreleased]` section
([ADR 0016](../docs/adr/0016-merging-pull-requests.md) item 5). Name it
`<short-slug>.md` (lowercase letters, digits and hyphens) after the change. It holds one
Keep a Changelog section heading (`Added`, `Changed`, `Deprecated`, `Removed`, `Fixed` or
`Security`), a blank line, and the entry, as it will read in the changelog:

```markdown
### Fixed

- `retake check` no longer warns about ...
```

A change that belongs in two sections uses two fragments. CI checks the fragments
(`python3 .github/scripts/changelog.py check`). When a release is prepared,
`python3 .github/scripts/changelog.py assemble` moves them into `CHANGELOG.md` and deletes
them; a release tag with fragments left fails (see "Releasing" in
[CONTRIBUTING.md](../CONTRIBUTING.md)).
