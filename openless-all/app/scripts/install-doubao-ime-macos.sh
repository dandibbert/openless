#!/bin/sh
# Optional Mac helper. Run as the logged-in user, without sudo.
set -eu
test "$(uname -s)" = Darwin || { echo 'macOS only' >&2; exit 1; }
test "$(id -u)" != 0 || { echo 'Run without sudo' >&2; exit 1; }
revision=8a683de180cedc7a11722b7aeb06ccf6640cf88d
destination="$HOME/Library/Application Support/OpenLess/bin"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git init -q "$work"
git -C "$work" fetch -q --depth=1 https://github.com/nomoat/free-asr.git "$revision"
git -C "$work" checkout -q --detach "$revision"
cargo build --offline --manifest-path "$work/rust/Cargo.toml" --release --bin free-asr --target-dir "$work/build"
mkdir -p "$destination"
install -m 755 "$work/build/release/free-asr" "$destination/free-asr"
echo 'OpenLess → ASR → OpenAI Compatible'
echo 'Base URL  https://doubao-ime.invalid/v1'
echo 'Model     doubao-ime'
echo 'API key   leave blank'
