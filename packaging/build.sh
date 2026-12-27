#!/usr/bin/env bash
# Builds the release binaries into dist/bin, on macOS or Windows (Git Bash).
#
#   packaging/build.sh [--release]
#
# --release refuses to build without everything the updater needs to know.
#
# The result must not reveal where it was built, so every local path is
# replaced, and the script fails if one is left.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
out=dist/bin

# Compiled into the updater. See docs/updates.md.
set -a
# shellcheck source=packaging/release.env
. packaging/release.env
set +a
# Without a root the updater stays off.
[ -f "$FRAMEPORT_UPDATE_ROOT" ] || unset FRAMEPORT_UPDATE_ROOT
[ "${1:-}" != --release ] || : "${FRAMEPORT_UPDATE_ROOT:?is missing. See docs/releasing.md}"

if [ "$(uname -s)" = Darwin ]; then
    signing=$FRAMEPORT_MACOS_SIGNING publisher=FRAMEPORT_MACOS_TEAM_ID
else
    signing=$FRAMEPORT_WINDOWS_SIGNING publisher=FRAMEPORT_WINDOWS_PUBLISHER
fi
case $signing in
    on)
        [ "${1:-}" != --release ] || [ -n "${!publisher:-}" ] ||
            { echo "$publisher is missing. See docs/releasing.md" >&2 && exit 1; }
        export FRAMEPORT_PLATFORM_SIGNING=on
        ;;
    off)
        # The updater then relies on the update keys alone, and the app says so.
        unset "$publisher"
        export FRAMEPORT_PLATFORM_SIGNING=off
        ;;
    *) echo "Signing has to be on or off in packaging/release.env." >&2 && exit 1 ;;
esac

# On Windows a path also has an old short form, such as C:\Users\SOMEON~1.
short() { if command -v cygpath >/dev/null; then cygpath -d "$1"; else printf '%s\n' "$1"; fi; }
native() { if command -v cygpath >/dev/null; then cygpath -w "$1"; else printf '%s\n' "$1"; fi; }

target=${CARGO_TARGET_DIR:-$root/target}
case $target in /* | ?:*) ;; *) target=$root/$target ;; esac
home=$(native "$HOME")
cargo_home=$(native "${CARGO_HOME:-$HOME/.cargo}")
sysroot=$(rustc --print sysroot)
# The last match wins, so the most general path comes first.
flags=(
    "--remap-path-prefix=$home=/home"
    "--remap-path-prefix=$cargo_home=/cargo"
    "--remap-path-prefix=$sysroot=/rust"
    "--remap-path-prefix=$(native "$target")=/target"
    "--remap-path-prefix=$(native "$root")=/frameport"
)
exe=
case $(uname -s) in
    Darwin) export MACOSX_DEPLOYMENT_TARGET=13.0 ;;
    MINGW* | MSYS*)
        exe=.exe
        # A clean Windows has no Visual C++ runtime.
        flags+=("-Ctarget-feature=+crt-static")
        # C code has its own paths in error messages. The build of aws-lc removes
        # them, but not with this compiler, and it uses both forms of a path.
        CFLAGS=$(printf -- '-d1trimfile:%s\\ ' "$cargo_home" "$(short "$cargo_home")")
        CXXFLAGS=$CFLAGS
        export CFLAGS CXXFLAGS
        # Git Bash would take parts of these for Unix paths and change them.
        export MSYS2_ENV_CONV_EXCL="CARGO_ENCODED_RUSTFLAGS;CFLAGS;CXXFLAGS"
        ;;
    *) echo "Releases are built on macOS and Windows only." >&2 && exit 1 ;;
esac
CARGO_ENCODED_RUSTFLAGS=$(IFS=$'\x1f' && printf '%s' "${flags[*]}")
export CARGO_ENCODED_RUSTFLAGS CARGO_INCREMENTAL=0

# Two builds, because features are merged within one. The app turns on a
# serde_json feature that the CLI must not have.
cargo build --release --locked -p frameport-cli
cargo build --release --locked -p frameport-desktop

mkdir -p "$out"
leaks=0
for name in frameport frameport-desktop; do
    cp "$target/release/$name$exe" "$out/"
    for private in "$home" "$(short "$home")" "$cargo_home" "$sysroot" "$(native "$target")" "$(native "$root")"; do
        # Windows paths occur with both kinds of slashes.
        for form in "$private" "${private//\\//}"; do
            if LC_ALL=C grep -aqiF -- "$form" "$out/$name$exe"; then
                echo "$name$exe contains a path of this computer:" >&2
                LC_ALL=C tr -c '[:print:]' '\n' <"$out/$name$exe" | grep -iF -- "$form" | sort -u | head -n 20 >&2 || true
                leaks=1
            fi
        done
    done
done
[ "$leaks" = 0 ] || exit 1
cargo xtask privacy-check "$out/frameport$exe" "$out/frameport-desktop$exe"
