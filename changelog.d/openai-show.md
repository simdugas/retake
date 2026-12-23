### Added

- `retake show` shows OpenAI Chat Completions exchanges as conversations, as it does
  Anthropic's: the system prompt (from `system` and `developer` messages), the new turn,
  tool calls with their parsed arguments, tool results, refusals, the finish reason and
  token usage. Streams are assembled from their chunks, with tool-call fragments joined.
