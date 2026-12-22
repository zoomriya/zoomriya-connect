#!/bin/sh
# The laptop app's Linux installers name every system library the program
# links to, so the laptop's package manager installs each one every time.
# Run by build-installers.sh after a Linux build; fails the build and names
# what is missing.
#
#   laptop/app/check-linux-packages.sh <app.deb> [<app.rpm>]
#
# .deb: the Debian package that holds each library on this computer (a Debian
#       or Ubuntu builder) is in Depends, as itself, as one of an "a | b"
#       choice, or by a name it provides (libgtk-3-0t64 provides libgtk-3-0).
# .rpm: each library is in Requires by its own name, libfoo.so.1()(64bit),
#       which every RPM system resolves.
# The AppImage carries its libraries inside itself.
set -eu

[ $# -ge 1 ] || { echo "Usage: $0 <app.deb> [<app.rpm>]" >&2; exit 2; }
status=0

# The libraries the programs and libraries under $1 link to, minus those shipped there.
needed_libraries() {
    shipped="$(find "$1" \( -type f -o -type l \) -name '*.so*' -printf '%f\n' | sort -u)"
    find "$1" -type f -exec sh -c 'head -c4 "$1" | grep -q ELF' _ {} \; -print |
        while read -r elf; do objdump -p "$elf" | awk '$1 == "NEEDED" {print $2}'; done |
        sort -u | while read -r lib; do
            echo "$shipped" | grep -qxF "$lib" || echo "$lib"
        done
}

check_deb() {
    work="$(mktemp -d)"
    dpkg-deb -x "$1" "$work"
    needed="$(needed_libraries "$work")"
    rm -rf "$work"
    declared="$(dpkg-deb -f "$1" Depends | tr ',|' '\n\n' | sed 's/^ *//; s/[ (:].*//' | grep . | sort -u)"
    for lib in $needed; do
        path="$(/sbin/ldconfig -p | awk -v lib="$lib" '$1 == lib && /x86-64/ {print $NF; exit}')"
        owner=""
        [ -z "$path" ] || owner="$(dpkg -S "$(readlink -f "$path")" 2>/dev/null | head -1 | cut -d: -f1)"
        [ -n "$owner" ] || owner="$(dpkg -S "$path" 2>/dev/null | head -1 | cut -d: -f1)"
        if [ -z "$owner" ]; then
            echo "deb: $lib isn't installed here, so its package can't be checked" >&2
            status=1
            continue
        fi
        names="$(printf '%s\n%s\n' "$owner" "$(dpkg-query -W -f '${Provides}' "$owner" 2>/dev/null |
            tr ',' '\n' | sed 's/^ *//; s/[ (:].*//')")"
        found=""
        for one in $names; do
            echo "$declared" | grep -qxF "$one" && found=1
        done
        [ -n "$found" ] || { echo "deb: needs $lib from $owner: add it to bundle.linux.deb.depends" >&2; status=1; }
    done
}

check_rpm() {
    work="$(mktemp -d)"
    rpm2cpio "$1" | (cd "$work" && cpio -idm --quiet)
    needed="$(needed_libraries "$work")"
    rm -rf "$work"
    required="$(rpm -qpR "$1" 2>/dev/null)"
    for lib in $needed; do
        echo "$required" | grep -qxF "$lib()(64bit)" ||
            { echo "rpm: needs $lib: add \"$lib()(64bit)\" to bundle.linux.rpm.depends" >&2; status=1; }
    done
}

for package in "$@"; do
    case "$package" in
    *.deb) check_deb "$package" ;;
    *.rpm) check_rpm "$package" ;;
    *) echo "Not a .deb or .rpm: $package" >&2; exit 2 ;;
    esac
done
[ "$status" = 0 ] && echo "The installers name every library the app needs: $*"
exit "$status"
