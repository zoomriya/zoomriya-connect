#!/bin/sh
# Licences, bans, sources and advisories (deny.toml), for the Linux builds and
# for the others apart: together, cargo-deny also counts crates no system
# gets, such as the Linux part of something only the Mac app uses. The same
# lists are in .github/workflows/ci.yml.
set -eu
cd "$(dirname "$0")"
cargo deny --all-features --target x86_64-unknown-linux-gnu --target aarch64-unknown-linux-gnu --target aarch64-linux-android --target x86_64-linux-android check
cargo deny --all-features --target aarch64-apple-darwin --target x86_64-apple-darwin --target aarch64-apple-ios --target x86_64-pc-windows-msvc check
