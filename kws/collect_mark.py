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
TONE_LO, TONE_HI = 560, 960          # полоса писка (660/880 Гц)
# Писк в записи часто клиппирован (динамик в упор к микрофону): гармоники
# расплёскивают спектр, тон-доля падает до ~0.34. Порог 0.2 отбирает писк
# (речь редко держит чистый тон так долго), громкость 0.06 — отсекает шёпот.
BEEP_RMS, BEEP_TONE = 0.06, 0.15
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


def find_beeps(x):
    """Моменты писков в записи (по чистому тону в полосе 560–960 Гц)."""
    rms = frames_rms(x)
    n = len(rms)
    spec = np.abs(np.fft.rfft(x[: n * FRAME].reshape(n, FRAME) * np.hanning(FRAME), axis=1))
    freqs = np.fft.rfftfreq(FRAME, 1 / SR)
    band = (freqs >= TONE_LO) & (freqs <= TONE_HI)
    tone_share = spec[:, band].max(1) / (spec.sum(1) + 1e-9)
    is_beep = (rms > BEEP_RMS) & (tone_share > BEEP_TONE)
    groups = []  # [start_frame, end_frame)
    for i, v in enumerate(is_beep):
        if v and (not groups or i - groups[-1][1] > 4):  # пауза между тонами до 120 мс
            groups.append([i, i + 1])
        elif v:
            groups[-1][1] = i + 1
    # реверберация расщепляет один писк на группы — сливаем всё в пределах 0.6 с
    merged = []
    for g in groups:
        if merged and g[0] - merged[-1][1] < int(0.6 * SR / FRAME):
            merged[-1][1] = max(merged[-1][1], g[1])
        else:
            merged.append(g)
    groups = merged
    # валидный писк: 0.09–0.6 с длиной (два тона по 0.15 с + допуск)
    return [(g[0] * FRAME, g[1] * FRAME) for g in groups
            if 0.09 <= (g[1] - g[0]) * FRAME / SR <= 0.6 and (g[1] - g[0]) >= 3]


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
    marked = missed = no_beep = 0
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
        beeps = find_beeps(x)
        if not beeps:
            no_beep += 1
            print(f"!! {wav_rel}: писков не найдено — блок пропущен")
            continue
        # паринг строго по порядку: i-я реплика из журнала = i-й найденный писк.
        # Расхождение > 3.5 с (задержка adb + наш пропуск) — фраза пропущена,
        # а не притянута к чужому пику (иначе мусорные события).
        events = []
        for i, t in enumerate(logged):
            if i >= len(beeps):
                missed += 1
                print(f"  !! {wav_rel}: писк для реплики {i+1} не найден — фраза пропущена")
                continue
            b0, b1 = beeps[i]
            if abs(b0 / SR - t) > 3.5:
                missed += 1
                print(f"  !! {wav_rel}: писк {i+1} далеко от журнала ({b0/SR:.1f} vs {t}) — пропущена")
                continue
            t0 = onset(x, rms, floor, b1 / SR + SPEAK_FROM, b0 / SR + SPEAK_TO)
            if t0 is None:
                missed += 1
                continue
            events.append({"type": "prompt", "t": round(t0 / SR + a.offset, 2), "block": int(block)})
            marked += 1
        json.dump({"kind": slug, "events": events},
                  open(wav_path[:-4] + ".json", "w", encoding="utf-8"), ensure_ascii=False)
        print(f"{wav_rel}: писков {len(beeps)} (журнал {len(logged)}), фраз размечено {len(events)}")
    print(f"размечено фраз: {marked}, пропущено (речь не найдена): {missed}, блоков без писка: {no_beep}")
    if marked == 0:
        raise SystemExit("не размечено ни одной фразы — проверь записи/подсказки")


if __name__ == "__main__":
    main()
