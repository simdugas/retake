# Introduction

Retake records real LLM API exchanges into "take" files and replays them
deterministically in tests, for any language or SDK.

Tests that call a live LLM are flaky, slow and cost money on every run. Retake records
your test's API calls once, then replays them, with no API key, no internet access and the
same answers every time.

## Status

Here is a list of currently supported LLMs:

- Anthropic Messages API
- OpenAI Chat Completions API. Servers that speak the same protocol may work through
  `--record-openai-url`, but are not tested. The Responses API is not supported yet:
  Retake records and replays its requests, but `retake show` does not print them as a
  conversation, and most normalization selectors do not cover them.

## Prior art

The closest existing tool is `rig-cassette`, part of the
[Rig](https://github.com/0xPlaygrounds/rig) project. It is a Rust library for recording
and replaying LLM exchanges in Rig's own test suite. Retake differs in that it wraps any
test command and works with any language's SDK through a local proxy, and it matches
requests by content and reports mismatches as readable diffs.
