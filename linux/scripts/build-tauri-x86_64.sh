#!/usr/bin/env bash
# build-tauri-x86_64.sh — Tauri v2 window (src-tauri/) for the Steam Deck (x86_64)
# built on the aarch64 VPS WITHOUT emulation: a Debian bookworm arm64 container
# (native) with multiarch amd64 (libwebkit2gtk-4.1-dev:amd64 + gcc-x86-64-linux-gnu).
# rustc runs natively (aarch64), links with cross-gcc to x86_64-unknown-linux-gnu.
# Why not `docker --platform linux/amd64`: qemu-x86_64 8.2 on the VPS
# segfaults on rustc (docs/budowanie-tauri.md, path 1).
#
# The Rust toolchain and the crate registry come from the host's $HOME (mounted), so the image
# only has apt (~1 GB). The container runs with the host UID — files in target/ are yours.
# The whole linux/ is mounted read-only (src-tauri depends on ../crates/* via path,
# and build.rs reads ../crates/diktilo-tauri-glue/src/command_names.rs); write only in src-tauri/.
#
# Usage:   scripts/build-tauri-x86_64.sh            # release x86_64 binary
#          scripts/build-tauri-x86_64.sh --clean-image   # remove the builder image
# Result:  src-tauri/target/x86_64-unknown-linux-gnu/release/diktilo-okno
# Requires: docker, rustup target add x86_64-unknown-linux-gnu (no root).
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
# gobject-introspection:amd64 (pulled in by the GTK/WebKit *-dev) depends on
# python3:amd64 — impossible to reconcile in multiarch bookworm. It is not needed
# for linking (it is a g-ir-* tool), so we install an empty stub.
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

# defaults of the private builds (absent in the public source tree)
if [ -f "$ROOT/scripts/private-env.sh" ] && [ "${DIKTILO_PUBLIC:-0}" != 1 ]; then . "$ROOT/scripts/private-env.sh"; fi

mkdir -p "$ROOT/src-tauri/target" "$CARGO_HOME_HOST/registry" "$CARGO_HOME_HOST/git"

TC="/rustup/toolchains/$TOOLCHAIN/bin"
start=$(date +%s)
# --memory/--cpus: the container is not subject to the host's `systemd-run` limits; on this machine (shared services,
# 30 GB RAM) an unbounded build + LTO has already exhausted RAM and swap once. Match it to `-j` in the arguments.
nice -n 15 docker run --rm \
    --memory="${BUILD_MEMORY:-8g}" --cpus="${BUILD_CPUS:-4}" \
    --user "$(id -u):$(id -g)" \
    -v "$RUSTUP_HOME_HOST":/rustup:ro \
    -v "$CARGO_HOME_HOST/registry":/cargo/registry \
    -v "$CARGO_HOME_HOST/git":/cargo/git \
    -v "$ROOT":/work:ro \
    -v "$ROOT/src-tauri":/work/src-tauri \
    -w /work/src-tauri \
    -e DIKTILO_DEFAULT_SPEACHES_URL -e DIKTILO_DEFAULT_TIKETILO_URL \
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
