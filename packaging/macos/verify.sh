#!/usr/bin/env bash
# Checks a disk image the way a user gets it. Installs nothing.
#
#   packaging/macos/verify.sh [--release] FILE.dmg
#
# --release also asks macOS whether it trusts the signature and notarization.
set -euo pipefail

cd "$(dirname "$0")/../.."
release=false
if [ "$1" = --release ]; then
    release=true
    : "${FRAMEPORT_MACOS_TEAM_ID:?is missing}"
    shift
fi
image=$1
fail() { echo "$(basename "$image"): $1" >&2 && exit 1; }

mount=$(mktemp -d)
trap 'hdiutil detach -quiet "$mount" 2>/dev/null || true; rmdir "$mount"' EXIT
hdiutil attach -quiet -readonly -nobrowse -mountpoint "$mount" "$image"
app=$mount/Frameport.app
contents=$app/Contents

[ "$(readlink "$mount/Applications")" = /Applications ] || fail "the Applications link is missing"
[ -e "$mount/.VolumeIcon.icns" ] || fail "the icon of the disk is missing"
[[ $(GetFileInfo -a "$mount") = *C* ]] || fail "Finder does not use the icon of the disk"
for file in MacOS/Frameport Helpers/frameport; do
    [ -x "$contents/$file" ] || fail "$file is missing"
    [ "$(lipo -archs "$contents/$file")" = arm64 ] || fail "$file is not for Apple silicon only"
    # Anything else would be missing on another computer.
    if otool -L "$contents/$file" | tail -n +2 | grep -vE '^\s+(/usr/lib/|/System/Library/)'; then
        fail "$file needs a library that macOS does not have"
    fi
    grep -qE 'flags=.*runtime' <<<"$(codesign -d --verbose=2 "$contents/$file" 2>&1)" ||
        fail "$file has no hardened runtime"
done
for file in Frameport.icns LICENSE.txt THIRD-PARTY-NOTICES.txt docs/command-reference.md \
    schemas skill/frameport/SKILL.md; do
    [ -e "$contents/Resources/$file" ] || fail "$file is missing"
done
diff -r skills/frameport "$contents/Resources/skill/frameport" || fail "the skill is not the one in this commit"

plutil -lint -s "$contents/Info.plist"
version=$("$contents/Helpers/frameport" --version | awk '{print $2}')
[ "$(plutil -extract CFBundleShortVersionString raw "$contents/Info.plist")" = "${version%%-*}" ] ||
    fail "the app and the CLI have different versions"
[ "$(basename "$image")" = "Frameport-$version-macos-arm64.dmg" ] || fail "the file name has another version"

codesign --verify --deep --strict "$app"
if $release; then
    [ -e "$contents/Resources/frameport-bridge.jar" ] || fail "the bridge mod is missing"
    for signed in "$app" "$contents/Helpers/frameport" "$image"; do
        codesign --verify --strict "$signed"
        grep -qx "TeamIdentifier=$FRAMEPORT_MACOS_TEAM_ID" <<<"$(codesign -d --verbose=2 "$signed" 2>&1)" ||
            fail "$(basename "$signed") is signed by another team"
        [ "$signed" = "$contents/Helpers/frameport" ] || xcrun stapler validate -q "$signed"
    done
    spctl --assess --type execute "$app"
    spctl --assess --type open --context context:primary-signature "$image"
fi
cargo xtask privacy-check "$contents/MacOS/Frameport" "$contents/Helpers/frameport"
echo "$(basename "$image") is complete."
