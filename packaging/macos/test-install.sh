#!/usr/bin/env bash
# Installs, uses and removes Frameport on a clean computer. For CI only: it
# writes to /Applications.
#
#   packaging/macos/test-install.sh [--release] FILE.dmg
set -euo pipefail

[ -n "${CI:-}" ] || { echo "This test installs software. Run it in CI." >&2 && exit 1; }
cd "$(dirname "$0")/../.."
image=${!#}
installed=/Applications/Frameport.app
if [ -e "$installed" ]; then
    echo "Frameport is already installed." >&2
    exit 1
fi

packaging/macos/verify.sh "$@"
if [ "$1" = --release ]; then
    # A browser marks downloads. Gatekeeper only looks at files with the mark.
    xattr -w com.apple.quarantine "0181;$(printf '%x' "$(date +%s)");Safari;$(uuidgen)" "$image"
fi
mount=$(mktemp -d)
hdiutil attach -quiet -readonly -nobrowse -mountpoint "$mount" "$image"
ditto "$mount/Frameport.app" "$installed"
hdiutil detach -quiet "$mount"

packaging/smoke.sh "$installed/Contents/Helpers/frameport"

# Synthetic data only, so that it needs no service and saves nothing.
"$installed/Contents/MacOS/Frameport" --demo --background &
app=$!
sleep 10
kill -0 "$app" || { echo "The app ended by itself." >&2 && exit 1; }
kill "$app"
rm -rf "$installed"
echo "Installation, use and removal work."
