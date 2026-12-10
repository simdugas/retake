# Linked takes (2026-12-10)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| LT1 | Links at a name Retake reads | `retake check` reports a linked take, `.partial` or `_resource.take` as an `unreadable` error and exits 1; `retake ls` and `retake show` treat a linked take as unreadable. Skipping it hid a take that replay refuses | Accepted → ADR 0003 item 10 |
| LT2 | Linked directories | `check`, `ls` and `show` warn and do not search them. Not an error, since replay follows them; not searched, since a link can lead anywhere, or in a circle | Accepted → ADR 0003 item 10 |
| LT3 | Linked temporary copies of a `.partial` | `check` warns, as for any other leftover copy: Retake never reads one | Accepted → ADR 0003 item 10 |
