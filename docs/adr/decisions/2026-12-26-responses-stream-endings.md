# Responses API stream endings (2026-12-26)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| RSE1 | How a stream shows it is finished | Known per endpoint, not per provider; narrows OA6. `/v1/chat/completions` and `/v1/completions` end with `data: [DONE]`. `/v1/responses` and the paths below it end with a `response.completed`, `response.incomplete` or `response.failed` event, and never send `[DONE]`: requiring it refused every streamed Responses recording, also in suites that only meant to record another provider, since Retake sets `OPENAI_BASE_URL` on every run (OA4). Any other OpenAI path has no known ending, so only a broken connection counts as cut off, as for Anthropic. Not checking Responses streams at all was not chosen: an interrupted response would be recorded as a good one | Accepted → ADR 0003 item 4, ADR 0004 item 5 |
| RSE2 | Errors in Responses streams | `response.failed` (its `response.error`) and the `error` event (its own `code`) are error events, classified with OpenAI's table (OA7); an error with no `type` is named by its `code`. Codes the table does not list are transient | Accepted → ADR 0003 item 4 |
| RSE3 | Scope | Only what recording needs in order not to refuse or wrongly keep these streams. Match regions, `retake show`, stored responses and `previous_response_id` stay with the Responses API's own round (OA1) | Accepted |
