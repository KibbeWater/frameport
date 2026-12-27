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
wait "$app" || true

# The app has to find and start its service by itself.
FRAMEPORT_HOME=$(mktemp -d)
export FRAMEPORT_HOME
"$installed/Contents/MacOS/Frameport" --background &
app=$!
for _ in $(seq 30); do
    "$installed/Contents/Helpers/frameport" service status --json >status.json 2>/dev/null || true
    if jq -e .running status.json >/dev/null 2>&1; then break; fi
    sleep 1
done
jq -e .running status.json >/dev/null || { echo "The app did not start its service." >&2 && exit 1; }
rm status.json
kill "$app"
"$installed/Contents/Helpers/frameport" service stop --now >/dev/null
rm -rf "$installed" "$FRAMEPORT_HOME"
echo "Installation, use and removal work."
