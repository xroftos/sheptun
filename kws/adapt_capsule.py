"""Адаптация штатной модели «Джарвис» (wake.bin) к звуку VK Капсулы.

    python kws/adapt_capsule.py          # models/wake.bin → models/wake-capsule.bin

Модель KWS обучена на записях с колонок Яндекса (VQE Яндекса). У Капсулы другой
голосовой фронтенд — ALSA `single_plugin` (SAEC + битформер athena + speex_preprocess),
и его AGC (asr_agc_lvl 25600) держит речь почти в полной шкале. Признаки модели —
log-mel, нормированные на mean/std обучающего корпуса, — из-за этого смещены, и модель
не реагирует на слово с капсулы (пик вероятности 0.14 вместо 0.9+).

Адаптация первого порядка: сдвиг `mean` каждой полосы на измеренный сдвиг спектра
капсульной речи относительно обучающего корпуса. Веса сети и std не меняются.

Сдвиги измерены так (Capsule-15, сток 44.90, запись single_plugin 16 кГц моно):
    1. с капсулы записаны 35 с: 4× «Джарвис» обычным голосом с 1–2 м;
    2. признаки log-mel посчитаны так же, как в jarvis/dsp/src/kws.rs
       (окно Ханна 400, шаг 160, FFT 512, 40 полос HTK 20–7600 Гц);
    3. DELTA[m] = медиана log-мощности речи капсулы по полосе m − mean[m] модели
       (медиана по кадрам, где есть речь).

Проверка на колонке (jarvisd wake-check): до адаптации пик 0.138, ложные срабатывания
нет, слова не ловятся; после — слово ловится с вероятностью 0.90–0.96 (порог
чувствительности 5 — 0.85), фоновые записи без слова дают пик 0.01–0.03.
"""
import json
import struct
import sys
from pathlib import Path

# Измеренный сдвиг log-мощности капсульной речи по 40 полосам (натуральный логарифм).
# Спад к высоким частотам — АЧХ тракта капсулы: у обучения речи низы «тише».
DELTA = [
    12.07, 12.30, 11.44, 10.17, 9.35, 9.40, 9.14, 8.62, 9.02, 9.02,
    8.95, 8.82, 9.10, 8.76, 7.96, 7.83, 7.77, 7.61, 7.47, 7.48,
    7.56, 7.48, 7.10, 6.91, 6.84, 6.74, 6.56, 6.59, 6.41, 6.31,
    6.24, 5.95, 5.89, 5.77, 5.74, 5.69, 5.76, 5.67, 5.24, 5.05,
]

N_MELS = 40


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    src = root / "models" / "wake.bin"
    dst = root / "models" / "wake-capsule.bin"
    data = src.read_bytes()
    if data[:5] != b"JKWS1":
        sys.exit("wake.bin: не тот формат")
    if len(DELTA) != N_MELS:
        sys.exit(f"нужно {N_MELS} сдвигов, а есть {len(DELTA)}")
    n = struct.unpack("<I", data[5:9])[0]
    head = json.loads(data[9 : 9 + n])
    if head["n_mels"] != N_MELS:
        sys.exit(f"модель на {head['n_mels']} полос, сдвиги на {N_MELS}")
    floats = bytearray(data[9 + n :])
    for m in range(N_MELS):
        off = m * 4
        old = struct.unpack_from("<f", floats, off)[0]
        struct.pack_into("<f", floats, off, old + DELTA[m])
    dst.write_bytes(data[: 9 + n] + floats)
    print(f"{dst}: mean сдвинут на {min(DELTA):.2f}…{max(DELTA):.2f} (ln), {len(floats) // 4} весов")


if __name__ == "__main__":
    main()
