### Security

- A secret spelled with JSON escapes (`\u0067hp_…`, or `\/` for a slash) is now redacted.
  It was written to the take as it came in a streamed tool call's `partial_json`, in text
  deltas, in NDJSON and other bodies that are not one JSON document, and in JSON text
  inside a string; a client that decodes the JSON would see the real secret. JSON nested
  in JSON strings is read up to three levels of escaping deep. `retake check` finds such
  secrets in existing takes: revoke them and record the take again.
