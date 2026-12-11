# Escaped secrets (2026-12-10)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| EE1 | Secrets spelled with JSON escapes | Found by scanning the text with its escapes decoded, besides the existing scans, which stay. The whole escape sequences are redacted. A client that decodes the JSON sees the secret, so leaving it broke the guarantee | Accepted → ADR 0005 item 5 |
| EE2 | Nested JSON | Escapes are decoded up to three times: raw JSON, JSON text in one of its strings, and JSON text in a string of that. A text is decoded again only while it still holds escapes, so ordinary text pays nothing. Deeper is a stated limit | Accepted → ADR 0005 item 5 |
| EE3 | Window size | Measured in decoded bytes, not enlarged. A window for the longest escaped match would hold back every stream six times as long or more, whether or not it holds escapes | Accepted → ADR 0005 item 6 |
| EE4 | Placeholder of an escaped secret | The same as the plain one's, in recording and in matching: values are compared decoded | Accepted → ADR 0005 item 7 |
