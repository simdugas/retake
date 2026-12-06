#!/usr/bin/env bash
# Regenerates src/cli.md from the `retake` binary's own help text.
# Usage: docs/guide/cli-reference.sh [path/to/retake]   (default: target/debug/retake)
# CI runs it after `cargo build` and fails if src/cli.md changes.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
bin=${1:-$here/../../target/debug/retake}
# An empty environment, so no RETAKE_* value shows up as an `[env: ...]` default.
help() { env -i "$bin" "$@"; }
commands=$(help --help | awk '/^Commands:/{on=1; next} on && /^  [a-z]/{print $1} on && /^$/{exit}' | grep -vx help)
{
  echo "# CLI reference"
  echo
  echo "Generated from \`retake --help\` by \`docs/guide/cli-reference.sh\`; do not edit by hand."
  echo "Every option can also be set by the environment variable shown with it."
  echo
  echo '```text'
  help --help
  echo '```'
  for c in $commands; do
    echo
    echo "## \`retake $c\`"
    echo
    echo '```text'
    help "$c" --help
    echo '```'
  done
} > "$here/src/cli.md"
