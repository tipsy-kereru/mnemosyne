#!/bin/sh
# Preserve the repository's curl | sh URL, using the installer from the chosen release.
set -eu
version=${MNE_VERSION:-latest}
force=${MNEMOSYNE_FORCE:-0}
while [ "$#" -gt 0 ]; do
    case $1 in
        --version) shift; version=${1:?expected X.Y.Z} ;;
        --force|-f) force=1 ;;
        --help|-h) echo 'Usage: install.sh [--version 0.21.0] [--force]'; exit 0 ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
    shift
done
case $version in
    latest) release=latest/download ;;
    *) version=${version#v}; printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || exit 2; release=download/v$version ;;
esac
installer=$(mktemp)
trap 'rm -f "$installer"' EXIT
curl --disable --proto '=https' --proto-redir '=https' -fsSL -o "$installer" "https://github.com/tipsy-kereru/mnemosyne/releases/$release/install.sh"
MNE_VERSION=$version MNEMOSYNE_FORCE=$force sh "$installer"
