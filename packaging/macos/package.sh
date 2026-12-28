#!/usr/bin/env bash
# Assembles Frameport.app from dist/bin and dist/share, and packs it as a disk
# image and as the zip that the updater downloads.
#
#   packaging/macos/package.sh [--release]
#
# Without --release the app gets an ad-hoc signature. Other computers ask
# before they open it the first time. --release signs and notarizes, and stops if anything is missing:
#   MACOS_CERTIFICATE           Developer ID Application, PKCS#12 in base64
#   MACOS_CERTIFICATE_PASSWORD
#   MACOS_NOTARY_KEY            App Store Connect API key, text of the .p8 file
#   MACOS_NOTARY_KEY_ID, MACOS_NOTARY_ISSUER
#   FRAMEPORT_MACOS_TEAM_ID     the team that the updater expects
set -euo pipefail

cd "$(dirname "$0")/../.."
release=false
[ "${1:-}" != --release ] || release=true
if $release; then
    for name in MACOS_CERTIFICATE MACOS_CERTIFICATE_PASSWORD MACOS_NOTARY_KEY \
        MACOS_NOTARY_KEY_ID MACOS_NOTARY_ISSUER FRAMEPORT_MACOS_TEAM_ID; do
        [ -n "${!name:-}" ] || { echo "$name is missing. Nothing was signed." >&2 && exit 1; }
    done
fi

version=$(dist/bin/frameport --version | awk '{print $2}')
app=dist/macos/Frameport.app
name=dist/packages/Frameport-$version-macos-arm64
rm -rf dist/macos "$name".*
mkdir -p "$app/Contents/MacOS" "$app/Contents/Helpers" dist/packages

cp dist/bin/frameport-desktop "$app/Contents/MacOS/Frameport"
# The app and the service know this place.
cp dist/bin/frameport "$app/Contents/Helpers/frameport"
cp -R dist/share "$app/Contents/Resources"
cp dist/icon/Frameport.icns "$app/Contents/Resources/"
# macOS accepts only numbers here. `frameport --version` has the full version.
sed "s/@SHORT_VERSION@/${version%%-*}/" packaging/macos/Info.plist >"$app/Contents/Info.plist"
xattr -cr "$app"

work=$(mktemp -d)
identity=-
timestamp=--timestamp=none
if $release; then
    keychain=$work/signing.keychain-db
    trap 'security delete-keychain "$keychain" 2>/dev/null || true; rm -rf "$work"' EXIT
    password=$(uuidgen)
    base64 -D <<<"$MACOS_CERTIFICATE" >"$work/certificate.p12"
    printf '%s\n' "$MACOS_NOTARY_KEY" >"$work/notary.p8"
    security create-keychain -p "$password" "$keychain"
    security set-keychain-settings -lut 7200 "$keychain"
    security unlock-keychain -p "$password" "$keychain"
    security import "$work/certificate.p12" -k "$keychain" -P "$MACOS_CERTIFICATE_PASSWORD" \
        -T /usr/bin/codesign >/dev/null
    security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" >/dev/null
    security list-keychains -d user -s "$keychain" login.keychain-db
    identity=$(security find-identity -v -p codesigning "$keychain" |
        awk -v team="($FRAMEPORT_MACOS_TEAM_ID)" '/Developer ID Application/ && index($0, team) {print $2; exit}')
    [ -n "$identity" ] || { echo "The certificate is not a Developer ID of the expected team." >&2 && exit 1; }
    timestamp=--timestamp
else
    trap 'rm -rf "$work"' EXIT
fi

sign() { codesign --force --sign "$identity" "$timestamp" "$@"; }
notarize() {
    local result
    result=$(xcrun notarytool submit "$1" --wait --timeout 60m --output-format json \
        --key "$work/notary.p8" --key-id "$MACOS_NOTARY_KEY_ID" --issuer "$MACOS_NOTARY_ISSUER")
    if [ "$(jq -r .status <<<"$result")" != Accepted ]; then
        echo "Apple did not accept $(basename "$1"):" >&2
        xcrun notarytool log "$(jq -r .id <<<"$result")" --key "$work/notary.p8" \
            --key-id "$MACOS_NOTARY_KEY_ID" --issuer "$MACOS_NOTARY_ISSUER" >&2
        return 1
    fi
}

# From the inside out: the signature of the app covers the helper's.
hardened=(--options runtime --entitlements packaging/macos/entitlements.plist)
sign "${hardened[@]}" --identifier dev.frameport.cli "$app/Contents/Helpers/frameport"
sign "${hardened[@]}" "$app"
if $release; then
    ditto -c -k --keepParent "$app" "$work/app.zip"
    notarize "$work/app.zip"
    xcrun stapler staple "$app"
fi
ditto -c -k --keepParent "$app" "$name.zip"

mkdir "$work/image"
ditto "$app" "$work/image/Frameport.app"
ln -s /Applications "$work/image/Applications"
cp dist/icon/Frameport.icns "$work/image/.VolumeIcon.icns"
hdiutil create -quiet -volname Frameport -srcfolder "$work/image" -fs HFS+ -format UDRW "$work/image.dmg"
# Finder only uses the icon of a disk with this attribute, which cannot be set
# before there is a disk.
mkdir "$work/disk"
hdiutil attach -quiet -nobrowse -mountpoint "$work/disk" "$work/image.dmg"
SetFile -a C "$work/disk"
hdiutil detach -quiet "$work/disk"
hdiutil convert -quiet "$work/image.dmg" -format ULFO -o "$name.dmg"
if $release; then
    sign "$name.dmg"
    notarize "$name.dmg"
    xcrun stapler staple "$name.dmg"
fi

if $release; then
    packaging/macos/verify.sh --release "$name.dmg"
else
    packaging/macos/verify.sh "$name.dmg"
fi
