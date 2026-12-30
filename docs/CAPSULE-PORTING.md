# VkJarvice: технические заметки порта на VK Капсулу

Форк [YaJarvis](https://github.com/newfpv/YaJarvis) (upstream-коммит 165a92d) для
большой VK Капсулы (Capsule-14/15, Rockchip RK3308). Материал: вики
[LibreCapsula](https://librecapsula.github.io/) + распакованный OTA 44.90 + полная
диагностика живой платы (Capsule-15, RK3308B, glibc 2.33, Buildroot 2022.11.1).

## Железо, на которое опирается порт (замерено на плате)

| Параметр | Значение | Следствие |
|---|---|---|
| SoC | RK3308B, 4×A35 @1104 МГц (userspace-governor) | сборка aarch64-musl; частота закреплена |
| RAM | 239 МБ total, ~134 МБ available при живом стоке | jarvisd рядом со стоком |
| `/data` | ext2 **без журнала**, 78 МБ свободно | sync перед ребутом обязателен |
| Микрофон | ALSA-PCM `single_plugin` 16k/моно/S16 — полный VQE стока (SAEC+athena+speex), dsnoop-шаринг | захват arecord'ом параллельно Марусе — доказано 4 тестами |
| Вывод | `default` = plug→softvol→dmix(hw:0,0, 48k/2ch); PA-синки master→awsm-кроссовер | голос aplay -D default; музыка через PA |
| LED | `/sys/class/leds/led1..39` (36 кольцо IS31FL3236 + 3 AW2013), триггеры гасит сток (S59) | монохромное кольцо через sysfs |
| Кнопки | event0 hy46xx_ts, event1 gpio-keys(mute) | фаза 2 |
| Сеть | rtl8821cs 802.11ac, порты стока :80/:8081/:20101 | панель :8080 свободна |
| Init | busybox rcS: /etc/init.d/S??*, overlay `/data/overlay/upper` | S98jarvisd — та же механика, что у adbd джейлбрейка |

## Изменения относительно upstream (минимальные)

1. **`jarvis/station-runtime/src/model.rs`** — модель `capsule` (маркеры
   `rk3308-evb-dmic-pdm-v13`, `rockchip,rk3308`, `rk3308 evb`) + тест.
2. **`jarvis/core/src/audio.rs`**:
   - `Mic::serve_capsule()` — микрофон капсулы: `arecord -D single_plugin -t raw -f S16_LE
     -r 16000 -c 1`, stdout → кадры по 10 мс (320 отсчётов) → `publish()`. Рестарт по падению —
     штатный цикл `run()` (3 с). Замена механизма vqe_tap/сокета — перехват quasar не нужен.
   - `capsule()` — определение модели для гейтов.
   - `Mic::why()` — короткая диагностика для капсулы (без vqe-сокетных хинтов).
   - Вывод НЕ менялся: `bypass_pcm()` на капсуле возвращает None (у стока в asound.conf
     перенос строки перед `{`, парсер pcm_block его не ест) → aplay играет в `default`
     (plug→softvol→dmix) — громкость голоса следует штатному Master. Дакинг отключён
     осознанно: музыка капсулы идёт через PulseAudio, Master её не трогает.
3. **`jarvis/core/src/led.rs`** — `capsule_leds()`: led1..36 → кольцо (36 групп, монохром
   «white»), led37..39 (AW2013) не трогаем. RGB-раскладку каналов кольца уточнить на плате
   (фаза 2): сейчас цвет угадывать не пытаемся.
4. **`station/jarvisd.sh`** — `mic_on`: `[ -f "$LAUNCH" ] || return 0` (нет quasar — нечего
   патчить). Остальное деградирует штатно (no-alice/vqe-механика на капсуле не активируется).
5. Сборка: `capsule/build-capsule.sh` (aarch64-musl, zig-обёртки cc/ar для libopus/mlua),
   развёртывание: `capsule/install-to-capsule.sh`. JARVIS_REPO=xroftos/VkJarvice — канал
   обновлений и пинг счётчика смотрят в этот репозиторий (тихо не находят ничего);
   каталог плагинов остаётся апстримным (PLUGINS_REPO) — arm64-плагины совместимы.

## Чего НЕ делаем (и почему)

- LD_PRELOAD/vqe_tap/launchpatch — не нужны: фронтенд стока доступен как ALSA-PCM.
- dmix-cleanup (ключи 1024/5678293 станций) — на капсуле другие ipc-ключи (12345/1027),
  пустой проход безвреден; битые буферы dmix на капсуле не наблюдались.
- Bluetooth/мультирум/кнопки — фаза 2/3 (сток имеет bluetoothd a2dp/avrcp, PA-синки
  call/ring/alarm/snapcast и snapclient/snapserver — заделы для звонков и мультирума).

## Риски открытые

- CPU при живом voice-agent + kws: governor userspace 1104 МГц; замера под нагрузкой нет —
  если слово детектится с лагами, первым делом остановить Марусю (см. PHASE1.md).
- RGB-раскладка кольца неизвестна (монохром — безопасный дефолт).
- OTA стока может прилететь и обновить system — файлы в /data переживают; после OTA
  проверить, что adbd из overlay жив и jarvisd стартует.
