### Added

- Files uploaded to OpenAI while recording are tracked like Anthropic files, and
  `retake reap` deletes them with your `OPENAI_API_KEY`, sending `OPENAI_ORG_ID` and
  `OPENAI_PROJECT_ID` when set. `retake reap --record-openai-url` sets where it sends
  them.
- `retake reap` deletes each provider's resources on its own: when one provider's key is
  missing, it still deletes the other's, reports what it couldn't delete and exits with
  code 1.
