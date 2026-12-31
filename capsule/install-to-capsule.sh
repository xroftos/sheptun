#!/bin/sh
# Развёртывание VkJarvice на VK Капсулу через adb.
# Предусловия: джейлбрейк capsula-jb (root adb) и собранный стейдж (capsule/build-capsule.sh).
# Если локальной сборки нет — готовый бинарник скачается из Releases сам.
# Запуск из корня репозитория:  sh capsule/install-to-capsule.sh [путь-к-stage]
set -eu
cd "$(dirname "$0")/.."
stage=${1:-build/capsule/stage}
# Какой релиз ставить (в his download-URL тег надёжнее, чем latest: CDN обновляется с задержкой).
: "${TAG:=v0.1.1-capsule.4}"
REL=https://github.com/xroftos/VkJarvice/releases/download/$TAG/vkjarvice-capsule-arm64.zip

miss() { echo "ОШИБКА: $1" >&2; exit 1; }

command -v adb >/dev/null 2>&1 || miss "нет adb (apt install adb или android platform-tools)"
command -v curl >/dev/null 2>&1 || miss "нет curl (apt install curl)"
command -v unzip >/dev/null 2>&1 || miss "нет unzip (apt install unzip)"

# ---------- колонка видна и отвечает? ----------
state=$(adb get-state 2>/dev/null) || miss "adb не видит колонку. Проверь: USB-кабель, джейлбрейк capsula-jb (root), 'adb devices'"
[ "$state" = "device" ] || miss "adb в состоянии '$state' (нужен 'device'). Разблокируй/перезапусти adb: adb kill-server && adb devices"

# ---------- стейдж: локальная сборка или релиз ----------
if [ ! -f "$stage/jarvisd" ]; then
    d=$(dirname "$stage")
    mkdir -p "$d" "$stage"
    if [ -n "${GITHUB_TOKEN:-}" ]; then
        # Приватный репозиторий: анонимные download-ссылки не работают, качаем ассет через API.
        command -v python3 >/dev/null 2>&1 || miss "нужен python3 для скачивания из приватного репо (или распакуй zip вручную)"
        asset_id=$(curl -fsSL -H "Authorization: token $GITHUB_TOKEN" \
            "https://api.github.com/repos/xroftos/VkJarvice/releases/tags/$TAG" | \
            python3 -c "import json,sys; d=json.load(sys.stdin); print(next(a['id'] for a in d['assets'] if a['name']=='vkjarvice-capsule-arm64.zip'))") \
            || miss "не нашёл релиз $TAG (смотри токен/доступ)"
        curl -fsSL -H "Authorization: token $GITHUB_TOKEN" -H "Accept: application/octet-stream" \
            -o "$d/vkjarvice-capsule-arm64.zip" "https://api.github.com/repos/xroftos/VkJarvice/releases/assets/$asset_id" \
            || miss "не скачался ассет $TAG (смотри токен/сеть)"
    else
        echo "локальной сборки нет ($stage) — скачиваю готовую из Releases ($TAG)"
        curl -fL --retry 3 -o "$d/vkjarvice-capsule-arm64.zip" "$REL" || \
            miss "не скачался $REL. Репозиторий приватный: анонимные ссылки не работают.
Запусти с токеном:  GITHUB_TOKEN=<твой_токен> sh capsule/install-to-capsule.sh
или сделай репозиторий публичным, или распакуй vkjarvice-capsule-arm64.zip вручную:
  unzip vkjarvice-capsule-arm64.zip -d build/capsule/stage && sh capsule/install-to-capsule.sh build/capsule/stage"
    fi
    [ -f "$d/vkjarvice-capsule-arm64.zip" ] && unzip -q -o "$d/vkjarvice-capsule-arm64.zip" -d "$stage"
fi
test -f "$stage/jarvisd" || miss "в $stage нет jarvisd"

D=/data/opt/jarvisd
OVER=/data/overlay/upper

echo ">> ставлю файлы в $D ..."
adb shell "mkdir -p $D $OVER/etc/init.d"
adb push "$stage/." "$D/"
adb shell "chmod 755 $D/jarvisd $D/jarvis-supervisor $D/jarvisd.sh"

echo ">> ставлю автозапуск S98jarvisd в overlay ..."
adb push "$stage/S98jarvisd" "$OVER/etc/init.d/S98jarvisd"
adb shell "chmod 755 $OVER/etc/init.d/S98jarvisd"
# ext2 без журнала: перед любой перезагрузкой — sync.
adb shell 'sync'

echo
echo "Установлено:"
echo "  файлы Джарвиса : $D"
echo "  автозапуск     : $OVER/etc/init.d/S98jarvisd (сработает со следующей перезагрузкой)"
echo
echo "Первый запуск (ручной, см. docs/PHASE1.md):"
echo "  adb shell '$D/jarvisd.sh start'"
echo "  adb shell 'tail -f /tmp/jarvisd/jarvisd.log'"
echo
echo "Откат/удаление: adb shell '$D/jarvisd.sh uninstall'  (или сброс к заводским)."
