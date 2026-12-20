#!/bin/sh
# Install a verified Rust executable. Never unpack files into shared bin directories.
set -eu
base=https://github.com/tipsy-kereru/mnemosyne/releases
version=${MNE_VERSION:-latest}
dir=${MNEMOSYNE_INSTALL_DIR:-"$HOME/.local/bin"}
force=${MNEMOSYNE_FORCE:-0}
fail() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }
while [ "$#" -gt 0 ]; do
    case $1 in
        --force|-f) force=1 ;;
        --version) [ "$#" -gt 1 ] || fail 'missing version'; shift; version=$1 ;;
        --help|-h) echo 'Usage: install.sh [--version 0.21.0] [--force] (MNEMOSYNE_INSTALL_DIR overrides ~/.local/bin)'; exit 0 ;;
        *) fail "unknown argument: $1" ;;
    esac
    shift
done
case $version in
    latest) url="$base/latest/download" ;;
    *) version=${version#v}; printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || fail 'expected X.Y.Z'; url="$base/download/v$version" ;;
esac
os=$(uname -s); arch=$(uname -m)
if [ "$os:$arch" = Darwin:x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" = 1 ]; then arch=arm64; fi
case $os:$arch in
    Linux:x86_64|Linux:amd64) asset=mnemosyne-linux-x86_64 ;;
    Darwin:arm64) asset=mnemosyne-darwin-arm64 ;;
    *) fail "unsupported platform: $os $arch (Windows: use install.ps1)" ;;
esac
fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl --disable --proto '=https' --proto-redir '=https' -fsSL -o "$2" "$1"
    else
        wget --https-only -q -O "$2" "$1"
    fi
}
bin=$dir/mnemosyne
[ ! -L "$bin" ] && [ ! -d "$bin" ] || fail "refusing link or directory: $bin"
[ ! -e "$bin" ] || [ "$force" = 1 ] || fail "refusing to overwrite $bin without --force"
mkdir -p "$dir"
tmp=$(mktemp -d "$dir/.mnemosyne.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
fetch "$url/SHA256SUMS.txt" "$tmp/sums"
fetch "$url/$asset" "$tmp/bin"
expected=$(awk -v name="$asset" '$2 == name || $2 == "./" name { print $1 }' "$tmp/sums")
[ ${#expected} -eq 64 ] || fail "missing or ambiguous checksum for $asset"
if command -v sha256sum >/dev/null 2>&1; then actual=$(sha256sum < "$tmp/bin"); else actual=$(shasum -a 256 < "$tmp/bin"); fi
[ "${actual%% *}" = "$expected" ] || fail "checksum mismatch for $asset"
chmod 755 "$tmp/bin"
if [ "$force" = 1 ]; then mv -f "$tmp/bin" "$bin"; else ln "$tmp/bin" "$bin"; fi
printf 'Installed %s. Run mnemosyne --help. For a new graph: mnemosyne graph init --db-path graph.db\n' "$bin"
if [ "$os" = Darwin ]; then echo 'Not notarized: see docs/BINARY_INSTALL.md for Gatekeeper guidance.'; fi
