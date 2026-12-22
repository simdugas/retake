### Added

- Support for the OpenAI Chat Completions API. `retake record` and `retake replay` now set
  `OPENAI_BASE_URL` as well as `ANTHROPIC_BASE_URL`, so one take can hold calls to both.
  During replay, `OPENAI_API_KEY` gets a placeholder when it is unset.
- `--record-openai-url` (`RETAKE_RECORD_OPENAI_URL`) sets where `retake record` sends
  OpenAI requests. It takes the URL as the SDK does, ending in `/v1`, and defaults to your
  `OPENAI_BASE_URL`, else `https://api.openai.com/v1`.
- OpenAI errors are classified by their code or type. A `429` with `insufficient_quota`
  refuses the recording instead of being retried, and a stream that ends without
  `data: [DONE]` counts as cut off by the provider.
- Normalization selectors cover OpenAI requests, and `embedded-json` compares the JSON in
  OpenAI tool-call arguments regardless of key order and whitespace.
