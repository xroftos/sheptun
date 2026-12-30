#!/bin/sh
# Развёртывание VkJarvice на VK Капсулу через adb.
# Предусловия: джейлбрейк capsula-jb (root adb) и собранный стейдж (capsule/build-capsule.sh).
# Запуск из корня репозитория:  sh capsule/install-to-capsule.sh [путь-к-stage]
set -eu
cd "$(dirname "$0")/.."
stage=${1:-build/capsule/stage}
test -f "$stage/jarvisd" || { echo "нет $stage/jarvisd — сначала capsule/build-capsule.sh" >&2; exit 1; }

D=/data/opt/jarvisd
OVER=/data/overlay/upper

adb shell "mkdir -p $D $OVER/etc/init.d"
adb push "$stage/." "$D/"
adb shell "chmod 755 $D/jarvisd $D/jarvis-supervisor $D/jarvisd.sh $D/jarvis-supervisor"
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
