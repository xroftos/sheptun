"""Разметка записей собранного датасета: по таймингам сигналов-подсказок — onset речи.

    python3 kws/collect_mark.py --ds dataset

Читает dataset/raw/*.times + *.meta (фраза-слаг, режим, блок), находит в каждой записи
начало речи после подсказки (окно 0.7–3.0 с, энергия кадров 30 мс) и пишет штатный json
для обучения:  {"kind": <слаг фразы>, "events": [{"type": "prompt", "t": ..., "block": N}]}

Штатный нарезчик train.py берёт окно [t-1.2, t+2.3] и смотрит слово в [1.0, 2.3]:
t = onset + 0.2 держит слово в нужном месте окна.
"""
import argparse, glob, json, os, wave

import numpy as np

SR = 16000
ONSET_FROM, ONSET_TO = 0.7, 3.0     # окно поиска речи после подсказки, с
FRAME = 480                          # 30 мс


def read_wav(path):
    with wave.open(path) as w:
        assert w.getframerate() == SR and w.getsampwidth() == 2, path
        x = np.frombuffer(w.readframes(w.getnframes()), "<i2").astype(np.float32) / 32768
        if w.getnchannels() > 1:
            x = x.reshape(-1, w.getnchannels()).mean(1)
    return x


def onset(x, cue):
    """Начало речи после подсказки: первый кадр, где RMS надёжно выше пола тишины."""
    a, b = int((cue + ONSET_FROM) * SR), min(int((cue + ONSET_TO) * SR), len(x))
    if b - a < SR // 2:
        return None
    seg = x[a:b]
    n = len(seg) // FRAME
    rms = np.sqrt((seg[: n * FRAME].reshape(n, FRAME) ** 2).mean(1))
    floor = np.percentile(rms, 20) + 1e-4
    loud = rms > max(floor * 3, 0.015)          # порог: громкая тишина — тоже тишина
    run = 0
    for i, v in enumerate(loud):                 # речь = 3 громких кадра подряд
        run = run + 1 if v else 0
        if run >= 3:
            return a + (i - 2) * FRAME
    return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ds", default="dataset")
    ap.add_argument("--offset", type=float, default=0.2, help="t = onset + offset (с)")
    a = ap.parse_args()
    marked = missed = 0
    for times_path in sorted(glob.glob(os.path.join(a.ds, "raw", "*.times"))):
        meta_path = times_path[:-6] + ".meta"
        # meta: <слаг фразы> <слаг спикера> <режим> <номер блока> <путь wav>
        slug, _speaker, _mode, block, wav_rel = open(meta_path, encoding="utf-8").read().split()[:5]
        wav_path = os.path.join(a.ds, wav_rel[len(a.ds):].lstrip("/")) if wav_rel.startswith(a.ds) else wav_rel
        if not os.path.isfile(wav_path):
            print(f"!! нет wav для {times_path}: {wav_rel}")
            continue
        x = read_wav(wav_path)
        events, cues = [], [l.split()[0] for l in open(times_path, encoding="utf-8") if l.strip()]
        for cue in cues:
            t0 = onset(x, float(cue))
            if t0 is None:
                missed += 1
                continue
            events.append({"type": "prompt", "t": round(t0 / SR + a.offset, 2), "block": int(block)})
            marked += 1
        json.dump({"kind": slug, "events": events},
                  open(wav_path[:-4] + ".json", "w", encoding="utf-8"), ensure_ascii=False)
    print(f"размечено фраз: {marked}, пропущено (речь не найдена): {missed}")
    if marked == 0:
        raise SystemExit("не размечено ни одной фразы — проверь записи/подсказки")


if __name__ == "__main__":
    main()
