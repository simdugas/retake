# Decision rounds

The decision log's rounds since ADR 0016, one file each
([ADR 0016](../0016-merging-pull-requests.md) item 6); the earlier ones are in
[decision-log.md](../decision-log.md). This directory is the index: its files are named
`YYYY-MM-DD-<slug>.md`, so they list in date order. Do not add an index here.

A new round is a new file with the same shape as a section of the log:

```markdown
# <Topic> — Round 1 (YYYY-MM-DD)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| XY1 | ... | ... | Accepted → ADR NNNN item N |
```

Give its rows a prefix that no earlier round uses (search `docs/adr/`), so a citation of
a row names one row. `tests/adr_citations.rs` checks that every such
citation in the code and the ADRs finds its row.
