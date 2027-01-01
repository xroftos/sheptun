#!/bin/sh
# Дымовой тест конвейера «сбор → разметка → обучение» без колонки: фейковый adb
# эмулирует запись (тишина + всплески «речи» после подсказок). Проверяет:
#   collect_dataset.sh (структура датасета), collect_mark.py (onset-ы),
#   train_capsule.py (две фразы: чужая → жёсткие негативы) и формат wake.bin (JKWS1).
#   sh kws/tests/test_pipeline.sh   (~1–2 мин, python3 + torch + numpy)
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM
mkdir -p "$work/bin"
cp kws/tests/fake_adb.py "$work/bin/adb"
chmod +x "$work/bin/adb"

mkdir -p "$work/kws"
ln -sf "$(pwd)/kws/collect_dataset.sh" "$work/kws/"
ln -sf "$(pwd)/kws/collect_mark.py" "$work/kws/"
ln -sf "$(pwd)/kws/train_capsule.py" "$work/kws/"
ln -sf "$(pwd)/kws/train.py" "$work/kws/"
cd "$work"

# 1) сбор с «колонки»: два спикера, две фразы, шёпот, фон
DS=dataset PATH="$work/bin:$PATH" sh kws/collect_dataset.sh \
    --speakers "Papa,Mama" --phrases "Jarvis,Marusya" --normal 4 --whisper 2 --bg-min 1 \
    >/dev/null
for f in dataset/Jarvis/Papa/normal/block_01.wav dataset/background/*.wav; do
    [ -f "$f" ] || { echo "FAIL: нет $f"; exit 1; }
done
[ -f dataset/Jarvis/Papa/normal/block_01.json ] || { echo "FAIL: нет json"; exit 1; }

# 2) обучение на целевой фразе (чужая — негативы)
python3 kws/train_capsule.py --ds dataset --phrase Jarvis --out out_test \
    --steps 20 --pool 256 --batch 32 >/dev/null
[ -f out_test/wake.bin ] || { echo "FAIL: нет wake.bin"; exit 1; }

# 3) формат модели
python3 - <<'EOF'
import json, struct, sys
d = open("out_test/wake.bin", "rb").read()
assert d[:5] == b"JKWS1", "не JKWS1"
n = struct.unpack("<I", d[5:9])[0]
hdr = json.loads(d[9:9 + n])
assert hdr["n_mels"] == 40 and len(hdr["thresholds"]) == 10, hdr
assert (len(d) - 9 - n) % 4 == 0 and len(d) < 4 << 20
rep = json.load(open("out_test/report.json", encoding="utf-8"))
assert rep["val_pos"] > 0, "нет отложенных позитивов"
print("OK: конвейер сбор→разметка→обучение→wake.bin работает")
EOF
