#!/usr/bin/env bash
# Builds and tests the bridge mod into dist/bridge/frameport-bridge.jar, and what
# people need for mods that stage scenes into dist/mods. Needs JDK 25.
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
version=$(packaging/version.sh)
mkdir -p dist/bridge dist/mods
cp "bridge/mod/build/libs/frameport-bridge-$version.jar" dist/bridge/frameport-bridge.jar
cp "bridge/scene-api/build/libs/frameport-scene-api-$version.jar" \
    "bridge/scene-api/build/libs/frameport-scene-api-$version-sources.jar" \
    "bridge/example-scene/build/libs/frameport-example-scene-$version.jar" dist/mods/
