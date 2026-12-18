#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
triple=$(rustc -vV | sed -n 's/^host: //p')
profile=bundle
case "$triple" in
    *-unknown-linux-*|*-apple-darwin) ;;
    *) echo "Run on Linux or macOS" >&2; exit 2 ;;
esac
case "$#" in
    0) cargo build --locked --profile "$profile" ;;
    1) if [ "$1" != "--cli-only" ]; then echo "Usage: sh scripts/package-unix.sh [--cli-only]" >&2; exit 2; fi
       cargo build --locked --profile "$profile" --no-default-features --features bt --bin ofdown-cli ;;
    *) exit 2 ;;
esac
python3 scripts/package.py --target "$triple" --bin "${CARGO_TARGET_DIR:-target}/$profile" "$@"
