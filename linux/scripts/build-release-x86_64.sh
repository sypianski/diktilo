#!/usr/bin/env bash
# Cross-compiling diktilo to x86_64 (Steam Deck) from an aarch64 host — WITHOUT root and
# without system packages (TASK-44). Result: a static x86-64 ELF (musl, static-pie)
# in dist/diktilo-x86_64-linux-musl and target/x86_64-unknown-linux-musl/release/diktilo.
#
# Requirements: rustup (the musl target will be added to ~/.rustup), clang (only as the
# C compiler for the `ring` crate; it does not need the target's libc headers — see docs/pakowanie.md).
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
TARGET=x86_64-unknown-linux-musl

# defaults of the private builds (absent in the public source tree)
if [ -f scripts/private-env.sh ] && [ "${DIKTILO_PUBLIC:-0}" != 1 ]; then . scripts/private-env.sh; fi

command -v cargo >/dev/null || { echo "Brak cargo (rustup)." >&2; exit 1; }
command -v rustup >/dev/null || { echo "Brak rustup." >&2; exit 1; }
command -v clang >/dev/null || { echo "Brak clang (kompilator C dla ring)." >&2; exit 1; }

if ! rustup target list --installed | grep -qx "$TARGET"; then
    echo "Dodaję cel $TARGET (instalacja do ~/.rustup)..."
    rustup target add "$TARGET"
fi

RD=$(clang -print-resource-dir)
export CC_x86_64_unknown_linux_musl=clang
# -ffreestanding/-nostdinc + RING_CORE_NOSTDLIBINC: ring compiles without libc headers.
export CFLAGS_x86_64_unknown_linux_musl="--target=$TARGET -ffreestanding -nostdinc -isystem $RD/include -DRING_CORE_NOSTDLIBINC=1"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld

# CLI only (workspace: crates/diktilo-core + crates/diktilo-cli; the Tauri window is built separately)
cargo build --release --target "$TARGET" -p diktilo-cli

BIN="target/$TARGET/release/diktilo"
mkdir -p dist
cp "$BIN" dist/diktilo-x86_64-linux-musl
if command -v file >/dev/null; then file dist/diktilo-x86_64-linux-musl; fi
( cd dist && sha256sum diktilo-x86_64-linux-musl | tee diktilo-x86_64-linux-musl.sha256 )
echo "Gotowe: $(pwd)/dist/diktilo-x86_64-linux-musl (na Decku: zainstaluj jako ~/.local/bin/diktilo, albo bash scripts/install-deck.sh z tym plikiem jako ./diktilo)."
