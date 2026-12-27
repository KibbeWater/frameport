#!/usr/bin/env bash
# Turns verified packages into the exact set of files on a GitHub release.
#
#   packaging/collect.sh SBOM.json
#
# Reads dist/packages. Writes dist/release and dist/notes.md. Files that start
# with a digest are for the updater, see docs/updates.md.
set -euo pipefail

cd "$(dirname "$0")/.."
version=$(packaging/version.sh)
dmg=Frameport-$version-macos-arm64.dmg
zip=Frameport-$version-macos-arm64.zip
setup=Frameport-$version-windows-x64-setup.exe
out=dist/release
rm -rf "$out"
mkdir -p "$out"

digest() { sha256sum "$1" | cut -d ' ' -f 1; }
cp "dist/packages/$dmg" "dist/packages/$setup" "$out/"
for payload in "$zip" "$setup"; do
    cp "dist/packages/$payload" "$out/$(digest "dist/packages/$payload").$payload"
done
cp "$1" "$out/frameport-$version-sbom.cdx.json"
git archive --format=zip --prefix=frameport/ -o "$out/frameport-skill-$version.zip" HEAD:skills/frameport
(cd "$out" && sha256sum -- * >../SHA256SUMS && mv ../SHA256SUMS .)

{
    if [ -s "packaging/notes/$version.md" ]; then cat "packaging/notes/$version.md"; fi
    cat <<END

## Downloads

| System | File |
| --- | --- |
| macOS 13 or newer, Apple silicon | \`$dmg\` |
| Windows 10 (1809) or newer, x64 | \`$setup\` |
| Agent skill only | \`frameport-skill-$version.zip\` |

The files that start with a long number are for automatic updates. \`SHA256SUMS\` has the checksum of each file. To see that this repository built a file:

\`\`\`sh
gh attestation verify FILE --repo ${GITHUB_REPOSITORY:-KibbeWater/frameport}
\`\`\`
END
} >dist/notes.md
