#!/usr/bin/env bash
set -euo pipefail

if [[ "$(uname -s)" != Darwin ]]; then
    echo 'Run this script on macOS with the Xcode Command Line Tools.' >&2
    exit 1
fi

cd "$(dirname "$0")/../apps/desktop-gpui"
cargo +stable install cargo-bundle --version 0.12.0 --locked
cargo +stable build --release --config release.toml --locked -p desktop-gpui
# The macOS defaults produce both the standalone app and its disk image.
CARGO_BUNDLE_SKIP_BUILD=1 cargo +stable bundle --release
