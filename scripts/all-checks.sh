#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

cargo fmt --all --check

python3 - <<'PY'
import os
from pathlib import Path
import subprocess
import sys

# Include new local files so CI and pre-commit runs use the same limits.
files = subprocess.check_output(["git", "ls-files", "-coz", "--exclude-standard"])
production = 0
errors = []
for name in files.split(b"\0"):
    path = Path(os.fsdecode(name))
    if not name or path.is_symlink() or not path.is_file():
        continue
    if path == Path("Cargo.lock") or path.match("protocol/*.xml"):
        continue  # Generated lockfile and upstream Wayland specifications.
    data = path.read_bytes()
    if b"\0" in data:
        continue
    lines = data.splitlines()
    if len(lines) > 1000:
        errors.append(f"{path}: {len(lines)} physical lines (limit 1,000)")
    if path.parts[0] == "src" and path.suffix == ".rs":
        production += sum(bool(line.strip()) and not line.lstrip().startswith(b"//") for line in lines)

print(f"Production Rust: {production:,} lines (target 6,000; hard cap 10,000)")
if production > 10000:
    errors.append("Production Rust exceeds the 10,000-line hard cap")
if errors:
    sys.exit("\n".join(errors))
PY

cargo clippy --locked --all-targets -- -D warnings
cargo run --locked --quiet -- config check --config examples/config.toml
cargo test --locked
