"""Разметка записей собранного датасета: находит писк в записи → onset речи после него.

    python3 kws/collect_mark.py --ds dataset

Писк (два тона 660/880 Гц) ищется в самом звуке — по доле энергии в узкой полосе
чистого тона: `adb shell` стартует с задержкой до ~1.5 с, поэтому времена из
`.times` годятся только как ориентир для сопоставления (какой писк какой фразе).

Речь после писка ищется с адаптивным порогом: пол тишины = 20-й перцентиль RMS
всей записи, порог = max(пол×4, 0.004) — обычная речь с 1–2 м (~0.005 rms) тоже
находится, чего фиксированный порог не делал.

Итог — штатный json для обучения:
  {"kind": <слаг фразы>, "events": [{"type": "prompt", "t": ..., "block": N}]}
Штатный нарезчик train.py берёт окно [t-1.2, t+2.3] и смотрит слово в [1.0, 2.3]:
t = onset + 0.2 держит слово в нужном месте окна.
"""
import argparse, glob, json, os, wave

import numpy as np

SR = 16000
FRAME = 480                          # 30 мс
TONE_LO, TONE_HI = 560, 960          # полоса писка (660/880 Гц) — не используется, см. find_beep_near
# Писк ищется по громкости: тон-доля клиппированного писка плывёт. Порог 0.07 —
# под уменьшенный писк (rms ~0.10-0.15), пауза между двумя тонами писка (до 90 мс)
# не должна рвать его на части. Речь обычно тише и начинается позже.
BEEP_RMS, BEEP_PEAK = 0.07, 0.10
SPEAK_FROM, SPEAK_TO = 0.1, 3.2      # окно поиска речи после конца писка, с


def read_wav(path):
    with wave.open(path) as w:
        assert w.getframerate() == SR and w.getsampwidth() == 2, path
        x = np.frombuffer(w.readframes(w.getnframes()), "<i2").astype(np.float32) / 32768
        if w.getnchannels() > 1:
            x = x.reshape(-1, w.getnchannels()).mean(1)
    return x


def frames_rms(x):
    n = len(x) // FRAME
    return np.sqrt((x[: n * FRAME].reshape(n, FRAME) ** 2).mean(1))


def find_beep_near(rms, t, tol_before=1.0, tol_after=2.5):
    """Писк рядом с журнальным временем t (adb-задержка до ~1.5 с).

    Ищем по громкости: первый всплеск кадров > BEEP_RMS в окне
    [t-tol_before, t+tol_after], сгруппированный с допуском паузы 90 мс
    (пауза между двумя тонами писка). Валидный писк: охват 0.15–0.7 с,
    пик > BEEP_PEAK. Возвращает (start_sample, end_sample) или None.
    """
    a = max(0, int((t - tol_before) * SR) // FRAME)
    b = min(len(rms), int((t + tol_after) * SR) // FRAME)
    gap = 0
    start = None
    last = None
    peak = 0.0
    for i in range(a, b):
        if rms[i] > BEEP_RMS:
            if start is None:
                start, peak = i, 0.0
            last = i
            gap = 0
            peak = max(peak, rms[i])
        elif start is not None:
            gap += 1
            if gap > 3:  # пауза > 90 мс — группа закончилась
                span = (last - start + 1) * 0.03
                if 0.15 <= span <= 0.7 and peak > BEEP_PEAK:
                    return (start * FRAME, (last + 1) * FRAME)
                start = None
    if start is not None:
        span = (last - start + 1) * 0.03
        if 0.15 <= span <= 0.7 and peak > BEEP_PEAK:
            return (start * FRAME, (last + 1) * FRAME)
    return None


def onset(x, rms, floor, from_s, to_s):
    """Первый кадр речи (3 громких кадра подряд) в окне, отсчёт от начала x."""
    a, b = int(from_s * SR // FRAME), min(int(to_s * SR // FRAME), len(rms))
    loud = rms[a:b] > max(floor * 4, 0.004)
    run = 0
    for i, v in enumerate(loud):
        run = run + 1 if v else 0
        if run >= 3:
            return (a + i - 2) * FRAME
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
        rms = frames_rms(x)
        floor = float(np.percentile(rms, 20)) + 1e-4
        logged = [float(l.split()[0]) for l in open(times_path, encoding="utf-8") if l.strip()]
        events = []
        for i, t in enumerate(logged):
            beep = find_beep_near(rms, t)
            if beep is None:
                missed += 1
                print(f"  !! {wav_rel}: писк реплики {i+1} не найден — фраза пропущена")
                continue
            b0, b1 = beep
            t0 = onset(x, rms, floor, b1 / SR + SPEAK_FROM, b0 / SR + SPEAK_TO)
            if t0 is None:
                missed += 1
                continue
            events.append({"type": "prompt", "t": round(t0 / SR + a.offset, 2), "block": int(block)})
            marked += 1
        json.dump({"kind": slug, "events": events},
                  open(wav_path[:-4] + ".json", "w", encoding="utf-8"), ensure_ascii=False)
        print(f"{wav_rel}: журнал {len(logged)}, фраз размечено {len(events)}")
    print(f"размечено фраз: {marked}, пропущено: {missed}")
    if marked == 0:
        raise SystemExit("не размечено ни одной фразы — проверь записи/подсказки")


if __name__ == "__main__":
    main()
