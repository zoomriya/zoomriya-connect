#!/bin/sh
# ZOOMRIYA Connect's installers for laptops, into target/<target>/release/bundle.
# Not signed. A Mac's are built on a Mac, or by CI (.github/workflows/ci.yml).
# Usage: laptop/app/build-installers.sh [target ...]   (default: this computer's)
#   x86_64-unknown-linux-gnu   .deb, .rpm, .AppImage
#   x86_64-pc-windows-gnu      .exe, from Linux: needs mingw-w64 and nsis
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
case "$(uname -s)" in
Linux)
    # Only the system's own folders, cargo's and NSIS's: the AppImage tool
    # stops at a folder in PATH that it may not read.
    PATH="$HOME/.cargo/bin:${ZOOMRIYA_TOOLS:+$ZOOMRIYA_TOOLS:}/usr/local/bin:/usr/bin:/bin"
    export PATH
    ;;
Darwin)
    # xz (for Tor's directory downloads) built into the app: otherwise it
    # links to the build Mac's Homebrew copy, which no family's Mac has.
    LZMA_API_STATIC=1
    export LZMA_API_STATIC
    ;;
esac
# Without this computer's folders (and so the builder's name) in the program.
case "$(uname -s)" in
MINGW* | MSYS*)
    home=$(cygpath -w "$HOME")
    RUSTFLAGS="--remap-path-prefix=$(cygpath -w "$root")=/zoomriya-connect --remap-path-prefix=$home=/build"
    ;;
*)
    home=$HOME
    RUSTFLAGS="--remap-path-prefix=$root=/zoomriya-connect --remap-path-prefix=$home=/build"
    CFLAGS="-ffile-prefix-map=$root=/zoomriya-connect -ffile-prefix-map=$home=/build"
    export CFLAGS
    ;;
esac
# The names of functions and import libraries, which hold folders too.
CARGO_PROFILE_RELEASE_STRIP=symbols
export RUSTFLAGS CARGO_PROFILE_RELEASE_STRIP

[ $# -gt 0 ] || set -- "$(rustc -vV | sed -n 's/^host: //p')"
cd "$here"
for target in "$@"; do
    # Only this build's installers: an older version's left beside them could
    # be checked, or shipped, by mistake.
    rm -rf "$root/target/$target/release/bundle"
    npx --yes @tauri-apps/cli@2.13.1 build --target "$target"
    for program in "$root/target/$target/release/zoomriya" "$root/target/$target/release/zoomriya.exe"; do
        if [ -f "$program" ] && grep -qaF -e "$home" -e "$(printf %s "$home" | tr -c 'A-Za-z0-9' _)" "$program"; then
            echo "$program has this computer's folders in it" >&2
            exit 1
        fi
    done
    # The Linux installers name every system library the program links to
    # (check-linux-packages.sh): a missing one fails the build here, not the
    # app on a laptop.
    if [ -d "$root/target/$target/release/bundle/deb" ]; then
        sh "$here/check-linux-packages.sh" "$root/target/$target/release/bundle/deb/"*.deb \
            "$root/target/$target/release/bundle/rpm/"*.rpm
    fi
    # A Mac app may use macOS's own libraries only.
    for app in "$root/target/$target/release/bundle/macos/"*.app; do
        [ -d "$app" ] || continue
        program="$app/Contents/MacOS/zoomriya"
        for arch in $(lipo -archs "$program"); do
            outside=$(otool -arch "$arch" -L "$program" | tail -n +2 | awk '{print $1}' | grep -v -e '^/System/Library/' -e '^/usr/lib/' || true)
            if [ -n "$outside" ]; then
                echo "$program ($arch) needs libraries a Mac does not have: $outside" >&2
                exit 1
            fi
        done
    done
done
