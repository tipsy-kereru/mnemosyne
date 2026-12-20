#!/usr/bin/env bash
# Render the installed program's actual commands, including nested subcommands.
set -euo pipefail
binary=${1:?expected binary path}
out=${2:?expected output directory}
mkdir -p "$out"
version=$("$binary" --version)
render() {
    local name=$1 child help
    shift
    help=$("$binary" "$@" --help)
    {
        printf '.TH "%s" "1" "" "%s"\n.SH NAME\n%s\n.SH USAGE\n.nf\n' "$name" "$version" "$name"
        printf '%s\n' "$help" | sed -e 's/\\/\\e/g' -e "s/^[.']/\\\\\&\&/"
        echo '.fi'
    } > "$out/$name.1"
    while read -r child; do
        render "$name-$child" "$@" "$child"
    done < <(printf '%s\n' "$help" | awk '/^Commands:/{active=1;next} /^[^ ]/{active=0} active && /^  [a-z0-9-]+ / && $1!="help" {print $1}')
}
render mnemosyne
