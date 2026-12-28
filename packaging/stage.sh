#!/usr/bin/env bash
# Collects the files that both installers carry next to the binaries, in
# dist/share, and draws the icons in dist/icon.
#
#   packaging/stage.sh [--release]
#
# Needs cargo-about. The bridge mod comes from FRAMEPORT_BRIDGE_JAR, because it
# can only be built with a copy of Flashback. --release does not work without it.
set -euo pipefail

cd "$(dirname "$0")/.."
out=dist/share
rm -rf "$out"
mkdir -p "$out/docs" "$out/skill"

cp LICENSE "$out/LICENSE.txt"
cp docs/command-reference.md "$out/docs/"
cp -R schemas "$out/schemas"
cp -R skills/frameport "$out/skill/frameport"
cargo about generate --locked --fail --config packaging/about.toml --workspace \
    --output-file "$out/THIRD-PARTY-NOTICES.txt" packaging/about.hbs

if [ -n "${FRAMEPORT_BRIDGE_JAR:-}" ]; then
    # The service looks for exactly this name.
    cp "$FRAMEPORT_BRIDGE_JAR" "$out/frameport-bridge.jar"
elif [ "${1:-}" = --release ]; then
    echo "FRAMEPORT_BRIDGE_JAR is not set. A release needs the bridge mod." >&2
    exit 1
else
    echo "Without the bridge mod. This package cannot render with Flashback."
fi
cargo run --quiet --locked --manifest-path packaging/tool/Cargo.toml -- \
    icon apps/desktop/assets/app-icon.svg packaging/windows/wizard.svg dist/icon
find "$out" -name .DS_Store -delete
