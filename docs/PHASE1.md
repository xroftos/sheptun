# Bring-up VkJarvice на VK Капсуле — чек-лист фаз 0/1

Проверено на Capsule-15 (RK3308B, серийный `011…`, слот `_b`, root через capsula-jb).
Все команды выполняются с хоста через `adb` (или по Wi-Fi: `adb connect <IP>:5555`).

## Фаза 0 — хвосты диагностики (5 минут)

Маршрут `plug:playback` уже подтверждён (моно проигралось). Осталось:

```bash
# 1. default-маршрут целиком (asym: plug->softvol->dmix)
adb shell 'flac -d -f -o /tmp/02.wav /usr/share/voice-agent/02_ready.flac && aplay -D default /tmp/02.wav'

# 2. PulseAudio-маршрут с awsm-кроссовером: paplay этой сборки не читает FLAC — сначала в wav
adb shell 'flac -d -f -o /tmp/02.wav /usr/share/voice-agent/02_ready.flac && paplay /tmp/02.wav'

# 3. Автозапуск через overlay — докажет установка S98jarvisd (см. фазу 1, шаг 4):
#    после перезагрузки с установленным S98 в логе должна появиться строка запуска.
```

## Фаза 1 — живой диалог

Установка: `sh installer/install.sh` (файлы → `/data/opt/jarvisd`, автозапуск — хук в S98selfcheck).
Пользовательский путь — только installer/*.sh|ps1; `capsule/install-to-capsule.sh` — дев-инструмент
для локальных сборок.

**1. Запуск вручную и первый лог:**

```bash
adb shell '/data/opt/jarvisd/jarvisd.sh start'
adb shell 'tail -n +1 -f /tmp/jarvisd/jarvisd.log'   # Ctrl+C для выхода
```

Ожидаемое в логе: `микрофон капсулы: arecord -D single_plugin (pid …)` и
`слово активации: распознаватель получает сигнал микрофона` — захват жив.
Строк про vqe_tap/launch.json, «архитектуру распознавателя» и «штатную модель
Алисы/Яндекса» быть не должно — на капсуле эти станционные ветки выключены
(слова активации распознаёт наш собственный kws-движок, модели wake.bin/oww.bin).

**2. Микрофон доставляет звук.** В панели или по процессу:

```bash
adb shell 'pidof arecord'                          # постоянный arecord от jarvisd
adb shell 'cat /tmp/jarvisd/jarvisd.log | grep -c "микрофон"'   # нет рестартов arecord каждые 3 с
adb shell 'arecord -D single_plugin -d 2 /tmp/para.wav && rm /tmp/para.wav'  # параллельный читатель — dsnoop
```

Если arecord jarvisd постоянно перезапускается — см. `docs/CAPSULE-PORTING.md` (раздел рисков).

**3. Панель.** Открыть `http://<IP-капсулы>:8080` (порт стока :80/:8081 занят голосовым агентом,
8080 свободен). Настроить AI-провайдера (ключ), слово активации — стандартное «Джарвис».

**4. Слово активации и ответ.** Сказать слово: кольцо должно отреагировать (LED слушания),
в логе — срабатывание wake, ответ TTS должен звучать через `aplay -D plug:playback`
(напрямую в dmix, мимо фейкового ALSA Master; громкость голоса следует PA-синку `master` —
тому же ручнику, что и у Маруси). Модель слова для капсулы — `wake-capsule.bin`
(адаптация под спектр single_plugin, см. `kws/adapt_capsule.py`).

**4a. Громкость колонки.** Слайдер панели (или «громче/тише») двигает PA-синк: проверить
`adb shell 'PULSE_RUNTIME_PATH=/tmp/pulse-* /usr/bin/pactl get-sink-volume @DEFAULT_SINK@'`
до и после. 5% должны звучать тихо (шкала PA кубическая: 5% ≈ −78 дБ). Один и тот же
синк крутят и приложение Маруси, и панель — конфликтов нет. Если в логе «pactl: …» —
PA недоступен, громкость команд не работает (голос играет по последнему уровню).

**5. Автозапуск.** Перезагрузка: `adb shell 'sync && reboot'`. После загрузки:

```bash
adb shell '/data/opt/jarvisd/jarvisd.sh status'
adb shell 'pidof jarvisd jarvis-supervisor arecord'
```

`status` должен показать «работает», микрофон «подключён»-аналог — живой arecord.
Это одновременно закрывает пункт фазы 0.3 (автозапуск через overlay).

**6. Прогон 24 ч.** Раз в несколько часов:

```bash
adb shell 'free -m | head -2; cat /proc/loadavg; cat /sys/class/thermal/thermal_zone0/temp'
```

Критерии: available не падает монотонно (утечек нет), load < 3, температура < 70 °C.

## Соседство с Марусей

По умолчанию стек Маруси продолжает работать (voice-agent жив). Оба слушают микрофон
параллельно через dsnoop — возможна двойная реакция на «своё» слово активации.
Выключить Марусю при работающем Джарвисе:

```bash
adb shell '/etc/init.d/S97voice-agent.sh stop; /etc/init.d/S97okcall.sh stop'   # +~40 МБ RAM
```

Возврат: `…start`. Интеграция режима «замещение» в конфиг — фаза 2.

## Откат

```bash
adb shell '/data/opt/jarvisd/jarvisd.sh uninstall'   # вычистит всё и перезагрузит
# либо сброс к заводским настройкам (вычистит /data вместе с джейлбрейком)
```
