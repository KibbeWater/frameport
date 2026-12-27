#!/usr/bin/env bash
# Creates the keys of the update feed and its first root, once for the project.
#
#   packaging/new-root.sh DIR
#
# DIR must not exist and belongs on an encrypted disk outside the repository.
# Needs OpenSSL 3 and tuftool 0.17.
set -euo pipefail

dir=$1
root=$(cd "$(dirname "$0")/.." && pwd)
public=$root/packaging/updates/root.json
[ ! -e "$public" ] || { echo "packaging/updates/root.json exists. Installed copies trust it, so change it with tuftool." >&2 && exit 1; }
umask 077
mkdir "$dir"
case "$(cd "$dir" && pwd -P)/" in
    "$(cd "$root" && pwd -P)"/*) rmdir "$dir" && echo "Choose a folder outside the repository." >&2 && exit 1 ;;
esac

for name in root-1 root-2 root-3 targets online; do
    openssl genpkey -algorithm ed25519 -outform DER -out "$dir/$name.key"
done
json=$dir/root.json
tuftool root init "$json"
tuftool root expire "$json" "in 365 days"
for pair in root:root-1 root:root-2 root:root-3 targets:targets snapshot:online timestamp:online; do
    tuftool root add-key "$json" --key "$dir/${pair#*:}.key" --role "${pair%:*}" >/dev/null
    tuftool root set-threshold "$json" "${pair%:*}" 1
done
# One lost or stolen root key is not the end.
tuftool root set-threshold "$json" root 2
tuftool root sign "$json" --key "$dir/root-1.key" --key "$dir/root-2.key"
mkdir -p "$(dirname "$public")"
install -m 644 "$json" "$public"
echo "Commit packaging/updates/root.json. Keep the three root keys offline and apart."
