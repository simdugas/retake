#!/bin/sh
# Asks Claude one question with curl, through the Messages API. Under `retake record`
# or `retake replay`, ANTHROPIC_BASE_URL points at Retake's local proxy; without Retake
# the request goes to the real API.
set -eu

base_url=${ANTHROPIC_BASE_URL:-https://api.anthropic.com}
model=${ANTHROPIC_MODEL:-claude-haiku-5-5}

response=$(curl --silent --show-error --fail-with-body "$base_url/v1/messages" \
  --header "x-api-key: ${ANTHROPIC_API_KEY:?set ANTHROPIC_API_KEY}" \
  --header "anthropic-version: 2023-06-01" \
  --header "content-type: application/json" \
  --data @- <<EOF
{
  "model": "$model",
  "max_tokens": 256,
  "messages": [
    {"role": "user", "content": "In one sentence: why do tests that call a live LLM API tend to be flaky?"}
  ]
}
EOF
) || { printf '%s\n' "${response:-}" >&2; exit 1; }

# Print the answer's text with jq if it is installed, else the whole JSON response.
if command -v jq >/dev/null 2>&1; then
  printf '%s\n' "$response" | jq -r '.content[] | select(.type == "text") | .text'
else
  printf '%s\n' "$response"
fi
