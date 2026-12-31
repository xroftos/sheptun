# VkJarvice — Джарвис на VK Капсуле

Порт голосового ассистента [YaJarvis](https://github.com/newfpv/YaJarvis) на большую
VK Капсулу первого поколения (Capsule-14/15, Rockchip RK3308, сток 44.90, ассистент
«Маруся»). Форк с сохранением истории upstream; весь код ассистента — оригинальный
YaJarvis (MIT), изменений в ядре — минимум (см. `docs/CAPSULE-PORTING.md`).

> Статус: **фаза 1 (bring-up)** — слово активации и громкость работают на живой колонке
> (модель слова адаптирована под звук капсулы, громкость — через PulseAudio); проверка —
> по чек-листу `docs/PHASE1.md`.
> Требуется root-доступ (userspace-джейлбрейк [capsula-jb](https://github.com/librecapsula/capsula-userspace-jailbreak))
> и снятый полный бэкап флеша.

## Как это работает

Ключевое отличие от Яндекс Станций: на Капсуле весь голосовой фронтенд стока —
AEC, битформер, AGC — это ALSA-PCM `single_plugin` (16 кГц/моно/S16), и захват
делится через dsnoop. Поэтому VkJarvice читает микрофон своим `arecord` параллельно
Марусе, без перехвата проприетарных библиотек; слово активации — штатная KWS-модель,
адаптированная под спектр капсульного VQE (`models/wake-capsule.bin`,
`kws/adapt_capsule.py`). Громкость: настоящий регулятор Капсулы — синк PulseAudio
`master` (AlSA Master там — всего 3 ступени на −2,12 дБ), поэтому «громкость колонки»
ходит в PA через `pactl`, а голос Джарвиса играет напрямую в dmix `plug:playback`
с программным уровнем синка. Музыка — через PulseAudio с штатным awsm-кроссовером.
LED-кольцо — sysfs. Автозапуск — `S98jarvisd` в overlay `/data/overlay/upper` (механизм
джейлбрейка). Web-панель — `http://<IP-капсулы>:8080`.

## Сборка

```sh
# нужно: rustup (stable + aarch64-unknown-linux-musl), zig 0.15.x, node 24, cmake, ninja, zip
npm ci && npm run build:panel          # веб-панель
sh capsule/build-capsule.sh            # jarvisd + supervisor + модели → build/capsule/
```

## Установка на колонку

```sh
sh capsule/install-to-capsule.sh       # через adb: /data/opt/jarvisd + S98 в overlay
adb shell '/data/opt/jarvisd/jarvisd.sh start'   # первый запуск вручную
adb shell 'tail -f /tmp/jarvisd/jarvisd.log'
```

Дальше — `docs/PHASE1.md` (микрофон → слово активации → ответ → панель → автозапуск).
Откат: `jarvisd.sh uninstall` или сброс к заводским.

## Документация

- `docs/PHASE1.md` — чек-лист живой проверки на колонке
- `docs/CAPSULE-PORTING.md` — что изменено и почему, карта железа, риски
- Wiki YaJarvis: <https://docs.neewfpv.com/yajarvis/> (настройка AI-провайдеров, панель)
- Вики LibreCapsula: <https://librecapsula.github.io/> (джейлбрейк, железо капсулы)

## Правила безопасности (флеш капсулы)

- писать только в `/data`; раздел `security` не трогать никогда;
- ext2 без журнала: `sync` перед каждой перезагрузкой, не выдёргивать питание;
- держать полный бэкап (`capsula-jb backup`) до любых экспериментов;
- откат любого вмешательства — сброс к заводским настройкам.

## Благодарности

- [newfpv/YaJarvis](https://github.com/newfpv/YaJarvis) и его авторы — вся кодовая база
  ассистента (см. `CREDITS.md`).
- [LibreCapsula](https://github.com/librecapsula) — джейлбрейк и документация капсулы.

Лицензия — MIT, как у upstream (`LICENSE`, `LICENSES/`).
