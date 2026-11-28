#!/usr/bin/env bash
# build-tauri-x86_64.sh — okno Tauri v2 (src-tauri/) dla Steam Decka (x86_64)
# budowane na aarch64 VPS BEZ emulacji: kontener Debian bookworm arm64
# (natywny) z multiarch amd64 (libwebkit2gtk-4.1-dev:amd64 + gcc-x86-64-linux-gnu).
# rustc działa natywnie (aarch64), linkuje cross-gcc do x86_64-unknown-linux-gnu.
# Dlaczego nie `docker --platform linux/amd64`: qemu-x86_64 8.2 na VPS
# segfaultuje na rustc (docs/budowanie-tauri.md, ścieżka 1).
#
# Toolchain Rusta i rejestr crate'ów są z $HOME hosta (montowane), więc obraz
# ma tylko apt (~1 GB). Kontener chodzi z UID hosta — pliki w target/ są twoje.
# Cały linux/ jest montowany tylko do odczytu (src-tauri zależy od ../crates/* przez path,
# a build.rs czyta ../crates/diktilo-tauri-glue/src/command_names.rs); zapis tylko w src-tauri/.
#
# Użycie:  scripts/build-tauri-x86_64.sh            # binarek release x86_64
#          scripts/build-tauri-x86_64.sh --clean-image   # usuń obraz buildera
# Wynik:   src-tauri/target/x86_64-unknown-linux-gnu/release/diktilo-okno
# Wymaga:  docker, rustup target add x86_64-unknown-linux-gnu (bez roota).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
IMAGE="diktilo-tauri-cross:bookworm"
TOOLCHAIN="${TOOLCHAIN:-stable-aarch64-unknown-linux-gnu}"
RUSTUP_HOME_HOST="${RUSTUP_HOME:-$HOME/.rustup}"
CARGO_HOME_HOST="${CARGO_HOME:-$HOME/.cargo}"

if [[ "${1:-}" == "--clean-image" ]]; then
    docker image rm "$IMAGE"
    exit 0
fi

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
    echo ">> buduję obraz $IMAGE (natywny arm64 + multiarch amd64)"
    docker build -t "$IMAGE" - <<'DOCKERFILE'
FROM debian:bookworm-slim
ENV DEBIAN_FRONTEND=noninteractive
# gobject-introspection:amd64 (ciągnięte przez *-dev GTK/WebKit) zależy od
# python3:amd64 — nie do pogodzenia w multiarch bookworm. Do linkowania nie
# jest potrzebne (to narzędzie g-ir-*), więc instalujemy pustą atrapę.
RUN dpkg --add-architecture amd64 \
 && apt-get update \
 && GIV=$(apt-cache show gobject-introspection:amd64 | sed -n 's/^Version: //p' | head -1) \
 && mkdir -p /tmp/gi/DEBIAN \
 && printf 'Package: gobject-introspection\nVersion: %s\nArchitecture: amd64\nMulti-Arch: foreign\nMaintainer: diktilo <none@localhost>\nDescription: atrapa dla cross-buildu\n' "$GIV" > /tmp/gi/DEBIAN/control \
 && dpkg-deb --build /tmp/gi /tmp/gi.deb && dpkg -i /tmp/gi.deb && rm -rf /tmp/gi /tmp/gi.deb \
 && apt-get install -y --no-install-recommends \
      ca-certificates gcc libc6-dev pkg-config file \
      gcc-x86-64-linux-gnu libc6-dev-amd64-cross \
      libwebkit2gtk-4.1-dev:amd64 libgtk-3-dev:amd64 librsvg2-dev:amd64 \
      libssl-dev:amd64 libayatana-appindicator3-dev:amd64 \
 && rm -rf /var/lib/apt/lists/*
DOCKERFILE
fi

mkdir -p "$ROOT/src-tauri/target" "$CARGO_HOME_HOST/registry" "$CARGO_HOME_HOST/git"

TC="/rustup/toolchains/$TOOLCHAIN/bin"
start=$(date +%s)
# --memory/--cpus: kontener nie podlega limitom `systemd-run` z hosta; na tej maszynie (wspólne usługi,
# 30 GB RAM) nieograniczony build + LTO już raz wyczerpał RAM i swap. Dopasuj do `-j` w argumentach.
nice -n 15 docker run --rm \
    --memory="${BUILD_MEMORY:-8g}" --cpus="${BUILD_CPUS:-4}" \
    --user "$(id -u):$(id -g)" \
    -v "$RUSTUP_HOME_HOST":/rustup:ro \
    -v "$CARGO_HOME_HOST/registry":/cargo/registry \
    -v "$CARGO_HOME_HOST/git":/cargo/git \
    -v "$ROOT":/work:ro \
    -v "$ROOT/src-tauri":/work/src-tauri \
    -w /work/src-tauri \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e RUSTUP_HOME=/rustup \
    -e PATH="$TC:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" \
    -e CARGO_INCREMENTAL=0 -e CARGO_PROFILE_DEV_DEBUG=0 \
    -e CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    -e CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
    -e PKG_CONFIG_ALLOW_CROSS=1 \
    -e PKG_CONFIG_LIBDIR_x86_64_unknown_linux_gnu=/usr/lib/x86_64-linux-gnu/pkgconfig:/usr/share/pkgconfig \
    "$IMAGE" \
    cargo build --release --locked --target x86_64-unknown-linux-gnu "$@"
echo ">> czas budowy: $(( $(date +%s) - start )) s"

BIN="$ROOT/src-tauri/target/x86_64-unknown-linux-gnu/release/diktilo-okno"
file "$BIN"
ls -la "$BIN"
du -sh "$ROOT/src-tauri/target"
