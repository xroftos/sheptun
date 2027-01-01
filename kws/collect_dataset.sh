#!/bin/sh
# Сбор датасета слова активации с VK Капсулы через adb — в датасет для kws/train_capsule.py.
#
#   sh kws/collect_dataset.sh --speakers "Папа" --phrases "Джарвис" --normal 12 --whisper 6
#
# Каждый блок = одна непрерывная запись с колонки (arecord -D single_plugin):
# перед каждой фразой колонка проигрывает короткий сигнал-подсказку, вы говорите слово
# (или шепчете) сразу после сигнала. arecord идёт параллельно jarvisd (dsnoop) —
# останавливать Джарвиса не нужно.
#
# Итог: dataset/<фраза>/<спикер>/<normal|whisper>/block_XX.{wav,json}
#       + dataset/background/*.wav   (фон комнаты, тоже с колонки)
# Формат json — как у штатного обучения (kind/events), onset уточняет collect_mark.py.
#
# Требуется: adb (root, колонка в 'device'), python3 на хосте (слаги/маркировка).
set -eu

speakers=""; phrases="Джарвис"; normal=10; whisper=5; bg_min=3
while [ $# -gt 0 ]; do
    case "$1" in
    --speakers) speakers=$2; shift 2 ;;
    --phrases)  phrases=$2; shift 2 ;;
    --normal)   normal=$2; shift 2 ;;
    --whisper)  whisper=$2; shift 2 ;;
    --bg-min)   bg_min=$2; shift 2 ;;
    *) echo "неизвестный аргумент: $1" >&2; exit 1 ;;
    esac
done
[ -n "$speakers" ] || { echo "укажи --speakers \"Имя1,Имя2\""; exit 1; }
command -v adb >/dev/null 2>&1 || { echo "нет adb"; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "нет python3"; exit 1; }
command -v awk >/dev/null 2>&1 || { echo "нет awk"; exit 1; }
state=$(adb get-state 2>/dev/null) || { echo "adb не видит колонку"; exit 1; }
[ "$state" = "device" ] || { echo "adb в состоянии '$state'"; exit 1; }

DS=${DS:-dataset}
TMPDEV=/data/local/tmp
slug() { printf '%s' "$1" | python3 -c "import sys,re,unicodedata;s=sys.stdin.read();s=re.sub(r'[^\\w ]',' ',unicodedata.normalize('NFKD',s));print('_'.join(s.split()) or 'x')"; }

# сигнал-подсказка: два тона 660/880 Гц по 0.15 с — услышно и не похоже на речь
[ -f kws/cue.wav ] || python3 - <<'EOF'
import math, struct, wave
sr = 16000
frames = []
for f, ms in ((660, 150), (880, 150)):
    n = sr * ms // 1000
    frames += [int(12000 * math.sin(2 * math.pi * f * i / sr)) for i in range(n)]
    frames += [0] * (sr // 20)
with wave.open("kws/cue.wav", "w") as w:
    w.setnchannels(1); w.setsampwidth(2); w.setframerate(sr)
    w.writeframes(struct.pack("<%dh" % len(frames), *frames))
EOF
adb push kws/cue.wav $TMPDEV/cue.wav >/dev/null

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
        adb shell 'aplay -q '"$TMPDEV"'/cue.wav' >/dev/null 2>&1
        now=$(date +%s)
        echo "$((now - t0)).0 $n" >> "$2"
        n=$((n + 1))
        sleep 4
    done
    wait $ADBPID
}

mkdir -p "$DS/background" "$DS/raw"
block=0
for speaker in $(printf '%s' "$speakers" | tr ',' ' '); do
    for phrase in $(printf '%s' "$phrases" | tr ',' ' '); do
        pslug=$(slug "$phrase"); sslug=$(slug "$speaker")
        for mode in normal whisper; do
            count=$normal; [ "$mode" = whisper ] && count=$whisper
            [ "$count" -gt 0 ] || continue
            n_blocks=$(( (count + 9) / 10 ))
            i=0
            while [ $i -lt $n_blocks ]; do
                block=$((block + 1)); i=$((i + 1))
                n_prompts=$(( count / n_blocks )); [ $i -eq $n_blocks ] && n_prompts=$(( count - n_prompts * (n_blocks - 1) ))
                secs=$(( n_prompts * 4 + 5 ))
                out="$DS/$pslug/$sslug/$mode"
                mkdir -p "$out"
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

if [ "$bg_min" -gt 0 ]; then
    printf '\n=== Фон комнаты: %d мин тишины (можно выйти из комнаты) ===\n' "$bg_min"
    secs=$((bg_min * 60))
    adb shell "arecord -q -D single_plugin -f S16_LE -r 16000 -c 1 -t wav -d $secs $TMPDEV/rec.wav"
    adb pull $TMPDEV/rec.wav "$DS/background/bg_$(date +%H%M).wav" >/dev/null
fi
adb shell "rm -f $TMPDEV/rec.wav $TMPDEV/cue.wav"

python3 kws/collect_mark.py --ds "$DS"
echo
echo "Датасет: $DS — размечен (onset-ы уточнены по энергии)."
echo "Дальше: python3 kws/train_capsule.py --ds $DS --phrase «Джарвис» --out out_capsule"
