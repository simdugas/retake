"""Checks that Retake, retake-cli and pytest-retake carry one version (ADR 0013 item 3).

retake-cli takes its version from Cargo.toml (maturin); pytest-retake states its own and
pins retake-cli to it. With a tag argument (`v0.1.0`), also checks the tag names that
version and that CHANGELOG.md has a section for it.
"""

import re
import sys
import tomllib
from pathlib import Path

root = Path(__file__).resolve().parents[2]
crate = tomllib.loads((root / "Cargo.toml").read_text())["package"]["version"]
plugin = tomllib.loads((root / "python/pytest-retake/pyproject.toml").read_text())["project"]
cli = tomllib.loads((root / "python/retake-cli/pyproject.toml").read_text())["project"]
errors = []
if plugin["version"] != crate:
    errors.append(f"pytest-retake is {plugin['version']}, the crate is {crate}")
if f"retake-cli=={crate}" not in plugin["dependencies"]:
    errors.append(f"pytest-retake must depend on retake-cli=={crate}: {plugin['dependencies']}")
if "version" in cli or "version" not in cli.get("dynamic", []):
    errors.append("retake-cli must take its version from Cargo.toml (dynamic = ['version'])")
if len(sys.argv) > 1:
    tag = sys.argv[1]
    if tag != f"v{crate}":
        errors.append(f"tag {tag} does not match the crate version {crate} (expected v{crate})")
    changelog = (root / "CHANGELOG.md").read_text()
    if not re.search(rf"^## \[{re.escape(crate)}\]", changelog, re.M):
        errors.append(f"CHANGELOG.md has no '## [{crate}]' section for the release notes")
for e in errors:
    print(f"error: {e}", file=sys.stderr)
if errors:
    sys.exit(1)
print(f"versions agree: {crate}")
