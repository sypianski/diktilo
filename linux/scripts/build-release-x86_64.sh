#!/usr/bin/env bash
# Cross-kompilacja diktilo na x86_64 (Steam Deck) z hosta aarch64 — BEZ roota i
# bez pakietów systemowych (TASK-44). Wynik: statyczny ELF x86-64 (musl, static-pie)
# w dist/diktilo-x86_64-linux-musl i target/x86_64-unknown-linux-musl/release/diktilo.
#
# Wymagania: rustup (target musl zostanie dodany do ~/.rustup), clang (tylko jako
# kompilator C dla crate `ring`; nagłówków libc celu nie potrzebuje — patrz docs/pakowanie.md).
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
TARGET=x86_64-unknown-linux-musl

command -v cargo >/dev/null || { echo "Brak cargo (rustup)." >&2; exit 1; }
command -v rustup >/dev/null || { echo "Brak rustup." >&2; exit 1; }
command -v clang >/dev/null || { echo "Brak clang (kompilator C dla ring)." >&2; exit 1; }

if ! rustup target list --installed | grep -qx "$TARGET"; then
    echo "Dodaję cel $TARGET (instalacja do ~/.rustup)..."
    rustup target add "$TARGET"
fi

RD=$(clang -print-resource-dir)
export CC_x86_64_unknown_linux_musl=clang
# -ffreestanding/-nostdinc + RING_CORE_NOSTDLIBINC: ring kompiluje się bez nagłówków libc.
export CFLAGS_x86_64_unknown_linux_musl="--target=$TARGET -ffreestanding -nostdinc -isystem $RD/include -DRING_CORE_NOSTDLIBINC=1"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld

# tylko CLI (workspace: crates/diktilo-core + crates/diktilo-cli; okno Tauri budowane osobno)
cargo build --release --target "$TARGET" -p diktilo-cli

BIN="target/$TARGET/release/diktilo"
mkdir -p dist
cp "$BIN" dist/diktilo-x86_64-linux-musl
if command -v file >/dev/null; then file dist/diktilo-x86_64-linux-musl; fi
( cd dist && sha256sum diktilo-x86_64-linux-musl | tee diktilo-x86_64-linux-musl.sha256 )
echo "Gotowe: $(pwd)/dist/diktilo-x86_64-linux-musl (na Decku: zainstaluj jako ~/.local/bin/diktilo, albo bash scripts/install-deck.sh z tym plikiem jako ./diktilo)."
