"""Обучение детектора слова активации на датасете, собранном с капсулы (collect_dataset.sh).

    python3 kws/train_capsule.py --ds dataset --phrase "Джарвис" --out out_capsule

Чем отличается от штатного train.py:
- датасет — собственный: несколько членов семьи × обычный голос и шёпот × несколько фраз;
- mean/std считаются по капсульным записям — доменный сдвиг уходит сам (adapt_capsule
  больше не нужен, если обучаем с нуля на своём датасете);
- шёпот: тихие записи усиливаются (--whisper-db, по умолчанию +12 дБ) и идут позитивами;
- другие фразы из датасета — жёсткие негативы (похожие слова) и источник синт-негативов;
- синтетика строится из собственных записей слова (без --synth-папки): слово вырезается
  и подмешивается в фон комнаты, как augment_synth;
- фон — записи background/ из датасета.

Выход: out/wake.bin (JKWS1) + report.json — как у train.py. Для капсулы: пересобрать
(модель вшита в бинарник: models/wake-capsule.bin → sh capsule/build-capsule.sh) или
использовать как исходник для дообучения плагина.
"""
import argparse, glob, json, math, os, shutil, subprocess, sys, wave

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from train import SR  # noqa: E402  (формат и признаки — один в один с train.py)


def read_wav(path):
    with wave.open(path) as w:
        assert w.getframerate() == SR and w.getsampwidth() == 2, path
        x = np.frombuffer(w.readframes(w.getnframes()), "<i2").astype(np.float32) / 32768
        if w.getnchannels() > 1:
            x = x.reshape(-1, w.getnchannels()).mean(1)
    return x


def write_wav(path, x):
    x = np.clip(x, -1, 1)
    with wave.open(path, "w") as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(SR)
        w.writeframes((x * 32768).astype("<i2").tobytes())


def slug(s):
    import re, unicodedata
    s = re.sub(r"[^\w ]", " ", unicodedata.normalize("NFKD", s))
    return "_".join(s.split()) or "x"


def main():
    ap = argparse.ArgumentParser(formatter_class=argparse.RawDescriptionHelpFormatter, description=__doc__)
    ap.add_argument("--ds", default="dataset")
    ap.add_argument("--phrase", required=True, help="целевая фраза (как называли при сборе)")
    ap.add_argument("--out", default="out_capsule")
    ap.add_argument("--whisper-db", type=float, default=12.0, help="усиление шёпота, дБ (0 — выключить)")
    ap.add_argument("--steps", type=int, default=6000)
    ap.add_argument("--batch", type=int, default=128)
    ap.add_argument("--pool", type=int, default=16000)
    ap.add_argument("--hard", default="", help="папка ложных срабатываний (*.wav) — жёсткие негативы")
    ap.add_argument("--all", action="store_true", help="учить на всех записях (без отложенных)")
    ap.add_argument("--keep-work", action="store_true", help="не удалять рабочую папку")
    a = ap.parse_args()

    target = slug(a.phrase)
    ds = a.ds
    work = os.path.join(a.out, "work")
    rec = os.path.join(work, "rec")
    syn_pos = os.path.join(work, "synth", "s", "pos")
    syn_neg = os.path.join(work, "synth", "s", "neg")
    bg = os.path.join(work, "bg")
    for d in (rec, syn_pos, syn_neg, bg):
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d, exist_ok=True)

    sessions = sorted(glob.glob(os.path.join(ds, target, "*", "*", "block_*.json")))
    others = sorted(glob.glob(os.path.join(ds, "*", "*", "*", "block_*.json")))
    others = [p for p in others if p not in sessions]
    bgs = sorted(glob.glob(os.path.join(ds, "background", "*.wav")))
    if not sessions:
        raise SystemExit(f"в {ds} нет сессий фразы «{a.phrase}» (искал {ds}/{target}/*/*/block_*.json).\n"
                         f"Сначала собери датасет: sh kws/collect_dataset.sh")
    print(f"фраза «{a.phrase}»: {len(sessions)} блоков, другие фразы: {len(others)}, фон: {len(bgs)}")

    # 1) rec/: своя фраза → kind "jarvis" (позитивы, MIL); шёпот усиливаем
    pos_words, neg_words = [], []
    for block_no, jf in enumerate(sessions):
        meta = json.load(open(jf, encoding="utf-8"))
        wav = jf[:-5] + ".wav"
        mode = jf.split(os.sep)[-2]
        x = read_wav(wav)
        if mode == "whisper" and a.whisper_db:
            x = (x * 10 ** (a.whisper_db / 20)).clip(-1, 1)
        name = f"b{block_no:02d}"
        write_wav(os.path.join(rec, name + ".wav"), x)
        json.dump({"kind": "jarvis", "events": meta["events"]},
                  open(os.path.join(rec, name + ".json"), "w", encoding="utf-8"), ensure_ascii=False)
        for e in meta["events"]:
            t = e["t"]
            w = x[int((t - 0.2) * SR): int((t + 1.1) * SR)]   # слово целиком
            if len(w) > SR // 3 and np.abs(w).max() > 0.02:
                pos_words.append((mode, w))

    # 2) другие фразы → жёсткие негативы (kind ≠ jarvis/background → neg_look)
    for jf in others:
        meta = json.load(open(jf, encoding="utf-8"))
        if meta["kind"] == target:
            continue
        x = read_wav(jf[:-5] + ".wav")
        name = "o" + os.path.basename(jf)[: -5].replace("/", "_")
        write_wav(os.path.join(rec, name + ".wav"), x)
        json.dump({"kind": "other", "events": meta["events"]},
                  open(os.path.join(rec, name + ".json"), "w", encoding="utf-8"), ensure_ascii=False)
        for e in meta["events"]:
            w = x[int((e["t"] - 0.2) * SR): int((e["t"] + 1.1) * SR)]
            if len(w) > SR // 3 and np.abs(w).max() > 0.02:
                neg_words.append(w)

    # 3) фон
    for p in bgs:
        shutil.copy(p, os.path.join(bg, os.path.basename(p)))

    # 4) синтетика из своих слов: load_synth берёт <root>/<any>/pos|neg/*.wav
    for i, (mode, w) in enumerate(pos_words):
        write_wav(os.path.join(syn_pos, f"pos_{mode}_{i:03d}.wav"), w[: int(2.3 * SR)])
    for i, w in enumerate(neg_words):
        write_wav(os.path.join(syn_neg, f"neg_{i:03d}.wav"), w[: int(2.3 * SR)])
    if not glob.glob(os.path.join(syn_pos, "*.wav")):
        raise SystemExit("не вырезалось ни одного слова — проверь разметку (collect_mark.py)")

    print(f"rec: {len(sessions)} блоков (позитивы), {len(others)} чужих фраз (негативы), "
          f"слов вырезано: {len(pos_words)} (шёпот {sum(1 for m, _ in pos_words if m == 'whisper')}), "
          f"чужих слов {len(neg_words)}, фон {len(bgs)}")

    # 5) запуск штатного обучения (train.py) на собранном рабочем датасете
    cmd = [sys.executable, os.path.join(HERE, "train.py"),
           "--rec", rec, "--synth", os.path.join(work, "synth"), "--out", a.out,
           "--steps", str(a.steps), "--batch", str(a.batch), "--pool", str(a.pool)]
    if bgs:
        cmd += ["--bg", bg]
    if a.hard:
        cmd += ["--hard", a.hard]
    if a.all:
        cmd += ["--all"]
    print(">>", " ".join(cmd), flush=True)
    rc = subprocess.call(cmd)
    if rc == 0 and os.path.isfile(os.path.join(a.out, "wake.bin")):
        json.dump({"phrase": a.phrase, "whisper_db": a.whisper_db, "sessions": len(sessions),
                   "pos_words": len(pos_words), "neg_words": len(neg_words)},
                  open(os.path.join(a.out, "dataset.json"), "w", encoding="utf-8"),
                  ensure_ascii=False, indent=1)
        print(f"\nготово: {a.out}/wake.bin — модель «{a.phrase}» на вашем голосе семьи.")
    if not a.keep_work:
        shutil.rmtree(work, ignore_errors=True)
    sys.exit(rc)


if __name__ == "__main__":
    main()
