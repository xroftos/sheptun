#!/bin/sh
# Развёртывание Шептуна (sheptun) на VK Капсулу через adb — СЛУЖЕБНЫЙ путь разработки:
# залить на колонку локальную сборку (capsule/build-capsule.sh) или релиз без веб-мастера.
# Установка для пользователей — только installer/install.sh (Linux/macOS) и install.ps1 (Windows).
# Если локальной сборки нет — готовый бинарник скачается из Releases сам.
# Запуск из корня репозитория:  sh capsule/install-to-capsule.sh [путь-к-stage]
set -eu
cd "$(dirname "$0")/.."
stage=${1:-build/capsule/stage}
# Какой релиз ставить (в his download-URL тег надёжнее, чем latest: CDN обновляется с задержкой).
: "${TAG:=v0.2.6}"
REL=https://github.com/xroftos/sheptun/releases/download/$TAG/sheptun-capsule-arm64.zip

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
            "https://api.github.com/repos/xroftos/sheptun/releases/tags/$TAG" | \
            python3 -c "import json,sys; d=json.load(sys.stdin); print(next(a['id'] for a in d['assets'] if a['name']=='sheptun-capsule-arm64.zip'))") \
            || miss "не нашёл релиз $TAG (смотри токен/доступ)"
        curl -fsSL -H "Authorization: token $GITHUB_TOKEN" -H "Accept: application/octet-stream" \
            -o "$d/sheptun-capsule-arm64.zip" "https://api.github.com/repos/xroftos/sheptun/releases/assets/$asset_id" \
            || miss "не скачался ассет $TAG (смотри токен/сеть)"
    else
        echo "локальной сборки нет ($stage) — скачиваю готовую из Releases ($TAG)"
        curl -fL --retry 3 -o "$d/sheptun-capsule-arm64.zip" "$REL" || \
            miss "не скачался $REL. Репозиторий приватный: анонимные ссылки не работают.
Запусти с токеном:  GITHUB_TOKEN=<твой_токен> sh capsule/install-to-capsule.sh
или сделай репозиторий публичным, или распакуй sheptun-capsule-arm64.zip вручную:
  unzip sheptun-capsule-arm64.zip -d build/capsule/stage && sh capsule/install-to-capsule.sh build/capsule/stage"
    fi
    [ -f "$d/sheptun-capsule-arm64.zip" ] && unzip -q -o "$d/sheptun-capsule-arm64.zip" -d "$stage"
fi
test -f "$stage/jarvisd" || miss "в $stage нет jarvisd"

D=/data/opt/jarvisd
OVER=/data/overlay/upper

echo ">> ставлю файлы в $D ..."
adb shell "mkdir -p $D $OVER/etc/init.d"
adb push "$stage/." "$D/"
adb shell "chmod 755 $D/jarvisd $D/jarvis-supervisor $D/jarvisd.sh"

# Автозапуск: rcS перечисляет /etc/init.d/S??* ОДИН раз до pivot overlay, поэтому
# файла, лежащего только в upperdir (S98jarvisd), в списке нет и он никогда не
# выполнится. Но каждый скрипт rcS разрешает по пути УЖЕ через overlay: затеняем
# штатный S98selfcheck.sh копией из /rom с добавленным хуком Джарвиса — он есть
# в перечислении и выполнится. Удаление затенения возвращает штатный скрипт.
# Голос Маруси: как только поднялась — Джарвис стартует (ждём её websocket,
# обычно 15–25 с после включения, страховка 50 с). Раньше нельзя: voice-agent
# кормит аппаратный dw_wdt, и если взять микрофон в момент его инициализации,
# он не встаёт — watchdog не кормится, и железо сбрасывает колонку через
# несколько минут.
echo ">> ставлю автозапуск: затеняю штатный S98selfcheck.sh (хук Джарвиса) ..."
# Хук готовим локально и дописываем файлом: printf через adb shell теряет
# экранирование, и хук молча не вставал.
hook="$stage/S98selfcheck.hook"
cat > "$hook" <<EOF

# Шептун: автозапуск Джарвиса (хук в затенённом штатном скрипте).
ready() { netstat -tnp 2>/dev/null | grep -q "ESTABLISHED.*voice-agent"; }
# Маруся закончила инициализацию аудио: pulseaudio открыл аппаратный микрофон
# (state: RUNNING в /proc/asound/card0/pcm0c/sub0). Раньше нельзя: наш поток
# застревал и микрофон молчал до перезагрузки.
audio_ready() { grep -q RUNNING /proc/asound/card0/pcm0c/sub0/status 2>/dev/null; }
start_jarvis() {
  [ -x $D/jarvisd.sh ] || return 0
  if [ -f $D/no-alice ]; then
    # Маруся не поднята (S97 затенён): микрофон открывает pulseaudio ещё на S50 —
    # ждём только его и стартуем почти сразу.
    i=0; while [ \$i -lt 15 ] && ! audio_ready; do sleep 2; i=\$((i+1)); done
    sleep 2; $D/jarvisd.sh boot
    return
  fi
  i=0; while [ \$i -lt 25 ] && ! ready; do sleep 2; i=\$((i+1)); done
  i=0; while [ \$i -lt 15 ] && ! audio_ready; do sleep 2; i=\$((i+1)); done
  sleep 5; $D/jarvisd.sh boot
}
case "\$1" in
  start) start_jarvis & ;;
  stop)  [ -x $D/jarvisd.sh ] && $D/jarvisd.sh stop ;;
esac
EOF
adb push "$hook" /data/local/tmp/S98hook >/dev/null
adb shell "cp /rom/etc/init.d/S98selfcheck.sh $OVER/etc/init.d/S98selfcheck.sh 2>/dev/null || cp /etc/init.d/S98selfcheck.sh $OVER/etc/init.d/S98selfcheck.sh"
adb shell "cat /data/local/tmp/S98hook >> $OVER/etc/init.d/S98selfcheck.sh && rm -f /data/local/tmp/S98hook"
adb shell "chmod 755 $OVER/etc/init.d/S98selfcheck.sh"
# Старый механизм больше не нужен (и не работал): убираем, чтобы не было двойного запуска.
adb shell "rm -f $OVER/etc/init.d/S98jarvisd"
# ext2 без журнала: перед любой перезагрузкой — sync.
adb shell 'sync'

echo
echo "Установлено:"
echo "  файлы Джарвиса : $D"
echo "  автозапуск     : $OVER/etc/init.d/S98selfcheck.sh (хук, работает с перезагрузкой)"
echo
echo "Первый запуск (ручной, см. docs/PHASE1.md):"
echo "  adb shell '$D/jarvisd.sh start'"
echo "  adb shell 'tail -f /tmp/jarvisd/jarvisd.log'"
echo
echo "Откат/удаление: adb shell '$D/jarvisd.sh uninstall'  (или сброс к заводским)."
