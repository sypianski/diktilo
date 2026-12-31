#!/usr/bin/env bash
# Builds the programs of the public Steam Deck package (no private defaults) into dist/public/:
# diktilo (static musl), whisper-server and the licence texts of everything linked in.
# Needs what build-whisper-server.sh needs, plus Rust with the x86_64-unknown-linux-musl target and cargo-zigbuild.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
TARGET=x86_64-unknown-linux-musl
OUT=$PWD/dist/public
mkdir -p "$OUT"
unset DIKTILO_DEFAULT_SPEACHES_URL DIKTILO_DEFAULT_TIKETILO_URL

bash scripts/build-whisper-server.sh &
whisper=$!
# paths of the build machine must not end up in panic messages
export RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$PWD=/diktilo"
export CFLAGS_x86_64_unknown_linux_musl="-ffile-prefix-map=$HOME=/build"
cargo zigbuild --release --locked --target "$TARGET" --target-dir target/public -p diktilo-cli --config 'profile.release.strip=true'
cp "target/public/$TARGET/release/diktilo" "$OUT/diktilo"
wait "$whisper"
python3 scripts/third-party-notices.py --target "$TARGET" --native "$OUT/licenses-native" > "$OUT/THIRD-PARTY-NOTICES.txt"
bash scripts/check-private.sh "$OUT"
ls -l "$OUT"
