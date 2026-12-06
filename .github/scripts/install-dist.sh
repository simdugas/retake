#!/usr/bin/env bash
# Installs cargo-dist from its GitHub release, checked against pinned SHA-256 sums, into
# ~/.cargo/bin. Keep DIST_VERSION equal to cargo-dist-version in dist-workspace.toml.
set -euo pipefail
DIST_VERSION=0.34.0
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) target=aarch64-apple-darwin
    sum=d1eec30e63eed23e5a5bd48fe96eae314799811bffca254ec1d2264638ba1890 ;;
  Darwin-x86_64) target=x86_64-apple-darwin
    sum=6aa89bb1e7c18f51ae8b148ce2fc6ab00ac46ed8173d4f2ed9afa12101218773 ;;
  Linux-aarch64) target=aarch64-unknown-linux-gnu
    sum=58efb33edf01342875bfd0c3ce2befa9d73075579ca1b3e5dd75b98c88f92e83 ;;
  Linux-x86_64) target=x86_64-unknown-linux-gnu
    sum=7fee44ff3ff71ed0064b32d4ec62fee6b58bd37c5887b12a86aedddc5af0c7b5 ;;
  *) echo "install-dist: unsupported runner $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac
tmp=$(mktemp -d)
archive="cargo-dist-$target.tar.xz"
curl --proto '=https' --tlsv1.2 -fsSL -o "$tmp/$archive" \
  "https://github.com/axodotdev/cargo-dist/releases/download/v$DIST_VERSION/$archive"
echo "$sum  $tmp/$archive" | shasum -a 256 -c -
tar -xJf "$tmp/$archive" -C "$tmp"
mkdir -p "$HOME/.cargo/bin"
install -m 755 "$tmp/cargo-dist-$target/dist" "$HOME/.cargo/bin/dist"
"$HOME/.cargo/bin/dist" --version
