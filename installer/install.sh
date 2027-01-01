#!/bin/sh
# Установка Шептуна (sheptun) на VK Капсулу — Linux/macOS, напрямую через adb.
# Без веб-мастера: скачивает архив релиза, распаковывает и заливает на колонку.
#   curl -fsSL https://github.com/xroftos/sheptun/releases/latest/download/install.sh | sh
# Предусловия: джейлбрейк capsula-jb (root adb), adb по сети на колонке (порт 5555),
# на компьютере — adb, curl, unzip.
set -eu

REPO="${JARVIS_REPO:-xroftos/sheptun}"
: "${TAG:=}"
base="https://github.com/$REPO/releases/latest/download"
zip="sheptun-capsule-arm64.zip"

miss() { echo "ОШИБКА: $1" >&2; exit 1; }

command -v adb >/dev/null 2>&1 || miss "нет adb (apt install adb / brew install android-platform-tools)"
command -v curl >/dev/null 2>&1 || miss "нет curl"
command -v unzip >/dev/null 2>&1 || miss "нет unzip (apt install unzip)"

# ---------- колонка видна и отвечает? ----------
# adb get-state падает при нескольких устройствах. Перечисляем сами;
# если устройств много — выбираем капсулу по маркеру /data/overlay/upper.
pick_device() {
    if [ -n "${ANDROID_SERIAL:-}" ]; then
        SERIAL="$ANDROID_SERIAL"
        return
    fi
    devs=$(adb devices </dev/null 2>/dev/null | sed 1d | grep -w device | cut -f1) || devs=""
    n=$(printf '%s' "$devs" | grep -c .)
    if [ "$n" -eq 0 ]; then
        miss "adb не видит колонку.
Подключись по сети:  adb connect <IP-капсулы>:5555
(или USB-кабелем; adb devices должен показывать устройство в состоянии 'device')."
    fi
    if [ "$n" -eq 1 ]; then
        ADB="adb -s $(printf '%s' "$devs" | head -1)"
        return
    fi
    echo "adb видит несколько устройств — ищу капсулу…"
    caps=""
    for s in $devs; do
        if adb -s "$s" shell 'test -d /data/overlay/upper' </dev/null >/dev/null 2>&1; then
            caps="$caps$s
"
        fi
    done
    ncap=$(printf '%s' "$caps" | grep -c .)
    if [ "$ncap" -eq 1 ]; then
        found=$(printf '%s' "$caps")
        SERIAL="$found"
        echo "Капсула найдена: $found"
        return
    fi
    # Несколько капсул (или ни одной, но есть похожие устройства) — спросим.
    # Ответ берём с /dev/tty: при `curl | sh` stdin занят самим скриптом.
    list="$caps"
    [ "$ncap" -eq 0 ] && list="$devs"
    if [ ! -e /dev/tty ]; then
        miss "adb видит несколько устройств:
$list

Укажи нужную: ANDROID_SERIAL=<ip>:5555 sh install.sh"
    fi
    echo
    echo "Найдено несколько устройств:"
    i=1
    for s in $list; do
        model=$(adb -s "$s" shell 'cat /sys/firmware/devicetree/base/model 2>/dev/null' </dev/null 2>/dev/null | tr -d '\r\000')
        echo "  $i) $s ${model:+($model)}"
        i=$((i+1))
    done
    printf 'Какое поставить? Введи номер [1-%s]: ' "$((i-1))"
    read -r choice </dev/tty || choice=""
    n_ok=$(printf '%s' "$choice" | grep -cE '^[0-9]+$')
    if [ "$n_ok" -ne 1 ]; then
        miss "не выбрано устройство. Укажи его и повтори: ANDROID_SERIAL=<ip>:5555 sh install.sh"
    fi
    picked=$(printf '%s\n' $list | sed -n "${choice}p")
    [ -n "$picked" ] || miss "нет устройства с номером $choice"
    SERIAL="$picked"
    echo "Выбрано: $picked"
}
# ---------- обёртка: POSIX sh не бьёт переменную с пробелами на слова ----------
SERIAL=""
adbx() {
    if [ -n "$SERIAL" ]; then
        adb -s "$SERIAL" "$@" </dev/null
    else
        adb "$@" </dev/null
    fi
}
pick_device

# ---------- скачиваем сборку ----------
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT INT TERM
echo "Скачиваю сборку Шептуна из Releases ($REPO)…"
if [ -n "${GITHUB_TOKEN:-}" ]; then
    # Приватный форк: анонимные ссылки не работают — качаем ассет через API.
    command -v python3 >/dev/null 2>&1 || miss "нужен python3 для приватного репозитория"
    rel=${TAG:-latest}
    asset_id=$(curl -fsSL -H "Authorization: token $GITHUB_TOKEN" \
        "https://api.github.com/repos/$REPO/releases/$rel" | \
        python3 -c "import json,sys; d=json.load(sys.stdin); print(next(a['id'] for a in d['assets'] if a['name']=='$zip'))") \
        || miss "не нашёл релиз $rel в $REPO"
    curl -fsSL -H "Authorization: token $GITHUB_TOKEN" -H "Accept: application/octet-stream" \
        -o "$stage/$zip" "https://api.github.com/repos/$REPO/releases/assets/$asset_id" \
        || miss "не скачался ассет $zip"
else
    url=$base/$zip
    [ -n "$TAG" ] && url="https://github.com/$REPO/releases/download/$TAG/$zip"
    curl -fL --retry 3 -o "$stage/$zip" "$url" || \
        miss "не скачался $url. Репозиторий приватный? Запусти с GITHUB_TOKEN=<токен>."
fi
unzip -q -o "$stage/$zip" -d "$stage/files"
rm -f "$stage/$zip"
test -f "$stage/files/jarvisd" || miss "в архиве нет jarvisd"

D=/data/opt/jarvisd
OVER=/data/overlay/upper

# ---------- файлы ----------
echo ">> ставлю файлы в $D …"
adbx shell "mkdir -p $D $OVER/etc/init.d"
adbx push "$stage/files/." "$D/"
adbx shell "chmod 755 $D/jarvisd $D/jarvis-supervisor $D/jarvisd.sh"

# ---------- автозапуск (хук в затенённом штатном S98selfcheck.sh) ----------
# rcS перечисляет /etc/init.d/S??* один раз до pivot overlay — файла только
# в upperdir там нет. Поэтому затеняем штатный скрипт копией из /rom с хуком.
# Хук готовим локально и дописываем файлом: printf через adb shell теряет экранирование.
echo ">> ставлю автозапуск (ждёт, пока Маруся откроет микрофон) …"
hook="$stage/S98selfcheck.hook"
cat > "$hook" <<EOF

# sheptun: автозапуск Джарвиса (хук в затенённом штатном скрипте).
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
adbx push "$hook" /data/local/tmp/S98hook >/dev/null
adbx shell "cp /rom/etc/init.d/S98selfcheck.sh $OVER/etc/init.d/S98selfcheck.sh 2>/dev/null || cp /etc/init.d/S98selfcheck.sh $OVER/etc/init.d/S98selfcheck.sh"
adbx shell "cat /data/local/tmp/S98hook >> $OVER/etc/init.d/S98selfcheck.sh && rm -f /data/local/tmp/S98hook"
adbx shell "chmod 755 $OVER/etc/init.d/S98selfcheck.sh"
adbx shell "rm -f $OVER/etc/init.d/S98jarvisd"
# ext2 без журнала: перед любой перезагрузкой — sync.
adbx shell sync

# ---------- первый запуск: сам, но не мешая Марусе ----------
# Колонка включена давно (>= 4 мин) — звук Маруси уже инициализирован, стартуем сразу.
# Только что включена — ждём её websocket и открытия pulseaudio аппаратного
# микрофона, как автозапуск при загрузке: если взять микрофон раньше, поток
# застревает и микрофон молчит до перезагрузки.
cat > "$stage/firststart.sh" <<'FSEOF'
#!/bin/sh
D=/data/opt/jarvisd
[ -x "$D/jarvisd.sh" ] || exit 0
[ -f "$D/disabled" ] && exit 0
up=$(cut -d. -f1 /proc/uptime)
if [ "$up" -ge 240 ]; then
    exec "$D/jarvisd.sh" start
fi
if [ -f "$D/no-alice" ]; then
    # Маруся не поднята: ждём только открытия микрофона pulseaudio.
    i=0
    while [ "$i" -lt 15 ] && ! grep -q RUNNING /proc/asound/card0/pcm0c/sub0/status 2>/dev/null; do
        sleep 2; i=$((i+1))
    done
    sleep 2
    exec "$D/jarvisd.sh" start
fi
i=0
while [ "$i" -lt 25 ] && ! netstat -tnp 2>/dev/null | grep -q "ESTABLISHED.*voice-agent"; do
    sleep 2; i=$((i+1))
done
i=0
while [ "$i" -lt 15 ] && ! grep -q RUNNING /proc/asound/card0/pcm0c/sub0/status 2>/dev/null; do
    sleep 2; i=$((i+1))
done
sleep 5
exec "$D/jarvisd.sh" start
FSEOF
adbx push "$stage/firststart.sh" /tmp/sheptun-firststart.sh >/dev/null
adbx shell 'chmod 755 /tmp/sheptun-firststart.sh && nohup /tmp/sheptun-firststart.sh >/dev/null 2>&1 &'

echo
echo "Установлено:"
echo "  файлы Джарвиса : $D"
echo "  автозапуск     : $OVER/etc/init.d/S98selfcheck.sh (хук, работает с перезагрузкой)"
echo
echo "Джарвис запускается сам:"
echo "  колонка давно включена — уже стартует;"
echo "  только что включена — через ~1-1.5 минуты (ждём готовности аудио Маруси)."
echo "Услышите «Джарвис на связи» — готов. Логи: adb shell 'tail -f /tmp/jarvisd/jarvisd.log'"
echo
echo "Откат/удаление: adb shell '$D/jarvisd.sh uninstall'"
