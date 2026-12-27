#!/usr/bin/env bash
# Builds and tests the bridge mod into dist/bridge/frameport-bridge.jar.
# Needs JDK 25.
set -euo pipefail

cd "$(dirname "$0")/.."
# shellcheck source=packaging/release.env
. packaging/release.env
grep -qx "flashback_version=$(sed -E 's/.*Flashback-([0-9.]+)-for.*/\1/' <<<"$FLASHBACK_URL")" \
    bridge/gradle.properties || { echo "release.env names another version of Flashback." >&2 && exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl --fail --silent --show-error --location --proto '=https' --retry 5 -o "$work/flashback.jar" "$FLASHBACK_URL"
echo "$FLASHBACK_SHA512  $work/flashback.jar" >"$work/sum"
sha512sum --check "$work/sum" >/dev/null
(cd bridge && FRAMEPORT_FLASHBACK_JAR=$work/flashback.jar ./gradlew --no-daemon --no-configuration-cache build)
mkdir -p dist/bridge
cp "bridge/mod/build/libs/frameport-bridge-$(packaging/version.sh).jar" dist/bridge/frameport-bridge.jar
