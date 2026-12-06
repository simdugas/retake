#!/usr/bin/env bash
# Builds the guide into docs/guide/book/ and copies the JSON Schemas to book/schema/, the
# path their `$id`s name (https://simdugas.github.io/retake/schema/...). Deploys nothing;
# .github/workflows/pages.yml deploys the result.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
mdbook build "$here"
mkdir -p "$here/book/schema"
cp "$here"/../../schema/*.schema.json "$here/book/schema/"
