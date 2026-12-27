#!/usr/bin/env bash
# Prints the version of this source. With a tag, checks that it may be released:
#
#   packaging/version.sh [v1.2.3]
set -euo pipefail

cd "$(dirname "$0")/.."
fail() { echo "$1" >&2 && exit 1; }

version=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
# SemVer without build metadata, which would make two releases compare equal.
number='(0|[1-9][0-9]*)'
word='(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)'
[[ $version =~ ^$number\.$number\.$number(-$word(\.$word)*)?$ ]] || fail "'$version' is not a release version."

grep -qx "version=$version" bridge/gradle.properties || fail "The bridge mod has another version."
grep -qx "version = \"$version\"" python/pyproject.toml || fail "The Python client has another version."
if [ $# -gt 0 ]; then
    [ "$1" = "v$version" ] || fail "The tag is $1, but the source is version $version."
    [ -s "packaging/notes/$version.md" ] || fail "packaging/notes/$version.md is missing."
fi
echo "$version"
