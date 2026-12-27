#!/usr/bin/env bash
# Uses a frameport program like an agent on a new computer: install the skill,
# then render the documented example with the simulated renderer.
#
#   packaging/smoke.sh path/to/frameport
#
# Works in a temporary folder and leaves nothing behind. Needs jq.
set -euo pipefail

frameport=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
PATH=$(dirname "$frameport"):$PATH
export PATH
cd "$(dirname "$0")/.."
root=$PWD

work=$(mktemp -d)
native=$work
if command -v cygpath >/dev/null; then
    native=$(cygpath -w "$work")
    # jq for Windows ends lines with CR LF unless it is told not to.
    mkdir "$work/bin"
    printf '#!/bin/sh\nexec "%s" --binary "$@"\n' "$(command -v jq)" >"$work/bin/jq"
    chmod +x "$work/bin/jq"
    PATH=$work/bin:$PATH
fi
export FRAMEPORT_HOME=$native/home
clean_up() {
    "$frameport" service stop --now >/dev/null 2>&1 || true
    cd /
    # Windows keeps the files of the service busy until it has ended.
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        rm -rf "$work" 2>/dev/null && return
        sleep 1
    done
    echo "$work could not be removed." >&2
}
trap clean_up EXIT
cp -R examples "$work/project"
cd "$work/project"

frameport skills install --target both --scope project --json >installed.json
jq -e '.installations | length == 2 and all(.state == "current")' installed.json >/dev/null || {
    cat installed.json >&2
    exit 1
}
for agent in .agents .claude; do
    [ ! -d "$agent" ] || diff -r -x '.frameport-install.json' "$root/skills/frameport" "$agent/skills/frameport"
done

frameport settings set discovery false >/dev/null
# From here on the commands of examples/README.md.
frameport settings set simulated_renderer true >/dev/null
frameport profiles save profile.json >/dev/null
files=$(./render.sh shot.json ./renders)
[ "$(wc -l <<<"$files")" -eq 2 ]
while read -r file; do
    [ -s "$file" ] || { echo "$file was reported but is empty." >&2 && exit 1; }
done <<<"$files"
[ "$(./render.sh shot.json ./renders)" = "$files" ]
frameport service stop >/dev/null
echo "The skill was installed and the example was rendered."
