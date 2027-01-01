#!/bin/sh
# Сборка Шептуна (sheptun) — голосового ассистента для VK Капсулы (RK3308). Статический aarch64-musl.
# Требуется: rustup (stable + aarch64-unknown-linux-musl), zig 0.15.x, node/npm, cmake, ninja, zip.
# Панель должна быть собрана:  npm ci && npm run build:panel
#
# Если собирать не хочется — готовый бинарник лежит в Releases,
# а capsule/install-to-capsule.sh скачает его сам.
set -eu
cd "$(dirname "$0")/.."

miss() { echo "ОШИБКА: $1" >&2; exit 1; }

: "${VERSION:=0.11.9-capsule.4}" "${REPO:=xroftos/sheptun}" "${ZIG:=zig}"
export JARVIS_VERSION="$VERSION" JARVIS_REPO="$REPO"

# ---------- preflight: падаем с понятным сообщением, а не молча ----------
command -v cargo >/dev/null 2>&1 || miss "нет cargo. Поставь Rust: https://rustup.rs (sh rustup.rs -y)"
command -v "$ZIG" >/dev/null 2>&1 || \
    miss "нет zig ($ZIG). Нужен 0.15.x: скачай https://ziglang.org/download/0.15.2/zig-x86_64-linux-0.15.2.tar.xz,
разложи и положи zig в PATH, например:
  tar -xf zig-x86_64-linux-0.15.2.tar.xz -C $HOME/.local && ln -sf $HOME/.local/zig-x86_64-linux-0.15.2/zig $HOME/.local/bin/zig
(при нестандартном имени: ZIG=/путь/к/zig sh capsule/build-capsule.sh)"
command -v cmake >/dev/null 2>&1 || miss "нет cmake (apt install cmake)"
command -v ninja >/dev/null 2>&1 || miss "нет ninja (apt install ninja-build)"
command -v zip >/dev/null 2>&1 || miss "нет zip (apt install zip)"
rustup target list --installed 2>/dev/null | grep -q '^aarch64-unknown-linux-musl' || \
    miss "нет Rust-таргета aarch64-musl: rustup target add aarch64-unknown-linux-musl"
test -f "$PWD/build/ui/panel/index.html" || \
    miss "UI не собран: npm ci && npm run build:panel"

ZIG=$(command -v "$ZIG")
export ZIG

out="$PWD/build/capsule"
tools="$PWD/build/capsule-tools"
mkdir -p "$out" "$tools"

# cc/ar-обёртки вокруг zig: C-крейты (libopus, mlua) собираются под musl-таргет.
cat > "$tools/cc" <<EOF
#!/bin/sh
original=\$#
while [ "\$original" -gt 0 ]; do
    case "\$1" in --target=*) ;; *) set -- "\$@" "\$1" ;; esac
    shift
    original=\$((original - 1))
done
exec "$ZIG" cc -target "\$JARVIS_ZIG_TARGET" \${JARVIS_ZIG_CPU:+-mcpu="\$JARVIS_ZIG_CPU"} "\$@"
EOF
cat > "$tools/ar" <<EOF
#!/bin/sh
exec "$ZIG" ar "\$@"
EOF
chmod +x "$tools/cc" "$tools/ar"

export JARVIS_ZIG_TARGET=aarch64-linux-musl JARVIS_ZIG_CPU= JARVIS_CMAKE_CPU=aarch64
target=aarch64-unknown-linux-musl
env_target=aarch64_unknown_linux_musl
export "CC_$env_target=$tools/cc" "AR_$env_target=$tools/ar"
export "CMAKE_TOOLCHAIN_FILE_$env_target=$PWD/scripts/aarch64-musl.cmake" "CMAKE_GENERATOR_$env_target=Ninja"
export JARVIS_CMAKE_CC="$tools/cc" JARVIS_CMAKE_AR="$tools/ar"

echo ">> собираю jarvisd (aarch64-musl, LTO — это надолго, ~10-20 мин)..."
(cd jarvis && cargo build --locked --release --target "$target" -p jarvis -p jarvis-station)

echo ">> собираю распознаватель голоса jarvis-bio (tract, ~5-10 мин)..."
(
    cd helpers/jarvis-bio
    export "CC_$env_target=$tools/cc" "AR_$env_target=$tools/ar" "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld"
    cargo build --locked --release --target "$target"
)

stage="$out/stage"
rm -rf "$stage"
mkdir -p "$stage"
release="$PWD/jarvis/target/$target/release"
cp "$release/jarvis" "$stage/jarvisd"
cp "$release/jarvis-supervisor" "$stage/"
cp models/wake.bin models/wake-capsule.bin models/oww.bin models/wake_oww.bin "$stage/"
# Распознаватель голоса (ReDimNet2-B0, режим --serve) и его модель — рядом с jarvisd,
# где их ищет bio.rs и сам бинарник.
cp helpers/jarvis-bio/target/$target/release/jarvis-bio "$stage/"
cp helpers/jarvis-bio/redimnet2-b0.onnx "$stage/"
for file in jarvisd.sh S98jarvisd; do tr -d '\r' < "station/$file" > "$stage/$file"; done
chmod +x "$stage/jarvisd.sh" "$stage/S98jarvisd"

rm -f "$out/sheptun-capsule-arm64.zip"
(cd "$stage" && zip -q "$out/sheptun-capsule-arm64.zip" ./*)
(cd "$stage" && sha256sum ./*) > "$out/SHA256SUMS"
echo
ls -la "$stage"
echo "Артефакт: $out/sheptun-capsule-arm64.zip"
