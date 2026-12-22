# How it works

Retake saves your command's LLM API calls in `*.take` files, with secrets removed, and
replays them later.

1. `retake record -- <cmd>` runs your command through a local HTTP proxy, which uses your
   API key and saves requests and responses.

2. `retake replay -- <cmd>` runs it through the same proxy, which answers from the take
   and never contacts the LLM API. No API key is needed.

Your script, binary, or test runner must support the `ANTHROPIC_BASE_URL` or
`OPENAI_BASE_URL` environment variable. This is how your requests get redirected to the
proxy. Retake sets both on every run, so one take can hold calls to both providers.

When recording, Retake sends each provider's requests to its `--record-anthropic-url` or
`--record-openai-url`, else to the `ANTHROPIC_BASE_URL` or `OPENAI_BASE_URL` it was
started with, else to the provider's own API. An OpenAI URL is given as the SDK takes it,
ending in `/v1`. When replaying with no API key set, Retake gives your command a
placeholder `ANTHROPIC_API_KEY` and `OPENAI_API_KEY`, so SDKs that need a key still
start.

## Key features

- **Request matching**: an algorithm matches requests by content (method, path, query,
  relevant headers, and JSON body) with [normalization rules](normalization.md).
- **Replay speed**: `--pacing` sets how fast streamed responses are replayed. `instant` is
  the default, `realtime` replays at recorded speed, or a speedup factor.
- **Redaction**: API keys, authentication headers, and cookies are never stored. Secrets
  in request and response bodies are replaced by placeholders. See
  [Redaction](redaction.md) to add your own patterns.
- **Pytest plugin**: the `pytest-retake` plugin gives each test its own take. Requests
  made outside a test, such as in session fixtures, are stored in `_session.take`. See
  [Session IDs and dependent takes](session-dependents.md).
- **Exit code**: Retake exits with your command's exit code, or with a non-zero exit code
  if Retake's part of the run failed.
