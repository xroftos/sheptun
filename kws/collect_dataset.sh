#!/bin/sh
# Сбор датасета слова активации с VK Капсулы через adb — в датасет для kws/train_capsule.py.
#
#   sh kws/collect_dataset.sh --speakers "Папа" --phrases "Джарвис" --normal 12 --whisper 6
#   sh kws/collect_dataset.sh --bio "Папа,Мама"          # только голосовые слепки («Люди»)
#
# Каждый блок = одна непрерывная запись с колонки (arecord -D single_plugin):
# перед каждой фразой колонка проигрывает короткий сигнал-подсказку, вы говорите слово
# (или шепчете) сразу после сигнала. arecord идёт параллельно jarvisd (dsnoop) —
# останавливать Джарвиса не нужно.
#
# На время сбора скрипт сам выключает отклик на слово активации (чтобы «Джарвис»
# не будил ассистента посреди записи) и возвращает настройку на выходе.
#
# --bio: после (или вместо) датасета записывает голосовые слепки для вкладки
# «Люди» — колонка сама пишет ~5 секунд речи каждого человека и считает слепок
# (до 5 образцов на человека; повторный запуск добавляет образец, не перезаписывая).
#
# Итог: dataset/<фраза>/<спикер>/<normal|whisper>/block_XX.{wav,json}
#       + dataset/background/*.wav   (фон комнаты, тоже с колонки)
# Формат json — как у штатного обучения (kind/events), onset уточняет collect_mark.py.
# Повторные запуски копят блоки рядом со старыми (номера не перетираются).
#
# Требуется: adb (root, колонка в 'device'), python3 на хосте (слаги/маркировка);
# для отключения активации и --bio — python3-модуль cryptography (кука панели).
set -eu

speakers=""; phrases="Джарвис"; normal=10; whisper=5; bg_min=3; bio=""
while [ $# -gt 0 ]; do
    case "$1" in
    --speakers) speakers=$2; shift 2 ;;
    --phrases)  phrases=$2; shift 2 ;;
    --normal)   normal=$2; shift 2 ;;
    --whisper)  whisper=$2; shift 2 ;;
    --bg-min)   bg_min=$2; shift 2 ;;
    --bio)      bio=$2; shift 2 ;;
    *) echo "неизвестный аргумент: $1" >&2; exit 1 ;;
    esac
done
[ -n "$speakers" ] || [ -n "$bio" ] || { echo "укажи --speakers \"Имя1,Имя2\" и/или --bio \"Имя1,Имя2\""; exit 1; }
command -v adb >/dev/null 2>&1 || { echo "нет adb"; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "нет python3"; exit 1; }
command -v awk >/dev/null 2>&1 || { echo "нет awk"; exit 1; }
state=$(adb get-state 2>/dev/null) || { echo "adb не видит колонку"; exit 1; }
[ "$state" = "device" ] || { echo "adb в состоянии '$state'"; exit 1; }

DS=${DS:-dataset}
TMPDEV=/data/local/tmp
slug() { printf '%s' "$1" | python3 -c "import sys,re,unicodedata;s=sys.stdin.read();s=re.sub(r'[^\\w ]',' ',unicodedata.normalize('NFKD',s));print('_'.join(s.split()) or 'x')"; }

# Сигнал-подсказка: два тона 660/880 Гц по 0.15 с. 48 кГц — dmix капсулы играет
# только 48 кГц (конвертера частот в системе нет, на других рейтингах aplay молча
# падает), поэтому и сам wav всегда пересоздаём на 48 кГц.
python3 - <<'EOF'
import math, struct, wave
sr = 48000
frames = []
for f, ms in ((660, 150), (880, 150)):
    n = sr * ms // 1000
    frames += [int(18000 * math.sin(2 * math.pi * f * i / sr)) for i in range(n)]
    frames += [0] * (sr // 20)
with wave.open("kws/cue.wav", "w") as w:
    w.setnchannels(1); w.setsampwidth(2); w.setframerate(sr)
    w.writeframes(struct.pack("<%dh" % len(frames), *frames))
EOF
adb push kws/cue.wav $TMPDEV/cue.wav >/dev/null
play_cue() { adb shell 'aplay -q -D plug:playback '"$TMPDEV"'/cue.wav' >/dev/null 2>&1; }

# запись одного блока: SECONDS — длительность, $1 — файл таймингов на хосте
record_block() { # seconds timesfile
    adb shell "rm -f $TMPDEV/rec.wav; arecord -q -D single_plugin -f S16_LE -r 16000 -c 1 -t wav -d $1 $TMPDEV/rec.wav" &
    ADBPID=$!
    sleep 1
    : > "$2"
    t0=$(date +%s)
    # такты: сигнал → пауза на речь → тишина; каждые 4 с
    end=$((t0 + $1 - 3))
    n=1
    while [ "$(date +%s)" -lt "$end" ]; do
        play_cue
        now=$(date +%s)
        echo "$((now - t0)).0 $n" >> "$2"
        n=$((n + 1))
        sleep 4
    done
    wait $ADBPID
}

# ---- отключение отклика на слово активации на время сбора ----
# Кука панели куётся из secrets.key колонки (см. сессии ядра), активация
# выключается через PUT /api/settings и возвращается на выходе — даже по Ctrl-C.
WAKE_WAS=""; PANEL_URL=""
cookie_forge() {
    python3 - "$1" <<'EOF' 2>/dev/null
import base64, hmac, subprocess, sys, time
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305
ip = sys.argv[1]
dev = __import__("os").environ.get("ADB_DEVICE") or ""
adb = ["adb"] + (["-s", dev] if dev else [])
key = bytes.fromhex(subprocess.run(adb + ["shell", "cat /data/opt/jarvisd/secrets.key"], capture_output=True, text=True).stdout.strip())
enc = subprocess.run(adb + ["shell", "grep -o '\"session_key\"[^,]*' /data/opt/jarvisd/settings.json"], capture_output=True, text=True).stdout
blob = enc.split("enc:v1:")[1].strip().rstrip('",')
raw = base64.urlsafe_b64decode(blob + "=" * (-len(blob) % 4))
sk = ChaCha20Poly1305(key).decrypt(raw[:12], raw[12:], b"").decode()
exp = str(int(time.time()) + 7200)
print(exp + "." + hmac.new(sk.encode(), exp.encode(), "sha256").hexdigest())
EOF
}
panel_api() { # method path [data]
    curl -sk -X "$1" -H "Cookie: jarvis_session=$COOKIE" -H "X-Jarvis: 1" ${3:+-H "Content-Type: application/json" -d "$3"} "$PANEL_URL$2"
}
wake_off() {
    dev=${ANDROID_SERIAL:-$(adb devices | awk 'NR>1 && $2=="device"{print $1; exit}')}
    case "$dev" in *:*) ip=${dev%%:*} ;; *) ip=$(adb -s "$dev" shell "ip -4 addr show wlan0 2>/dev/null | grep -o 'inet [0-9.]*' | awk '{print \$2}'" | tr -d '\r') ;; esac
    [ -n "$ip" ] || { echo "(!) Не нашёл IP колонки — выключите «Откликаться на слово активации» вручную"; return 1; }
    export ADB_DEVICE="$dev"
    PANEL_URL="https://$ip:8080"
    COOKIE=$(cookie_forge "$ip") || { echo "(!) Не вышло сковать куку панели (нет python3-cryptography?) — выключите активацию вручную"; return 1; }
    WAKE_WAS=$(panel_api GET /api/state | python3 -c "import json,sys; print(json.load(sys.stdin)['settings']['wake_enabled'])" 2>/dev/null) || WAKE_WAS=""
    if [ "$WAKE_WAS" = "True" ] || [ "$WAKE_WAS" = "true" ]; then
        panel_api PUT /api/settings '{"wake_enabled":false}' >/dev/null && echo "— отклик на слово активации выключен на время сбора"
    fi
}
wake_restore() {
    if [ "$WAKE_WAS" = "True" ] || [ "$WAKE_WAS" = "true" ]; then
        panel_api PUT /api/settings '{"wake_enabled":true}' >/dev/null && echo "— отклик на слово активации возвращён"
    fi
}
trap wake_restore EXIT INT TERM

mkdir -p "$DS/background" "$DS/raw"
[ -n "$speakers" ] && { wake_off || true; }
# следующий свободный номер блока в каталоге — повторные запуски копят датасет
next_block() {
    n=1
    while [ -e "$1/block_$(printf '%02d' $n).wav" ]; do n=$((n + 1)); done
    echo "$n"
}
for speaker in $(printf '%s' "$speakers" | tr ',' ' '); do
    for phrase in $(printf '%s' "$phrases" | tr ',' ' '); do
        pslug=$(slug "$phrase"); sslug=$(slug "$speaker")
        for mode in normal whisper; do
            count=$normal; [ "$mode" = whisper ] && count=$whisper
            [ "$count" -gt 0 ] || continue
            n_blocks=$(( (count + 9) / 10 ))
            i=0
            while [ $i -lt $n_blocks ]; do
                i=$((i + 1))
                n_prompts=$(( count / n_blocks )); [ $i -eq $n_blocks ] && n_prompts=$(( count - n_prompts * (n_blocks - 1) ))
                secs=$(( n_prompts * 4 + 5 ))
                out="$DS/$pslug/$sslug/$mode"
                mkdir -p "$out"
                block=$(next_block "$out")
                printf '\n=== %s / %s / %s: блок %d (%d фраз) ===\n' "$speaker" "$phrase" "$mode" "$block" "$n_prompts"
                printf 'Говорите слово «%s»%s сразу после сигнала.\n' "$phrase" "$([ $mode = whisper ] && echo ' ШЁПОТОМ')"
                record_block "$secs" "$DS/raw/t${pslug}_${sslug}_${mode}_${block}.times"
                wav_rel="$out/block_$(printf '%02d' $block).wav"
                adb pull $TMPDEV/rec.wav "$wav_rel" >/dev/null
                printf '%s %s %s %s\n' "$pslug" "$sslug" "$mode" "$block" "$wav_rel" > "$DS/raw/t${pslug}_${sslug}_${mode}_${block}.meta"
            done
        done
    done
done

if [ "$bg_min" -gt 0 ] && [ -n "$speakers" ]; then
    printf '\n=== Фон комнаты: %d мин тишины (можно выйти из комнаты) ===\n' "$bg_min"
    secs=$((bg_min * 60))
    adb shell "arecord -q -D single_plugin -f S16_LE -r 16000 -c 1 -t wav -d $secs $TMPDEV/rec.wav"
    adb pull $TMPDEV/rec.wav "$DS/background/bg_$(date +%H%M).wav" >/dev/null
fi
adb shell "rm -f $TMPDEV/rec.wav"

if [ -n "$speakers" ]; then
    python3 kws/collect_mark.py --ds "$DS"
    echo
    echo "Датасет: $DS — размечен (onset-ы уточнены по энергии)."
    echo "Дальше: python3 kws/train_capsule.py --ds $DS --phrase «Джарвис» --out out_capsule"
fi

# ---- голосовые слепки «Люди»: колонка сама пишет ~5 с речи и считает слепок ----
if [ -n "$bio" ]; then
    { [ -n "$PANEL_URL" ] || wake_off; } || true   # нужна кука панели; заодно и активация не мешает
    for person in $(printf '%s' "$bio" | tr ',' ' '); do
        printf '\n=== Слепок «%s» ===\n' "$person"
        printf 'После писка говорите в колонку обычным голосом (~5 сек): имя, пару фраз о себе.\n'
        play_cue
        sleep 1
        res=$(panel_api POST /api/bio "{\"name\":\"$person\"}")
        ok=$(printf '%s' "$res" | python3 -c "import json,sys; d=json.load(sys.stdin); print(d.get('ok', 'false'))" 2>/dev/null || echo false)
        if [ "$ok" = "True" ]; then
            n=$(printf '%s' "$res" | python3 -c "import json,sys; print(json.load(sys.stdin)['voiceprint']['samples'])")
            printf '✓ образец записан, у «%s» теперь образцов: %s\n' "$person" "$n"
        else
            err=$(printf '%s' "$res" | python3 -c "import json,sys; print(json.load(sys.stdin).get('error',''))" 2>/dev/null || true)
            printf '✗ не получилось: %s\n' "${err:-неизвестная ошибка (у колонки не должно идти ничего в этот момент)}"
        fi
    done
    echo
    echo "Слепки записаны — проверьте вкладку «Люди» в панели."
fi
adb shell "rm -f $TMPDEV/cue.wav"
