#!/usr/bin/env bash
set -euo pipefail

config=$(realpath "${1:-.gitleaks.toml}")
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

fake_key_prefix=MIIEvQIBADANBgkqhkiG9w0BAQEFAASC
for _ in $(seq 20); do
  openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$dir/key.pem" 2>/dev/null
  if [[ $(sed -n 2p "$dir/key.pem") == "$fake_key_prefix"* ]]; then
    break
  fi
done
python3 - "$dir" <<'EOF'
import json, pathlib, sys
d = pathlib.Path(sys.argv[1])
key = (d / "key.pem").read_text()
(d / "key.json").write_text(json.dumps({"type": "service_account", "private_key": key}))
EOF

missed=0
for file in "$dir"/*.pem "$dir"/*.json; do
  if gitleaks dir --config "$config" --no-banner --log-level error "$file"; then
    echo "gitleaks did not report the generated key in $(basename "$file")" >&2
    missed=1
  fi
done
exit "$missed"
