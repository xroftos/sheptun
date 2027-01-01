#!/usr/bin/env python3
"""Фейковый adb для теста kws/collect_dataset.sh без колонки.

Эмулирует ровно команды коллектора:
  adb get-state                          → device
  adb shell "rm -f ...; arecord ... -d N file" → пишет N-секундный wav: тишина
        + «речь» (шумовые всплески ~0.6 с) каждые 4 с начиная с t=2.0
  adb shell "aplay -q file"              → no-op
  adb shell "mkdir -p ..." | chmod | rm | sync → no-op
  adb push X Y                           → cp X  ~/.fake-device/Y
  adb pull X Y                           → cp ~/.fake-device/X Y
"""
import os, sys, wave

DEV = os.path.expanduser("~/.fake-device")
SR = 16000


def synth(seconds, path):
    import struct
    import numpy as np
    t = np.arange(seconds * SR) / SR
    x = np.random.randn(len(t)).astype(np.float32) * 0.002  # тишина-шум
    k = 0
    while 2.0 + 4.0 * k + 0.9 < seconds:                      # «слово» после подсказки
        a = int((2.0 + 4.0 * k) * SR)
        b = a + int(0.7 * SR)
        f0 = 180 + 60 * (k % 3)                               # разные «голоса»
        s = (np.arange(b - a) / SR)
        x[a:b] = 0.25 * np.sin(2 * np.pi * f0 * s) + 0.18 * np.sin(2 * np.pi * 2 * f0 * s)
        k += 1
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with wave.open(path, "w") as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(SR)
        w.writeframes((np.clip(x, -1, 1) * 32767).astype("<i2").tobytes())


def main():
    args = sys.argv[1:]
    if not args:
        sys.exit(1)
    cmd, rest = args[0], args[1:]
    if cmd == "get-state":
        print("device"); return
    if cmd == "push":
        dst = os.path.join(DEV, rest[1].lstrip("/"))
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        import shutil
        shutil.copy(rest[0], dst); return
    if cmd == "pull":
        import shutil
        shutil.copy(os.path.join(DEV, rest[0].lstrip("/")), rest[1]); return
    if cmd == "shell":
        sh = rest[0]
        if "arecord" in sh:
            d = sh.split("-d ")[1].split()[0]
            out = sh.split()[-1].lstrip("/")
            synth(int(d), os.path.join(DEV, out))
        return
    return


if __name__ == "__main__":
    main()
