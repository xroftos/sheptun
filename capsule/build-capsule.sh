#!/bin/sh
# Сборка VkJarvice — YaJarvis для VK Капсулы (RK3308). Статический aarch64-musl.
# Требуется: rustup (stable + aarch64-unknown-linux-musl), zig 0.15.x, node/npm, cmake, ninja, zip.
# Панель должна быть собрана:  npm ci && npm run build:panel
set -eu
cd "$(dirname "$0")/.."
: "${VERSION:=0.11.9-capsule.1}" "${REPO:=xroftos/VkJarvice}" "${ZIG:=zig}"
export JARVIS_VERSION="$VERSION" JARVIS_REPO="$REPO"
ZIG=$(command -v "$ZIG")
export ZIG

out="$PWD/build/capsule"
tools="$PWD/build/capsule-tools"
mkdir -p "$out" "$tools"

# cc/ar-обёртки вокруг zig: C-крейты (libopus, mlua) собираются под musl-таргет.
cat > "$tools/cc" <<'EOF'
#!/bin/sh
original=$#
while [ "$original" -gt 0 ]; do
    case "$1" in --target=*) ;; *) set -- "$@" "$1" ;; esac
    shift
    original=$((original - 1))
done
exec "$ZIG" cc -target "$JARVIS_ZIG_TARGET" ${JARVIS_ZIG_CPU:+-mcpu="$JARVIS_ZIG_CPU"} "$@"
EOF
cat > "$tools/ar" <<'EOF'
#!/bin/sh
exec "$ZIG" ar "$@"
EOF
chmod +x "$tools/cc" "$tools/ar"

export JARVIS_ZIG_TARGET=aarch64-linux-musl JARVIS_ZIG_CPU= JARVIS_CMAKE_CPU=aarch64
target=aarch64-unknown-linux-musl
env_target=aarch64_unknown_linux_musl
export "CC_$env_target=$tools/cc" "AR_$env_target=$tools/ar"
export "CMAKE_TOOLCHAIN_FILE_$env_target=$PWD/scripts/aarch64-musl.cmake" "CMAKE_GENERATOR_$env_target=Ninja"
export JARVIS_CMAKE_CC="$tools/cc" JARVIS_CMAKE_AR="$tools/ar"

test -f "$PWD/build/ui/panel/index.html" || { echo "UI не собран: npm ci && npm run build:panel" >&2; exit 1; }

(cd jarvis && cargo build --locked --release --target "$target" -p jarvis -p jarvis-station)

stage="$out/stage"
rm -rf "$stage"
mkdir -p "$stage"
release="$PWD/jarvis/target/$target/release"
cp "$release/jarvis" "$stage/jarvisd"
cp "$release/jarvis-supervisor" "$stage/"
cp models/wake.bin models/oww.bin models/wake_oww.bin "$stage/"
for file in jarvisd.sh S98jarvisd; do tr -d '\r' < "station/$file" > "$stage/$file"; done
chmod +x "$stage/jarvisd.sh" "$stage/S98jarvisd"

rm -f "$out/vkjarvice-capsule-arm64.zip"
(cd "$stage" && zip -q "$out/vkjarvice-capsule-arm64.zip" ./*)
(cd "$stage" && sha256sum ./*) > "$out/SHA256SUMS"
echo
ls -la "$stage"
echo "Артефакт: $out/vkjarvice-capsule-arm64.zip"
