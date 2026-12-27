#!/usr/bin/env bash
# Creates the keys of the update feed and its first root, once for the project.
#
#   packaging/new-root.sh DIR
#
# DIR must not exist and belongs on an encrypted disk outside the repository.
set -euo pipefail

[ $# -eq 1 ] || { echo "Usage: packaging/new-root.sh DIR" >&2 && exit 1; }
mkdir -p "$(dirname "$1")"
dir=$(cd "$(dirname "$1")" && pwd -P)/$(basename "$1")
cd "$(dirname "$0")/.."
public=packaging/updates/root.json
[ ! -e "$public" ] || { echo "$public exists. Installed copies trust it, so only renew it. See docs/releasing.md" >&2 && exit 1; }
case "$dir/" in
    "$(pwd -P)"/*) echo "Choose a folder outside the repository." >&2 && exit 1 ;;
esac

cargo run --quiet --locked --manifest-path packaging/tool/Cargo.toml -- feed new-keys "$dir"
mkdir -p "$(dirname "$public")"
install -m 644 "$dir/root.json" "$public"
echo "Commit $public. Keep the three root keys offline and apart."
