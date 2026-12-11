# Linked takes when recording (2026-12-10)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| LG1 | Recording over a linked take | Refused before any request is sent, wherever the link leads. Item 10 already said that a linked take is not written, but recording replaced the link and lost the resources behind it. A warning alone would come after a paid recording | Accepted → ADR 0003 items 9 and 10 |
| LG2 | Recording over a take that cannot be read | One that cannot be opened is refused like a link. One that holds unreadable lines is replaced, with a warning that counts them: re-recording is how a damaged take is repaired, so a refusal would block the repair | Accepted → ADR 0003 item 9 |
