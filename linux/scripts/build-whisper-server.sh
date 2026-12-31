#!/usr/bin/env bash
# Cross-build of whisper-server (whisper.cpp, CPU + Vulkan) for x86_64 Linux on macOS or Linux, without a sysroot.
# Needs: zig, cmake, ninja, git, glslc (shaderc) and the Vulkan headers (vulkan/vulkan_core.h).
# Result: dist/public/whisper-server (stripped, glibc >= 2.34, libvulkan.so.1 comes from the system).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
OUT=$PWD/dist/public
WORK=${DIKTILO_WHISPER_WORK:-$HOME/build/diktilo-whisper}
WHISPER_TAG=v1.9.6
WHISPER_COMMIT=96ec4d9823e9d0211944172da35f9f29134af990
SPIRV_COMMIT=ce4f29cd5a7b810166292fcf2bb0f7fb9918c60e
VK_INCLUDE=${VULKAN_INCLUDE:-/opt/homebrew/include}
[ -f "$VK_INCLUDE/vulkan/vulkan_core.h" ] || { echo "no vulkan/vulkan_core.h in $VK_INCLUDE (VULKAN_INCLUDE)" >&2; exit 1; }
mkdir -p "$WORK" "$OUT/licenses-native"

if [ ! -d "$WORK/whisper.cpp" ]; then
    git clone -q --depth 1 --branch "$WHISPER_TAG" https://github.com/ggml-org/whisper.cpp "$WORK/whisper.cpp"
fi
[ "$(git -C "$WORK/whisper.cpp" rev-parse HEAD)" = "$WHISPER_COMMIT" ] || { echo "unexpected whisper.cpp commit" >&2; exit 1; }
if [ ! -d "$WORK/SPIRV-Headers" ]; then
    git init -q "$WORK/SPIRV-Headers"
    git -C "$WORK/SPIRV-Headers" fetch -q --depth 1 https://github.com/KhronosGroup/SPIRV-Headers "$SPIRV_COMMIT"
    git -C "$WORK/SPIRV-Headers" checkout -q FETCH_HEAD
fi

P=$WORK/prefix
mkdir -p "$P/bin" "$P/include" "$P/lib"
cp -RL "$VK_INCLUDE/vulkan" "$P/include/"
if [ -d "$VK_INCLUDE/vk_video" ]; then cp -RL "$VK_INCLUDE/vk_video" "$P/include/"; fi
if [ ! -d "$P/share/cmake/SPIRV-Headers" ]; then
    cmake -S "$WORK/SPIRV-Headers" -B "$WORK/spirv-build" -DCMAKE_INSTALL_PREFIX="$P" -DSPIRV_HEADERS_ENABLE_TESTS=OFF >/dev/null
    cmake --install "$WORK/spirv-build" >/dev/null
fi
MAP="-ffile-prefix-map=$WORK=/build"
printf '#!/bin/sh\nexec zig cc -target x86_64-linux-gnu.2.36 %s "$@"\n' "$MAP" > "$P/bin/zcc"
printf '#!/bin/sh\nexec zig c++ -target x86_64-linux-gnu.2.36 %s "$@"\n' "$MAP" > "$P/bin/zcxx"
printf '#!/bin/sh\nexec zig ar "$@"\n' > "$P/bin/zar"
printf '#!/bin/sh\nexec zig ranlib "$@"\n' > "$P/bin/zranlib"
chmod +x "$P"/bin/z*

# Only the names of the functions matter for linking; at run time the system's libvulkan.so.1 is used.
grep -oE 'VKAPI_CALL vk[A-Za-z0-9]+' "$P/include/vulkan/vulkan_core.h" | awk '{print "void " $2 "(void) {}"}' | sort -u > "$WORK/stub.c"
"$P/bin/zcc" -shared -Wl,-soname,libvulkan.so.1 -o "$P/lib/libvulkan.so" "$WORK/stub.c"

B=$WORK/build-$WHISPER_TAG
cmake -G Ninja -S "$WORK/whisper.cpp" -B "$B" \
    -DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR=x86_64 \
    -DCMAKE_C_COMPILER="$P/bin/zcc" -DCMAKE_CXX_COMPILER="$P/bin/zcxx" -DCMAKE_AR="$P/bin/zar" -DCMAKE_RANLIB="$P/bin/zranlib" \
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_SKIP_RPATH=ON -DBUILD_SHARED_LIBS=OFF -DCMAKE_EXE_LINKER_FLAGS=-s \
    -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF -DGGML_VULKAN=ON -DWHISPER_BUILD_TESTS=OFF \
    -DCMAKE_PREFIX_PATH="$P" -DVulkan_INCLUDE_DIR="$P/include" -DVulkan_LIBRARY="$P/lib/libvulkan.so" \
    -DVulkan_GLSLC_EXECUTABLE="$(command -v glslc)" >"$WORK/cmake.log"
ninja -C "$B" whisper-server >"$WORK/ninja.log" || { tail -30 "$WORK/ninja.log" >&2; exit 1; }
cp "$B/bin/whisper-server" "$OUT/whisper-server"
install -m 644 "$WORK/whisper.cpp/LICENSE" "$OUT/licenses-native/whisper.cpp-and-ggml.txt"
install -m 644 "$WORK/SPIRV-Headers/LICENSE" "$OUT/licenses-native/SPIRV-Headers.txt"
zig_lib=$(zig env | sed -n 's/.*lib_dir[" =:]*"\([^"]*\)".*/\1/p' | head -1)
install -m 644 "$zig_lib/libcxx/LICENSE.TXT" "$OUT/licenses-native/libcxx-libcxxabi-libunwind-compiler-rt.txt"
install -m 644 "$zig_lib/libc/musl/COPYRIGHT" "$OUT/licenses-native/musl.txt"
ls -l "$OUT/whisper-server"
