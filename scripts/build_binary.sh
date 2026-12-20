#!/usr/bin/env bash
# Produce the same single executable on Linux, macOS and Windows (Git Bash).
set -euo pipefail
cd "$(dirname "$0")/.."
profile=release
flags=(--release)
case "${1:-}" in
  --check) rustc --version; cargo --version; exit ;;
  --debug) profile=debug; flags=() ;;
  '') ;;
  *) echo 'usage: scripts/build_binary.sh [--check|--debug]' >&2; exit 2 ;;
esac
suffix=''
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) suffix=.exe ;; esac
target=${CARGO_TARGET_DIR:-mnemosyne-core/target}
cargo build --locked --manifest-path mnemosyne-core/Cargo.toml --bin mnemosyne --target-dir "$target" "${flags[@]}"
mkdir -p build
cp "$target/$profile/mnemosyne$suffix" "build/mnemosyne$suffix"
"build/mnemosyne$suffix" --version
