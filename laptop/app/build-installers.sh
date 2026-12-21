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
    npx --yes @tauri-apps/cli@2.13.1 build --target "$target"
    for program in "$root/target/$target/release/zoomriya" "$root/target/$target/release/zoomriya.exe"; do
        if [ -f "$program" ] && grep -qaF -e "$home" -e "$(printf %s "$home" | tr -c 'A-Za-z0-9' _)" "$program"; then
            echo "$program has this computer's folders in it" >&2
            exit 1
        fi
    done
done
