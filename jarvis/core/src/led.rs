//! Подсветка через /sys/class/leds: светодиоды с цветом в имени («micro:red:ring1») группируются по цвету.
//! Перед своим режимом запоминаем, что горело у Алисы, и потом возвращаем как было.
//!
//! Кольцо живое: «слушаю» — белый свет загорается сразу и дышит; «думаю» — бирюзовый огонёк бежит
//! по кругу; «говорю» — фиолетовый свет вспыхивает в такт голосу.

use crate::settings::LedSettings;
use crate::stopwatch::Light as StopwatchLight;
use std::{
    collections::{BTreeMap, HashMap},
    f64::consts::PI,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Mode {
    #[default]
    Off,
    Listening,
    Thinking,
    Speaking,
    Alarm,
    Error,
    Bluetooth,
}

impl Mode {

    pub fn name(self) -> &'static str {
        match self {
            Mode::Off => "",
            Mode::Listening => "listening",
            Mode::Thinking => "thinking",
            Mode::Speaking => "speaking",
            Mode::Alarm => "alarm",
            Mode::Error => "error",
            Mode::Bluetooth => "bluetooth",
        }
    }
}

#[path = "led_plugin_ring.rs"]
mod plugin_ring;
pub(crate) use plugin_ring::{MAX_TTL_MS, MIN_TTL_MS, plugin_ring_capabilities, plugin_ring_frame, plugin_ring_release};
#[cfg(all(test, unix))]
pub(crate) use tests::{plum_fixture, cleanup_plum_fixture};

struct Chan {
    path: PathBuf,
    color: String, // red | green | blue | white; у часов — имя сегмента
    color_idx: usize,
    max: i64,
    group: usize,
    last: i64,
    trig: String, // штатный триггер ядра (Лайт 2: led_ring_fb), пока кольцом управляет Джарвис — «none»
}

type Rgbw = [f64; 4];

/// RGB-цвет 0..1 (тип раньше жил в led_midi).
pub type Rgb = [f64; 3];
/// Пикселей в виртуальном кольце: плагины и Lite 2 работают с 24 позициями.
pub const RING: usize = 24;
/// Пикселей в кнопке-логотипе (снимок для plugin_feed).
pub const LOGO: usize = 6;

/// Сегменты 4-разрядного сегментного дисплея: цифры a..g по разрядам, затем тире и точки.
const SEGMENTS: [&str; 45] = [
    "a1", "b1", "c1", "d1", "e1", "f1", "g1",
    "a2", "b2", "c2", "d2", "e2", "f2", "g2",
    "a3", "b3", "c3", "d3", "e3", "f3", "g3",
    "a4", "b4", "c4", "d4", "e4", "f4", "g4",
    "h1", "h2", "l1", "l2", "m1", "m2", "p1", "p2", "p3", "p4", "p5",
    "q1", "q2", "q3", "q4", "q5", "deg",
];
type Frame = [u8; SEGMENTS.len()];
const DIGIT_SHAPES: [&str; 10] = ["abcdef", "bc", "abdeg", "abcdg", "bcfg", "acdfg", "acdefg", "abc", "abcdefg", "abcdfg"];

/// Число (громкость) на сегментных часах: до четырёх разрядов, при `right` — прижато вправо.
fn number_frame(value: u32, right: bool, level: u8) -> Frame {
    let mut frame = [0u8; SEGMENTS.len()];
    let text = value.min(100).to_string();
    let start = if right { 4 - text.len() } else { 0 };
    for (i, ch) in text.chars().enumerate() {
        let digit = ch.to_digit(10).unwrap_or(0) as usize;
        for letter in DIGIT_SHAPES[digit].chars() {
            frame[(start + i) * 7 + (letter as u8 - b'a') as usize] = level;
        }
    }
    frame
}

/// Прошедшее время на 4-разрядном дисплее: до часа — `ММ:СС`, от часа — `ЧЧ:ММ`.
pub fn elapsed_digits(pos_s: f64) -> (u8, u8) {
    let s = if pos_s.is_finite() { pos_s.max(0.0).floor() as u64 } else { 0 };
    if s >= 3600 {
        ((s / 3600).min(99) as u8, ((s % 3600) / 60) as u8)
    } else {
        ((s / 60) as u8, (s % 60) as u8)
    }
}

pub struct ClockReading {
    pub hh:u8, pub mm:u8, pub brightness:u8, pub dot:Option<usize>, pub timer:bool, pub preview:bool,
    pub auto_ceiling: u8,
    pub timer_elapsed: Option<Duration>,
}
type ClockSource = Box<dyn Fn() -> Option<ClockReading> + Send + Sync>;

#[derive(Clone, Copy)]
struct Palette {
    listening: Rgbw,
    thinking: Rgbw,
    speaking: Rgbw,
    alarm: Rgbw,
    error: Rgbw,
    bluetooth: Rgbw,
}

impl Palette {
    fn get(&self, m: Mode) -> Rgbw {
        match m {
            Mode::Listening => self.listening,
            Mode::Thinking => self.thinking,
            Mode::Speaking => self.speaking,
            Mode::Alarm => self.alarm,
            Mode::Error => self.error,
            Mode::Bluetooth => self.bluetooth,
            Mode::Off => [0.0; 4],
        }
    }

    fn set(&mut self, m: Mode, c: Rgbw) {
        match m {
            Mode::Listening => self.listening = c,
            Mode::Thinking => self.thinking = c,
            Mode::Speaking => self.speaking = c,
            Mode::Alarm => self.alarm = c,
            Mode::Error => self.error = c,
            Mode::Bluetooth => self.bluetooth = c,
            Mode::Off => {}
        }
    }
}

fn color_idx(name: &str) -> usize {
    match name {
        "red" => 0,
        "green" => 1,
        "blue" => 2,
        _ => 3,
    }
}

/// VK Капсула: светодиоды в sysfs без цвета в имени (просто led1..led39).
fn capsule_leds() -> bool {
    crate::hardware::station_model().id == "capsule"
}

const VOLUME_FRAME_INTERVAL: Duration = Duration::from_millis(20);
const VOLUME_TRANSITION: Duration = Duration::from_millis(220);
const VOLUME_FADE_START: Duration = Duration::from_millis(1200);
const VOLUME_END: Duration = Duration::from_millis(1900);
// Пока Алиса рисует свою шкалу громкости, кольцо Lite 2 не берём (см. `alice_volume`).
const ALICE_VOLUME_END: Duration = Duration::from_millis(1400);

#[derive(Clone, Copy)]
struct VolumeFlash {
    from: f64,
    to: f64,
    started: Instant,
    /// Когда начинает гаснуть и когда гаснет совсем.
    fade: (Duration, Duration),
}

impl VolumeFlash {
    fn new(level: f64, previous: Option<Self>, now: Instant) -> Self {
        let to = level.clamp(0.0, 10.0);
        let from = previous.and_then(|flash| flash.sample(now)).map_or(to, |(level, _)| level);
        Self { from, to, started: now, fade: (VOLUME_FADE_START, VOLUME_END) }
    }

    fn sample(self, now: Instant) -> Option<(f64, f64)> {
        let elapsed = now.saturating_duration_since(self.started);
        let (fade_start, end) = self.fade;
        if elapsed >= end {
            return None;
        }
        let ease = |t: f64| {
            let t = t.clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let blend = ease(elapsed.as_secs_f64() / VOLUME_TRANSITION.as_secs_f64());
        let fade = ease(
            elapsed.saturating_sub(fade_start).as_secs_f64() / (end - fade_start).as_secs_f64(),
        );
        let level = self.from + (self.to - self.from) * blend;
        // загорается сразу, гаснет плавно
        let opacity = 1.0 - fade;
        Some((level, opacity))
    }
}

struct St {
    palette: Palette,
    matrix: ColorMatrix,
    bright_k: f64,
    off: bool,
    stopped: bool,
    chans: Vec<Chan>,
    clock: Vec<Chan>, // сегменты LED-часов: у них своя анимация
    clock_one_based: bool,
    saved: HashMap<PathBuf, i64>,
    idle_overlay: Option<Vec<i64>>,
    mode: Mode,
    until: Option<Instant>,
    groups: usize,
    since: Instant,
    level: f64,
    target: f64,
    hear: f64,
    hear_t: f64,
    frames: u64,
    lvl_at: Instant,
    phase: Mode,
    doa: Option<(f64, Instant)>,
    muted: bool,
    vol_flash: Option<VolumeFlash>,
    /// Куда шагнула громкость: +1 — число справа, −1 — слева (как у Алисы), 0 — по центру справа.
    vol_dir: i64,
    clock_fn: Option<ClockSource>,
    /// Кольцо под музыку, громкость и смену трека рисует прошивка Алисы: Джарвис их не трогает.
    firmware: bool,
    /// Играет музыка самой Алисы: кольцо в это время занято её анимацией.
    firmware_music: bool,
    stopwatch: Option<StopwatchLight>,
    /// Текущее приглушение (1 — как есть).
    dim: f64,
    /// До какого момента штатная Алиса владеет кольцом (в режиме Off не перезаписываем кадр).
    alice_active_until: Option<Instant>,
    midi: Midi,
}

#[derive(Default)]
struct Midi {
    /// Анализатор спектра: кормит plugin_feed, пока плагин держит кольцо.
    meter: crate::music_meter::Meter,
    /// Отсчёт таймера самой Алисы (#291): кольцо в это время не занимаем.
    alice_timer: bool,
    /// Местное время для часов, которые рисует прошивка: по нему видно, что минута сменилась.
    wall_fn: Option<Box<dyn Fn() -> (u8, u8) + Send + Sync>>,
    /// Время, которое было на часах прошивки, когда начался разговор, и пишет ли она ноль перед часом.
    saved_minute: Option<(u8, u8, bool)>,
    /// С какого момента часы Джарвиса выключены (см. `read_clock`).
    hidden_since: std::cell::Cell<Option<Instant>>,
    /// A validated Plum sysfs overlay only; no ownership of clocks or mute LEDs.
    plum_owned: bool,
    plugin_ring: plugin_ring::Ring,
    plum_retry_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug)]
struct ColorMatrix([[f64; 3]; 3]);

impl Default for ColorMatrix {
    fn default() -> Self {
        Self([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])
    }
}

impl ColorMatrix {
    fn is_identity(&self) -> bool {
        const ID: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        self.0
            .iter()
            .zip(ID)
            .all(|(row, id_row)| row.iter().zip(id_row).all(|(a, b)| (a - b).abs() < 1e-9))
    }

    fn parse(raw: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(raw).ok()?;
        let rows = v.get("matrix")?.as_array()?;
        if rows.len() != 3 {
            return None;
        }
        let mut m = [[0.0f64; 3]; 3];
        for (i, row) in rows.iter().enumerate() {
            let cols = row.as_array()?;
            if cols.len() != 3 {
                return None;
            }
            for (j, val) in cols.iter().enumerate() {
                let x = val.as_f64()?;
                if !x.is_finite() {
                    return None;
                }
                m[i][j] = x;
            }
        }
        Some(Self(m))
    }

    fn apply(&self, r: f64, g: f64, b: f64) -> (f64, f64, f64) {
        const GAMMA: f64 = 2.2;
        let (r, g, b) = (r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0));
        if self.is_identity() {
            return (r, g, b);
        }
        let (lr, lg, lb) = (r.powf(GAMMA), g.powf(GAMMA), b.powf(GAMMA));
        let m = &self.0;
        let mut or = (m[0][0] * lr + m[0][1] * lg + m[0][2] * lb).max(0.0);
        let mut og = (m[1][0] * lr + m[1][1] * lg + m[1][2] * lb).max(0.0);
        let mut ob = (m[2][0] * lr + m[2][1] * lg + m[2][2] * lb).max(0.0);
        let peak = or.max(og).max(ob);
        if peak > 1.0 {
            or /= peak;
            og /= peak;
            ob /= peak;
        }
        (or.powf(1.0 / GAMMA), og.powf(1.0 / GAMMA), ob.powf(1.0 / GAMMA))
    }
}

fn shell_color_from_serial(serial: &str) -> Option<&'static str> {
    let b = serial.trim().as_bytes();
    if b.len() == 14 {
        return match b[13] {
            b'G' => Some("gray"),
            b'T' => Some("cyan"),
            b'R' => Some("red"),
            b'B' => Some("blue"),
            b'E' => Some("beige"),
            b'Y' => Some("yellow"),
            b'N' => Some("pink"),
            b'K' => Some("black"),
            b'W' => Some("white"),
            b'C' => Some("copper"),
            b'Z' => Some("green"),
            b'V' => Some("violet"),
            _ => None,
        };
    }
    if b.len() >= 2 && b[0] == b'L' {
        return match b[1] {
            b'B' => Some("beige"),
            b'G' => Some("green"),
            b'K' => Some("pink"),
            b'P' => Some("purple"),
            b'R' => Some("red"),
            b'Y' => Some("yellow"),
            _ => None,
        };
    }
    None
}

fn extract_serial_from_cmdline(cmdline: &str) -> Option<&str> {
    cmdline.split_whitespace().find_map(|tok| {
        tok.strip_prefix("androidboot.serialno=")
            .or_else(|| tok.strip_prefix("androidboot.deviceid="))
    })
}

fn load_color_matrix_from(
    cmdline: &str,
    dt_model: Option<&str>,
    quasar_cfg: Option<&str>,
    ledconfigs_dir: &Path,
) -> ColorMatrix {
    let Some(serial) = extract_serial_from_cmdline(cmdline) else {
        return ColorMatrix::default();
    };
    let Some(color_name) = shell_color_from_serial(serial) else {
        return ColorMatrix::default();
    };
    let b = serial.trim().as_bytes();
    let is_cucumber = dt_model
        .is_some_and(|m| m.trim_matches(['\0', ' ', '\n', '\r']).starts_with("Yandex Cucumber"));
    let is_legacy_lite_serial = b.len() != 14 && b.len() >= 2 && b[0] == b'L';
    if is_cucumber || !is_legacy_lite_serial {
        let cfg_enabled = quasar_cfg
            .is_some_and(|cfg| cfg.contains("colorCorrection") || cfg.contains("ledconfigs"));
        if !cfg_enabled {
            return ColorMatrix::default();
        }
    }
    let path = ledconfigs_dir.join(format!("{color_name}.json"));
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| ColorMatrix::parse(&s))
        .unwrap_or_default()
}

fn load_color_matrix() -> ColorMatrix {
    let Ok(cmdline) = std::fs::read_to_string("/proc/cmdline") else {
        return ColorMatrix::default();
    };
    let dt_model = std::fs::read_to_string("/proc/device-tree/model").ok();
    let quasar_cfg = std::fs::read_to_string("/system/vendor/quasar/quasar.cfg").ok();
    load_color_matrix_from(
        &cmdline,
        dt_model.as_deref(),
        quasar_cfg.as_deref(),
        Path::new("/system/vendor/quasar/ledconfigs"),
    )
}


pub fn gamma_brightness(v: f64, max: i64) -> i64 {
    if v <= 0.0 || max <= 0 {
        return 0;
    }
    let scaled = (v.clamp(0.0, 1.0).powf(2.2) * max as f64).round() as i64;
    if v > 0.004 && scaled == 0 {
        1
    } else {
        scaled.min(max)
    }
}

// Apply the minimum PWM to the pixel, not each component. For example, a
// dim orange [0.05, 0.019, 0.005] used to turn into white [1, 1, 1].
pub(crate) fn rgb_pwm(rgb: [f64; 3]) -> [u8; 3] {
    let peak = rgb.into_iter().fold(0.0, f64::max);
    let level = gamma_brightness(peak, 255);
    if level == 0 { return [0; 3]; }
    rgb.map(|channel| ((channel / peak).powf(2.2) * level as f64).round() as u8)
}

// The RGB framebuffer applies gamma after dimming. A minimum intended for
// white clock segments would quantize most ring colours to zero.
fn is_pro_light(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    (n.starts_with("pickle") || n.starts_with("mini3pro") || n.starts_with("mini3_pro"))
        && ["ring", "logo", "clock"].iter().any(|part| n.contains(part)) && !n.contains("sync")
}

#[test]
fn pro_light_nodes_skip_sync_and_mute() {
    assert!(is_pro_light("pickle:red:ring0"));
    assert!(is_pro_light("mini3pro:clock-a1"));
    assert!(!is_pro_light("pickle:sync:clock-0"));
    assert!(!is_pro_light("pickle:red:mute"));
}

// The Lite 2 has exactly three separately controllable RGB groups. Do not
// generalize the prefix to clocks, mute LEDs or unknown board revisions.
fn plum_channel(name: &str) -> Option<(usize, usize)> {
    let (color, ring) = name.strip_prefix("plum:")?.split_once(':')?;
    let channel = match color { "red"=>0, "green"=>1, "blue"=>2, _=>return None };
    let group = match ring { "ring1"=>0, "ring2"=>1, "ring3"=>2, _=>return None };
    Some((group, channel))
}

// Keep accents on *every* virtual pixel (24 Midi positions -> 3 Plum zones).
// A peak/RMS blend keeps a single kick visible while smooth sustained tones
// retain their brightness. The original music engine still determines colour.
fn plum_project(pixels: &[Rgb; RING]) -> [Rgb; 3] {
    const WIDTH: usize = RING / 3;
    std::array::from_fn(|group| std::array::from_fn(|color| {
        let zone = &pixels[group*WIDTH..(group+1)*WIDTH];
        let peak = zone.iter().map(|p| p[color]).fold(0., f64::max);
        let rms = (zone.iter().map(|p| p[color].powi(2)).sum::<f64>() / WIDTH as f64).sqrt();
        (0.62*peak + 0.38*rms).clamp(0., 1.)
    }))
}

fn ring_factor(dim: f64) -> f64 {
    dim.clamp(0.26, 1.0)
}

/// В темноте автояркость опускается почти до нуля. Для часов это нужно, а разговор и громкость должны
/// остаться видны (#153): RGB-каналы умножаются до гаммы, сегменты часов — после.
const ACTIVE_RING_DIM: f64 = 0.6;
const ACTIVE_CLOCK_DIM: f64 = 0.12;

fn active_dim(dim: f64, floor: f64, active: bool) -> f64 {
    if active { dim.max(floor) } else { dim }
}

#[test]
fn dialog_stays_visible_in_the_dark() {
        let dark = 2.0 / 255.0;
    assert_eq!(active_dim(dark, ACTIVE_RING_DIM, false), dark);
    // яркость 45 % из #153: было 0–1 из 255, при пороге 0,45 — 7–8, и кольцо всё ещё еле видно
    let ring = gamma_brightness(0.45 * active_dim(dark, ACTIVE_RING_DIM, true), 255);
    assert!((12..=20).contains(&ring), "{ring}");
    let segment = clock_brightness(0.72, 255, active_dim(dark, ACTIVE_CLOCK_DIM, true));
    assert!((10..=30).contains(&segment), "{segment}");
    assert_eq!(active_dim(1.0, ACTIVE_RING_DIM, true), 1.0);
}

fn clock_brightness(v: f64, max: i64, dim: f64) -> i64 {
    let raw = gamma_brightness(v, max);
    if raw == 0 { 0 } else { ((raw as f64 * dim).round() as i64).max(1) }
}

pub fn clock_digit_pos(seg: &str, one_based: bool) -> Option<usize> {
    let b = seg.trim_start_matches(['-', '_', ':']).as_bytes();
    if b.len() != 2 || b[0] != b'g' || !b[1].is_ascii_digit() {
        return None;
    }
    let d = (b[1] - b'0') as usize;
    if one_based {
        (1..=4).contains(&d).then(|| d - 1)
    } else {
        (d <= 3).then_some(d)
    }
}

/// 7-сегментная маска цифр HH:MM (`a..g` по 4 разрядам 0..3).
pub fn clock_digits_mask(hh: u8, mm: u8) -> [[bool; 7]; 4] {
    const DIGITS: [[bool; 7]; 10] = [
        [true, true, true, true, true, true, false],   // 0: a,b,c,d,e,f
        [false, true, true, false, false, false, false], // 1: b,c
        [true, true, false, true, true, false, true],   // 2: a,b,d,e,g
        [true, true, true, true, false, false, true],   // 3: a,b,c,d,g
        [false, true, true, false, false, true, true],  // 4: b,c,f,g
        [true, false, true, true, false, true, true],   // 5: a,c,d,f,g
        [true, false, true, true, true, true, true],    // 6: a,c,d,e,f,g
        [true, true, true, false, false, false, false], // 7: a,b,c
        [true, true, true, true, true, true, true],     // 8: a..g
        [true, true, true, true, false, true, true],    // 9: a,b,c,d,f,g
    ];
    let h = hh.min(99);
    let m = mm.min(59);
    [
        DIGITS[(h / 10) as usize],
        DIGITS[(h % 10) as usize],
        DIGITS[(m / 10) as usize],
        DIGITS[(m % 10) as usize],
    ]
}

fn firmware_digits(hh: u8, mm: u8, leading_zero: bool) -> [[bool; 7]; 4] {
    let mut mask = clock_digits_mask(hh, mm);
    if hh < 10 && !leading_zero {
        mask[0] = [false; 7];
    }
    mask
}

fn unix_now() -> Duration {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default()
}

/// Прошивка меняет минуту в начале минуты и рисует цифры поверх нашей анимации.
fn minute_edge(since_epoch: Duration) -> bool {
    let ms = since_epoch.as_millis() % 60_000;
    !(2_000..59_900).contains(&ms)
}

/// Цифры новой минуты прошивка пишет примерно через 0,9 с после её начала (замер на Мини 3, #234).
/// При обычном шаге в 40 мс они успевают мелькнуть, поэтому в эту секунду кадры идут чаще.
fn digits_wait(usual: Duration, since_epoch: Duration) -> Duration {
    let ms = since_epoch.as_millis() % 60_000;
    if (600..1_300).contains(&ms) { usual.min(Duration::from_millis(5)) } else { usual }
}

/// Сколько выключенные часы Джарвиса ещё гасят дисплей, прежде чем отдать его другой программе.
const HIDDEN_CLOCK_RELEASE: Duration = Duration::from_secs(10);

fn clock_seg_lit(seg: &str, one_based: bool, mask: &[[bool; 7]; 4]) -> Option<bool> {
    let b = seg.trim_start_matches(['-', '_', ':']).as_bytes();
    if b.len() != 2 || !b[1].is_ascii_digit() {
        return None;
    }
    let idx = b[0].to_ascii_lowercase().checked_sub(b'a')? as usize;
    if idx >= 7 {
        return None;
    }
    let d = (b[1] - b'0') as usize;
    let pos = if one_based {
        (1..=4).contains(&d).then(|| d - 1)?
    } else {
        (d <= 3).then_some(d)?
    };
    Some(mask[pos][idx])
}

/// Сегменты часов Plum: `a0..g3` (четыре разряда с нуля), как в 4-разрядном номере.
fn plum_segment_index(seg: &str) -> Option<usize> {
    match seg.as_bytes() {
        [part @ b'a'..=b'g', digit @ b'0'..=b'3'] => {
            Some(usize::from(digit - b'0') * 7 + usize::from(part - b'a'))
        }
        _ => None,
    }
}


struct Inner {
    st: Mutex<St>,
    wake: Condvar,
    source: Box<dyn Fn() -> LedSettings + Send + Sync>,
}

pub struct Leds {
    inner: Arc<Inner>,
}

impl Drop for Leds {
    fn drop(&mut self) {
        self.inner.st.lock().unwrap().stopped = true;
        self.inner.wake.notify_all();
    }
}

fn default_palette() -> Palette {
    Palette {
        listening: [0.43, 0.43, 0.43, 0.43],
        thinking: [0.0, 0.43, 0.6, 0.2],
        speaking: [0.2, 0.1, 0.55, 0.3],
        alarm: [1.0, 0.25, 0.0, 0.2],
        error: [0.95, 0.12, 0.12, 0.05],
        bluetooth: [0.15, 0.39, 0.92, 0.05],
    }
}

pub(crate) fn parse_hex(s: &str) -> (f64, f64, f64) {
    let s = s.trim().trim_start_matches('#');
    match u32::from_str_radix(s, 16) {
        Ok(v) if s.len() == 6 => ((v >> 16 & 255) as f64 / 255.0, (v >> 8 & 255) as f64 / 255.0, (v & 255) as f64 / 255.0),
        _ => (1.0, 1.0, 1.0),
    }
}

fn color_rgbw(hex: &str, bright: i64) -> Rgbw {
    let k = bright.clamp(0, 100) as f64 / 100.0;
    let (r, g, b) = parse_hex(hex);
    [r * k, g * k, b * k, r.min(g).min(b) * k]
}

fn color_rgbw_with_matrix(hex: &str, bright: i64, m: &ColorMatrix) -> Rgbw {
    let k = bright.clamp(0, 100) as f64 / 100.0;
    let (r, g, b) = parse_hex(hex);
    let (r, g, b) = m.apply(r, g, b);
    [r * k, g * k, b * k, r.min(g).min(b) * k]
}

pub fn color(hex: &str, bright: i64) -> HashMap<&'static str, f64> {
    let [r, g, b, w] = color_rgbw(hex, bright);
    HashMap::from([("red", r), ("green", g), ("blue", b), ("white", w)])
}

fn palette_of(s: &LedSettings, m: &ColorMatrix) -> Palette {
    Palette {
        listening: color_rgbw_with_matrix(&s.listening, s.brightness, m),
        thinking: color_rgbw_with_matrix(&s.thinking, s.brightness, m),
        speaking: color_rgbw_with_matrix(&s.speaking, s.brightness, m),
        alarm: color_rgbw_with_matrix("#ff4000", s.brightness.max(60), m),
        error: color_rgbw_with_matrix("#ef4444", s.brightness.max(65), m),
        bluetooth: color_rgbw_with_matrix("#2563eb", s.brightness.max(65), m),
    }
}

fn read_int(p: &Path) -> i64 {
    std::fs::read_to_string(p).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(-1)
}

fn write(p: &Path, v: i64) -> bool {
    let mut buf = [0u8; 24];
    let mut cur = std::io::Cursor::new(&mut buf[..]);
    if write!(cur, "{v}").is_err() { return false; }
    let len = cur.position() as usize;
    std::fs::write(p, &buf[..len]).is_ok()
}

impl Chan {
    // -1 means the cache was invalidated. Keep a failed write distinct, so
    // diagnostics can report it and the very next frame retries this segment.
    const FAILED: i64 = -2;

    fn write_segment(&mut self, value: i64, force: bool) {
        if force || self.last != value {
            self.last = if write(&self.path, value) { value } else { Self::FAILED };
        }
    }
}

/// Без Алисы никто не гасит кольцо после загрузки: на Лайт 2 оно остаётся фиолетовым (issue #94),
/// а на Мини 2 синий индикатор на /sys/class/leds/* может оставаться включённым и попасть в st.saved.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn clear_boot_ring() {
    STANDALONE_RING.store(true, std::sync::atomic::Ordering::Release);
    let n = clear_led_framebuffers(Path::new("/sys/class/graphics"), Path::new("/dev"));
    let sys = clear_sysfs_boot_leds(Path::new("/sys/class/leds"));
    if let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) {
        let mut st = inner.st.lock().unwrap();
        st.saved.clear();
        for c in &mut st.chans {
            c.last = -1;
        }
    }
    if n > 0 || sys > 0 {
        log::info!("подсветка: погасил индикатор загрузки (fb={n}, led={sys})");
    }
}

fn clear_sysfs_boot_leds(sys: &Path) -> usize {
    let Ok(dir) = std::fs::read_dir(sys) else { return 0 };
    let mut done = 0;
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().to_lowercase();
        if name.contains("clock") || name.contains("mute") {
            continue;
        }
        if !["red", "green", "blue", "white"].iter().any(|c| name.contains(c)) {
            continue;
        }
        let base = e.path();
        let bright = base.join("brightness");
        if !bright.is_file() {
            continue;
        }
        let trig_path = base.join("trigger");
        if let Ok(raw) = std::fs::read_to_string(&trig_path) {
            let cur = current_trigger(&raw);
            if cur.starts_with("ledfb")
                || cur == "led_ring_fb"
                || (name.starts_with("cucumber:") && raw.contains("ledfb"))
            {
                continue;
            }
            if !matches!(cur, "" | "none") {
                let _ = std::fs::write(&trig_path, "none");
            }
        }
        if std::fs::write(&bright, "0").is_ok() {
            done += 1;
        }
    }
    done
}


/// Мини 3: каналы кольца штатно ведёт ядро через ledfb-logo. Если прошлый запуск завершился с красным
/// кадром «микрофон выключен», триггер остаётся снятым и кольцо горит до перезагрузки (#154).
fn mini3_fb_trigger_fix(name: &str, trigger_raw: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    (!lower.starts_with("cucumber:")
        && lower.contains("logo")
        && !lower.contains("sync")
        && ["red", "green", "blue"].iter().any(|c| lower.contains(c))
        && current_trigger(trigger_raw) == "none"
        && trigger_raw.split_whitespace().any(|t| t == "ledfb-logo"))
        .then_some("ledfb-logo")
}

fn ensure_mini3_triggers(sys: &Path) -> usize {
    let Ok(dir) = std::fs::read_dir(sys) else { return 0 };
    let mut restored = 0;
    for e in dir.flatten() {
        let trig_path = e.path().join("trigger");
        if let Ok(raw) = std::fs::read_to_string(&trig_path)
            && let Some(expected) = mini3_fb_trigger_fix(&e.file_name().to_string_lossy(), &raw)
        {
            let _ = std::fs::write(e.path().join("brightness"), "0");
            restored += usize::from(std::fs::write(&trig_path, expected).is_ok());
        }
    }
    restored
}

/// Вызывать прямо перед выходом из процесса: отдаёт кольцо ядру, чтобы наш кадр не остался гореть.
pub fn release_for_exit() {
    let Some(inner) = GLOBAL.get().and_then(std::sync::Weak::upgrade) else { return };
    let mut st = inner.st.lock().unwrap_or_else(|p| p.into_inner());
    if st.mode == Mode::Off {
        st.finish_idle_overlay();
    } else {
        for c in &mut st.chans {
            write(&c.path, 0);
        }
        st.restore_triggers();
    }
    // Замок не отпускаем: поток подсветки не должен успеть нарисовать ещё один кадр.
    std::mem::forget(st);
}


fn clear_led_framebuffers(sys: &Path, dev: &Path) -> usize {
    let Ok(dir) = std::fs::read_dir(sys) else { return 0 };
    let mut done = 0;
    for e in dir.flatten() {
        let fb = e.file_name();
        let base = e.path();
        let name = std::fs::read_to_string(base.join("name")).unwrap_or_default();
        if !name.to_lowercase().contains("led") || name.trim() == "YNDX LED screen" {
            continue;
        }
        let rows = std::fs::read_to_string(base.join("virtual_size"))
            .ok()
            .and_then(|s| s.trim().split(',').nth(1).and_then(|h| h.trim().parse::<usize>().ok()))
            .unwrap_or(0);
        let stride = read_int(&base.join("stride")).max(0) as usize;
        let bytes = stride * rows;
        // только светодиодные буферы на пару пикселей, экран не трогаем
        if bytes == 0 || bytes > 4096 {
            continue;
        }
        let ok = std::fs::OpenOptions::new()
            .write(true)
            .open(dev.join(&fb))
            .and_then(|mut f| f.write_all(&vec![0u8; bytes]));
        if ok.is_ok() {
            done += 1;
        }
    }
    done
}

fn current_trigger(raw: &str) -> &str {
    raw.split_whitespace().find(|f| f.starts_with('[') && f.ends_with(']')).map(|f| f.trim_matches(['[', ']'])).unwrap_or("")
}

impl StopwatchLight {
    fn pixel(self, now: Instant, index: usize, count: usize) -> [f64; 3] {
        let n = count.max(1);
        match self {
            Self::Paused => {
                if index == 0 || index == n / 2 { [0.65, 0.39, 0.0] } else { [0.0; 3] }
            }
            Self::Running(start) => {
                let t = now.saturating_duration_since(start).as_secs_f64();
                let k = if n == 1 {
                    0.48 + 0.20 * (PI * t).cos()
                } else {
                    // Один оборот за минуту, с плавным переходом между соседними диодами.
                    let d = (t / 60.0 - index as f64 / n as f64 + 0.5).rem_euclid(1.0) - 0.5;
                    let width = (1.3 / n as f64).max(0.06);
                    let span = if d < 0.0 { width } else { width * 2.0 };
                    0.8 * (1.0 - d.abs() / span).max(0.0)
                };
                [0.0, k, 0.83 * k]
            }
        }
    }
}

impl St {
    fn stopwatch_light(&self) -> Option<StopwatchLight> {
        self.stopwatch.filter(|_| !self.off && self.bright_k > 0.0 && !self.muted
            && self.mode == Mode::Off && !self.firmware_music)
    }

    fn available(&self) -> bool {
        !self.chans.is_empty() || !self.clock.is_empty()
    }

    fn read_clock(&self) -> Option<ClockReading> {
        let mut time = self.clock_fn.as_ref()?()?;
        // Часы выключены: гасим дисплей и отпускаем его. Иначе Джарвис вечно затирал бы чёрным
        // часы другой программы, например Pulsar (#223).
        if time.brightness > 0 || time.timer || time.preview || time.timer_elapsed.is_some() {
            self.midi.hidden_since.set(None);
            return Some(time);
        }
        let since = self.midi.hidden_since.get().unwrap_or_else(Instant::now);
        self.midi.hidden_since.set(Some(since));
        (since.elapsed() < HIDDEN_CLOCK_RELEASE).then_some(time)
    }

    fn take_triggers(&mut self) {
        for c in &mut self.chans {
            let tp = c.path.with_file_name("trigger");
            if let Ok(b) = std::fs::read_to_string(&tp) {
                let t = current_trigger(&b);
                if !t.is_empty() && t != "none" {
                    c.trig = t.into();
                    let _ = std::fs::write(&tp, "none");
                }
            }
        }
    }

    fn restore_triggers(&mut self) {
        for c in &mut self.chans {
            if !c.trig.is_empty() {
                let _ = std::fs::write(c.path.with_file_name("trigger"), &c.trig);
                c.trig.clear();
            }
        }
    }

    fn shape_at(
        mode: Mode,
        groups: usize,
        lvl_elapsed: Duration,
        level: f64,
        doa: Option<(f64, Instant)>,
        group: usize,
        t: f64,
    ) -> f64 {
        match mode {
            Mode::Listening => {
                let base = 0.75 + 0.25 * (2.0 * PI * t / 2.8).cos();
                if let Some((deg, at)) = doa
                    && at.elapsed() < Duration::from_secs(4)
                    && groups > 1
                {
                    let target = (deg.rem_euclid(360.0) / 360.0) * groups as f64;
                    let d = (group as f64 - target).abs();
                    let wrap = d.min(groups as f64 - d) / (groups as f64 * 0.5);
                    return (0.25 + 0.75 * (1.0 - wrap).powi(2)) * base;
                }
                base
            }
            Mode::Thinking => {
                let n = groups.max(1) as f64;
                let c = (2.0 * PI * (t * 1.2 - group as f64 / n)).cos();
                0.15 + 0.85 * c.max(0.0).powi(2)
            }
            Mode::Speaking => {
                if lvl_elapsed > Duration::from_millis(400) {
                    0.2 + 0.8 * (2.0 * PI * t * 1.7).sin().max(0.0).powi(3)
                } else {
                    0.3 + 0.7 * level
                }
            }
            Mode::Alarm => 0.25 + 0.75 * (2.0 * PI * t * 2.5).sin().abs(),
            Mode::Error => {
                if (t * 3.0).fract() < 0.45 { 1.0 } else { 0.1 }
            }
            Mode::Bluetooth => 0.25 + 0.75 * (0.5 - 0.5 * (2.0 * PI * t * 0.9).cos()),
            Mode::Off => 0.0,
        }
    }

    /// VK Капсула: раскладка кольца. 36 каналов IS31FL3236 = 12 RGB-пикселей по 3 канала
    /// (`CAPSULE_PIXELS` = 12): пиксель p (с нуля) — каналы led3p+1..led3p+3, внутри
    /// пикселя порядок (G, R, B) (проверено на живой колонке: led25=G, led26=R, led27=B).
    /// Внизу кольца пиксели 8 (справа, led25) и 9 (слева, led28); заливка идёт от них
    /// вверх в обе стороны.
    const CAPSULE_PIXELS: usize = 12;
    /// Цвет кольца Джарвиса — беж (стоковый голубой остаётся у Маруси). [R, G, B].
    const CAPSULE_TINT: [f64; 3] = [0.95, 0.80, 0.50];

    /// Доля канала внутри пикселя (0=G, 1=R, 2=B) → множитель цвета.
    fn capsule_tint(sub: usize) -> f64 {
        match sub {
            1 => Self::CAPSULE_TINT[0],
            0 => Self::CAPSULE_TINT[1],
            _ => Self::CAPSULE_TINT[2],
        }
    }

    /// VK Капсула, режим слушания: кольцо-эквалайзер. `hear` — уровень микрофона 0..1:
    /// от нижних пикселей (led25/led28) заливка расползается вверх в обе стороны,
    /// яркость падает с высотой и слегка мерцает в тон шума; в тишине кольцо едва «дышит».
    fn capsule_listen_shape(hear: f64, hear_t: f64, ch: usize, t: f64) -> f64 {
        let per = 36 / Self::CAPSULE_PIXELS; // каналов на пиксель (3)
        let pixel = ch / per; // 0..11
        let sub = ch % per; // 0 = G, 1 = R, 2 = B
        // Шагов от низа: пиксель 8 — низ справа, 9 — низ слева, дальше вверх по сторонам.
        let k = if pixel <= 8 { 8 - pixel } else { pixel - 9 };
        let elev = k as f64 * 30.0; // 0° — низ, 150° — верх
        let fill = hear.clamp(0.0, 1.0).powf(0.6) * 180.0;
        let lit = ((fill - elev) / 30.0 + 1.0).clamp(0.0, 1.0);
        let grade = 1.0 - 0.35 * k as f64 / 6.0; // выше по кольцу — тусклее
        let flick = 0.85 + 0.15 * (hear_t * 3.0).clamp(0.0, 1.0); // мерцание в тон шума
        let breath = 0.08 + 0.04 * (2.0 * PI * t / 2.8).cos(); // тишина: кольцо едва дышит
        lit.max(breath) * grade * flick * Self::capsule_tint(sub)
    }

    fn clock_shape_at(mode: Mode, one_based: bool, level: f64, hear: f64, seg: &str, t: f64) -> f64 {
        let Some(p) = clock_digit_pos(seg, one_based) else {
            return 0.0;
        };
        let pos = p as f64;
        let inner = p == 1 || p == 2;
        match mode {
            Mode::Thinking => {
                let c = (2.0 * PI * (t * 1.2 - pos / 4.0)).cos();
                0.1 + 0.9 * c.max(0.0).powi(2)
            }
            Mode::Listening | Mode::Speaking => {
                let v = if mode == Mode::Speaking { level } else { hear };
                if inner {
                    let onset = if mode == Mode::Listening { 1.0 } else { (t / 0.2).min(1.0) };
                    onset * (0.2 + 0.8 * (v / 0.35).min(1.0))
                } else {
                    ((v - 0.3) / 0.35).clamp(0.0, 1.0)
                }
            }
            Mode::Alarm | Mode::Error => 0.2 + 0.8 * (2.0 * PI * t * 2.5).sin().abs(),
            Mode::Bluetooth => 0.25 + 0.75 * (0.5 - 0.5 * (2.0 * PI * t * 0.9).cos()),
            Mode::Off => 0.0,
        }
    }

    fn doa_multiplier(doa: Option<(f64, Instant)>, groups: usize, group: usize) -> f64 {
        if let Some((deg, at)) = doa
            && at.elapsed() < Duration::from_secs(4)
            && groups > 1
        {
            let target = (deg.rem_euclid(360.0) / 360.0) * groups as f64;
            let d = (group as f64 - target).abs();
            let wrap = d.min(groups as f64 - d) / (groups as f64 * 0.5);
            0.35 + 0.65 * (1.0 - wrap).powi(2)
        } else {
            1.0
        }
    }

    fn begin_idle_overlay(&mut self) {
        if self.mode == Mode::Off && self.idle_overlay.is_none() {
            self.idle_overlay = Some(self.chans.iter().map(|c| read_int(&c.path)).collect());
            self.take_triggers();
        }
    }

    fn finish_idle_overlay(&mut self) {
        let plugin_owned = self.midi.plugin_ring.lease.take().is_some();
        self.midi.plum_owned = false;
        if let Some(saved) = self.idle_overlay.take() {
            for (c, value) in self.chans.iter_mut().zip(saved) {
                // Firmware can retake an individual trigger between two plugin
                // frames. Never blank or restore over its new hardware owner.
                if plugin_owned && !plugin_ring::detached(c) {
                    c.trig.clear();
                    c.last = -1;
                    continue;
                }
                let val = if c.trig.is_empty() && !STANDALONE_RING.load(std::sync::atomic::Ordering::Acquire) {
                    value.max(0)
                } else {
                    0
                };
                write(&c.path, val);
                c.last = -1;
            }
            self.restore_triggers();
        }
    }

    fn alice_owns_ring(&self, now: Instant) -> bool {
        self.mode == Mode::Off && self.alice_active_until.is_some_and(|until| now < until)
    }

    fn plum_ring(&self) -> bool {
        if self.groups != 3 || self.chans.len() != 9 { return false; }
        let mut seen = [[false;3];3];
        for c in &self.chans {
            let Some((group, color)) = c.path.parent().and_then(Path::file_name)
                .and_then(|n| n.to_str()).and_then(plum_channel) else { return false; };
            if c.group != group || c.color_idx != color || seen[group][color] { return false; }
            seen[group][color] = true;
        }
        seen.into_iter().flatten().all(|v|v)
    }

    /// Acquire only the complete known Lite 2 ring and only its documented
    /// `led_ring_fb`/`none` triggers. Fail before painting if any channel is
    /// missing, unreadable, invalid, or refuses handoff. No new sysfs nodes.
    fn begin_plum_overlay(&mut self) -> bool {
        if self.mode != Mode::Off || !self.plum_ring() { return false; }
        if self.midi.plum_owned && self.idle_overlay.is_some() { return true; }
        let now=Instant::now();
        if self.midi.plum_retry_at.is_some_and(|at| now < at) { return false; }
        // Back off a rejected hardware handoff instead of repeatedly writing.
        self.midi.plum_retry_at=Some(now+Duration::from_secs(2));
        // A temporary volume/mute overlay may still own the ring. Finish it
        // before taking the independently validated music/lamp snapshot.
        self.finish_idle_overlay();
        let mut saved=Vec::with_capacity(9);
        let mut trigger=Vec::with_capacity(9);
        for c in &self.chans {
            let max=read_int(&c.path.with_file_name("max_brightness"));
            let value=read_int(&c.path);
            let Ok(raw)=std::fs::read_to_string(c.path.with_file_name("trigger")) else { return false; };
            let name=current_trigger(&raw);
            if max<=0 || max!=c.max || !(0..=max).contains(&value) || !matches!(name,"none"|"led_ring_fb") {
                return false;
            }
            saved.push(value);
            trigger.push(name.to_owned());
        }
        for (c, name) in self.chans.iter_mut().zip(trigger) {
            if name=="none" { continue; }
            if std::fs::write(c.path.with_file_name("trigger"),"none").is_err() {
                self.restore_triggers();
                return false;
            }
            c.trig=name;
        }
        self.idle_overlay=Some(saved);
        self.midi.plum_owned=true;
        self.midi.plum_retry_at=None;
        true
    }

    // Mini 3 Pro firmwares expose separate RGB brightness nodes instead
    // of a Midi framebuffer. Use only a complete, labelled RGB array.
    fn sysfs_ring(&self) -> bool {
        self.plum_ring() || (!self.chans.is_empty() && self.groups > 0
            && self.chans.iter().any(|c| c.path.parent().and_then(Path::file_name)
                .is_some_and(|s| is_pro_light(&s.to_string_lossy())))
            && (0..3).all(|idx| self.chans.iter().any(|c| c.color_idx == idx)))
    }

    fn supports_ring(&self) -> bool {
        self.sysfs_ring()
    }

    fn paint_sysfs_ring(&mut self, pixels: &[Rgb; RING], brightness: f64) {
        if self.plum_ring() {
            self.paint_plum_zones(plum_project(pixels), brightness);
            return;
        }
        self.begin_idle_overlay();
        for c in &mut self.chans {
            if c.color_idx >= 3 { continue; }
            let pixel = pixels[c.group * pixels.len() / self.groups.max(1) % pixels.len()];
            c.write_segment(gamma_brightness(pixel[c.color_idx] * brightness * self.dim, c.max), false);
        }
    }

    /// The one hardware path used by built-in effects and by permissioned plugin frames.
    fn paint_plum_zones(&mut self, zones: [Rgb; 3], brightness: f64) -> bool {
        if !self.begin_plum_overlay() { return false; }
        self.write_plum_zones(zones, brightness)
    }

    fn write_plum_zones(&mut self, zones: [Rgb; 3], brightness: f64) -> bool {
        let dim = ring_factor(self.dim);
        let mut ok = true;
        for c in &mut self.chans {
            let level = zones[c.group][c.color_idx] * brightness * dim;
            c.write_segment(gamma_brightness(level, c.max), false);
            ok &= c.last != Chan::FAILED;
        }
        if !ok {
            self.finish_idle_overlay();
            self.midi.plum_retry_at = Some(Instant::now() + Duration::from_secs(2));
        }
        ok
    }

    fn next_frame_wait(&self, usual: Duration) -> Duration {
        self.plugin_ring_wait(Instant::now(), usual)
    }

    /// Цвета прошивки → цвета этого корпуса (калибровка колонки).
    fn calibrate<const N: usize>(&self, px: [Rgb; N]) -> [Rgb; N] {
        px.map(|[r, g, b]| {
            let (r, g, b) = self.matrix.apply(r, g, b);
            [r, g, b]
        })
    }

    /// Часы на сегментах sysfs: цифры и двоеточие, пока их не занимает анимация Джарвиса.
    fn draw_clock_time(&mut self) {
        let Some(time) = self.read_clock() else { return };
        let ClockReading { hh, mm, brightness, dot, .. } = time;
        let mask = clock_digits_mask(hh, mm);
        self.frames += 1;
        let rewrite = self.frames % 60 == 0;
        for c in &mut self.clock {
            // двоеточие между часами и минутами — средние точки p3 и q3
            let colon = c.color == "p3" || c.color == "q3";
            let lit = dot.is_some_and(|i| SEGMENTS[i] == c.color) || colon
                || clock_seg_lit(&c.color, self.clock_one_based, &mask).unwrap_or(false);
            // в тёмной комнате часы тише
            let base = f64::from(brightness) / 100.0;
            let v = if lit { clock_brightness(base, c.max, self.dim) } else { 0 };
            c.write_segment(v, rewrite);
        }
    }

    /// Часы Plum с нумерованными сегментами a0..g3: на них можно показать число громкости.
    fn segment_clock_display(&self) -> bool {
        !self.clock_one_based && self.clock.iter().filter(|c| plum_segment_index(&c.color).is_some()).count() >= 7
    }

    fn draw_segment_clock_frame(&mut self, frame: &Frame) {
        self.frames += 1;
        let rewrite = self.frames % 60 == 0;
        for c in &mut self.clock {
            let v = match plum_segment_index(&c.color) {
                Some(i) => {
                    let pct = frame[i];
                    if pct == 0 {
                        0
                    } else {
                        ((f64::from(pct) / 100.0 * c.max as f64 * self.dim).round() as i64).clamp(1, c.max)
                    }
                }
                None => 0,
            };
            c.write_segment(v, rewrite);
        }
    }

    /// Перед разговором запоминаем, что на часах прошивки было именно время, а не её таймер.
    fn remember_firmware_minute(&mut self) {
        self.midi.saved_minute = self.midi.wall_fn.as_ref().map(|now| now()).and_then(|(hh, mm)| {
            // Утром прошивка может писать и «09:05», и « 9:05».
            [true, false].into_iter().find(|&zero| {
                let mask = firmware_digits(hh, mm, zero);
                let mut digits = self.clock.iter()
                    .filter_map(|c| Some((clock_seg_lit(&c.color, self.clock_one_based, &mask)?, *self.saved.get(&c.path)?)))
                    .peekable();
                digits.peek().is_some() && digits.all(|(lit, value)| lit == (value > 0))
            }).map(|zero| (hh, mm, zero))
        });
    }

    /// Пока шёл разговор, минута могла смениться: возвращаем верное время прежней яркостью.
    fn advance_firmware_minute(&mut self) {
        let Some(then) = self.midi.saved_minute.take() else { return };
        let Some(now) = self.midi.wall_fn.as_ref().map(|now| now()).filter(|now| *now != (then.0, then.1)) else { return };
        let mask = firmware_digits(now.0, now.1, then.2);
        let level = self.clock.iter()
            .filter(|c| clock_seg_lit(&c.color, self.clock_one_based, &mask).is_some())
            .filter_map(|c| self.saved.get(&c.path)).copied().max().unwrap_or(0);
        for c in &self.clock {
            if let Some(lit) = clock_seg_lit(&c.color, self.clock_one_based, &mask)
                && let Some(value) = self.saved.get_mut(&c.path)
            {
                *value = if lit { level } else { 0 };
            }
        }
    }

    /// Громкость речи для анимации. Куски голоса приходят быстрее, чем звучат: когда они закончились,
    /// а очередь плеера ещё играет, полоски дышат сами, как кольцо.
    fn speech_level(&self, t: f64) -> f64 {
        if self.mode != Mode::Speaking || self.lvl_at.elapsed() < Duration::from_millis(400) {
            return self.level;
        }
        0.3 + 0.3 * (2.0 * PI * t * 1.7).sin().max(0.0).powi(2)
    }

    /// Старая анимация состояний на часах — когда глазки выключены.
    fn draw_clock_mode(&mut self, t: f64, minute_edge: bool) {
        let pal = self.palette.get(self.mode);
        let (mode, one_based, level, hear) = (self.mode, self.clock_one_based, self.speech_level(t), self.hear);
        self.frames += 1;
        let k = (pal.iter().fold(0f64, |a, &v| a.max(v)) * 1.6).min(1.0);
        // В начале минуты прошивка рисует свои цифры, а кеш сегментов об этом не знает.
        let rewrite = minute_edge || self.frames % 12 == 0;
        let dim = self.active_clock_dim();
        for c in self.clock.iter_mut() {
            let s = Self::clock_shape_at(mode, one_based, level, hear, &c.color, t);
            let v = clock_brightness(k * s, c.max, dim);
            c.write_segment(v, rewrite);
        }
    }

    /// Здесь яркость умножается после гаммы, поэтому нижняя граница своя.
    fn active_clock_dim(&mut self) -> f64 {
        self.dim
    }

    fn talk_level(&mut self, bright: f64) -> f64 {
        clock_brightness((bright * 1.6).min(1.0), 255, self.active_clock_dim()) as f64 / 255.0
    }

    /// Кольцо что-то сообщает: разговор, громкость, будильник.
    fn active(&self) -> bool {
        self.mode != Mode::Off || self.vol_flash.is_some()
    }

    fn paint_stopwatch(&mut self, light: StopwatchLight, now: Instant) {
        let k = self.dim * self.bright_k;
        let matrix = self.matrix;
        let pixel = |i, n| {
            let [r, g, b] = light.pixel(now, i, n);
            let (r, g, b) = matrix.apply(r, g, b);
            [r * k, g * k, b * k]
        };
        if self.plum_ring() {
            let ring = self.calibrate(std::array::from_fn(|i| light.pixel(now, i, RING)));
            self.paint_sysfs_ring(&ring, self.bright_k);
        } else if !self.chans.is_empty() {
            self.begin_idle_overlay();
            let mono = self.chans.len() == self.groups;
            for c in &mut self.chans {
                let rgb = pixel(c.group, self.groups);
                let value = if mono { rgb[0].max(rgb[1]) } else { rgb.get(c.color_idx).copied().unwrap_or(0.0) };
                c.write_segment(gamma_brightness(value, c.max), false);
            }
        }
    }

    fn frame(&mut self) {
        let now = Instant::now();
        self.expire_plugin_ring(now);
        // Алиса владеет кольцом (Mode::Off): её кадр не перезаписываем.
        if self.alice_owns_ring(now) || (self.plum_ring() && self.mode == Mode::Off && self.firmware_music) {
            self.finish_idle_overlay();
            return;
        }
        let music_allowed = self.mode == Mode::Off && self.vol_flash.is_none() && !self.muted;
        // Спектр нужен, только пока плагин держит кольцо (снимок для plugin_feed).
        let sound = (music_allowed && self.midi.plugin_ring.lease.is_some())
            .then(|| self.midi.meter.frame(Instant::now()));
        let muted = self.muted && !self.firmware;
        if self.vol_flash.is_some() || muted { self.begin_idle_overlay(); }
        if let Some(flash) = self.vol_flash {
            if let Some((level, opacity)) = flash.sample(Instant::now()) {
                // Число громкости на сегментных часах Plum.
                if self.segment_clock_display() {
                    let brightness = self.read_clock().map_or(60, |reading| reading.brightness.max(60));
                    let pct = (f64::from(brightness) * opacity).round().clamp(0.0, 100.0) as u8;
                    let frame = number_frame((flash.to * 10.0).round() as u32, self.vol_dir >= 0, pct);
                    self.draw_segment_clock_frame(&frame);
                }
                let groups = self.groups.max(1);
                let progress = ((level - 1.0) / 9.0).clamp(0.0, 1.0);
                let red = (progress * 2.0).min(1.0);
                let green = ((1.0 - progress) * 2.0).min(1.0);
                let (r, g, b) = self.matrix.apply(red, green, 0.0);
                let fill = level * groups as f64 / 10.0;
                let brightness = opacity * self.bright_k.clamp(0.15, 0.85);
                for c in &mut self.chans {
                    let intensity = if level <= 0.0 {
                        0.0
                    } else {
                        (fill - c.group as f64).clamp(0.0, 1.0)
                    };
                    let chan = match c.color_idx {
                        0 => r,
                        1 => g,
                        2 => b,
                        _ => 1.0,
                    };
                    let value = gamma_brightness(chan * intensity * brightness * self.dim, c.max);
                    if value != c.last {
                        write(&c.path, value);
                        c.last = value;
                    }
                }
                return;
            }
            self.vol_flash = None;
            for c in &mut self.chans {
                c.last = -1;
            }
            for c in &mut self.clock {
                c.last = -1;
            }
        }
        if self.mode == Mode::Off {
            let watch = self.stopwatch_light().filter(|_| sound.is_none());
            if muted {
                if !self.chans.is_empty() {
                    for c in &mut self.chans {
                        let v = if c.color == "red" { gamma_brightness(0.35 * self.dim, c.max) } else { 0 };
                        if v != c.last {
                            write(&c.path, v);
                            c.last = v;
                        }
                    }
                }
            } else if self.midi.plugin_ring.lease.is_some() {
                // Три физические зоны держат последний принятый кадр плагина;
                // обновляем лишь снимок спектра для плагинов.
                if let Some(sound) = &sound {
                    crate::plugin_feed::publish_sound(sound);
                }
            } else if let Some(light) = watch {
                self.paint_stopwatch(light, now);
            } else {
                self.finish_idle_overlay();
            }
            if !self.clock.is_empty() {
                self.draw_clock_time();
            }
            return;
        }
        self.level = self.level * 0.6 + self.target * 0.4;
        self.target *= 0.5;
        self.hear = self.hear * 0.6 + self.hear_t * 0.4;
        self.hear_t *= 0.5;
        let t = self.since.elapsed().as_secs_f64();
        let pal = self.palette.get(self.mode);
        let (mode, level, groups, lvl_elapsed, doa) =
            (self.mode, self.level, self.groups, self.lvl_at.elapsed(), self.doa);
        // Волна идёт и поверх часов Алисы: после разговора сегменты возвращаются как были (#149).
        if !self.clock.is_empty() {
            self.draw_clock_mode(t, minute_edge(unix_now()));
        }
        for c in self.chans.iter_mut() {
            let (s, base) = if capsule_leds() {
                // VK Капсула: бежевый цвет кольца; в слушании — кольцо-эквалайзер,
                // заполняющееся снизу вверх по уровню микрофона, как у Маруси.
                // Палитра станций гасит кольцо (белый — 0.43): у капсулы яркость
                // задаёт сама форма, а не палитра.
                let shape = if mode == Mode::Listening {
                    Self::capsule_listen_shape(self.hear, self.hear_t, c.group, t)
                } else {
                    Self::shape_at(mode, groups, lvl_elapsed, level, doa, c.group, t)
                };
                (shape * Self::capsule_tint(c.group % 3), 1.0)
            } else {
                (Self::shape_at(mode, groups, lvl_elapsed, level, doa, c.group, t), pal[c.color_idx])
            };
            let v = gamma_brightness(base * s * self.dim, c.max);
            if v != c.last {
                write(&c.path, v);
                c.last = v;
            }
        }
    }
}

impl Leds {
    pub fn new(source: Box<dyn Fn() -> LedSettings + Send + Sync>) -> Arc<Leds> {
        Self::new_at(source, Path::new("/sys/class/leds"))
    }

    pub(crate) fn new_at(source: Box<dyn Fn() -> LedSettings + Send + Sync>, sys: &Path) -> Arc<Leds> {
        let mut chans = vec![];
        let mut clock = vec![];
        let mut groups: BTreeMap<String, usize> = BTreeMap::new();
        let mut entries: Vec<PathBuf> = std::fs::read_dir(sys).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        entries.sort();
        for e in entries {
            let name = e.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            if capsule_leds() {
                // VK Капсула: led1..36 — кольцо IS31FL3236, led37..39 — AW2013 (индикатор, не трогаем).
                // Цвета в именах нет: кольцо монохромное. Триггеры сток гасит сам,
                // яркость ведём напрямую.
                if let Some(idx) = name.strip_prefix("led").and_then(|rest| rest.parse::<usize>().ok())
                    && (1..=36).contains(&idx)
                {
                    let mut max = read_int(&e.join("max_brightness"));
                    if max <= 0 {
                        max = 255;
                    }
                    chans.push(Chan {
                        path: e.join("brightness"),
                        color: "white".into(),
                        color_idx: 3,
                        max,
                        group: idx - 1,
                        last: -1,
                        trig: String::new(),
                    });
                }
                continue;
            }
            let Some(color) = ["red", "green", "blue", "white"].iter().rev().find(|c| name.contains(*c))
                .or_else(|| (is_pro_light(&name) && name.contains("clock")).then_some(&"white"))
                else { continue };
            if name.contains("mute") {
                continue;
            }
            let mut max = read_int(&e.join("max_brightness"));
            if max <= 0 {
                max = 255;
            }
            if let Some(i) = name.rfind("clock") {
                let seg = name[i + 5..].trim_start_matches(['-', '_', ':']).to_string();
                clock.push(Chan {
                    path: e.join("brightness"),
                    color: seg,
                    color_idx: 3,
                    max,
                    group: 0,
                    last: -1,
                    trig: String::new(),
                });
                continue;
            }
            let key = name.replacen(color, "", 1);
            let n = groups.len();
            let group = *groups.entry(key).or_insert(n);
            chans.push(Chan {
                path: e.join("brightness"),
                color: color.to_string(),
                color_idx: color_idx(color),
                max,
                group,
                last: -1,
                trig: String::new(),
            });
        }
        let clock_one_based = !clock.iter().any(|c| c.color == "g0") && clock.iter().any(|c| c.color == "g4");
        let restored = ensure_mini3_triggers(Path::new("/sys/class/leds"));
        if restored > 0 {
            log::info!("подсветка: вернул кольцо под управление ядра ({restored})");
        }
        let matrix = load_color_matrix();
        let initial = source();
        let now = Instant::now();
        let inner = Arc::new(Inner {
            st: Mutex::new(St {
                palette: palette_of(&initial, &matrix),
                matrix,
                bright_k: initial.brightness.clamp(0, 100) as f64 / 100.0,
                off: !initial.enabled,
                stopped: false,
                chans,
                clock,
                clock_one_based,
                saved: HashMap::new(),
                idle_overlay: None,
                mode: Mode::Off,
                until: None,
                groups: groups.len(),
                since: now,
                level: 0.0,
                target: 0.0,
                hear: 0.0,
                hear_t: 0.0,
                frames: 0,
                lvl_at: now,
                phase: Mode::Off,
                doa: None,
                muted: false,
                vol_flash: None,
                vol_dir: 0,
                clock_fn: None,
                firmware: false,
                firmware_music: false,
                stopwatch: None,
                dim: 1.0,
                alice_active_until: None,
                midi: Midi::default(),
            }),
            wake: Condvar::new(),
            source,
        });
        let l = Arc::new(Leds { inner: inner.clone() });
        if inner.st.lock().unwrap().available() {
            std::thread::Builder::new()
                .name("leds".into())
                .stack_size(128 * 1024)
                .spawn(move || {
                    let mut st = inner.st.lock().unwrap();
                    loop {
                        if st.stopped {
                            st.finish_idle_overlay();
                            break;
                        }
                        if st.mode == Mode::Off {
                            if st.vol_flash.is_some() {
                                st.frame();
                                let (guard, _) = inner.wake.wait_timeout(st, VOLUME_FRAME_INTERVAL).unwrap();
                                st = guard;
                                continue;
                            }
                            if st.midi.plugin_ring.lease.is_some() {
                                st.frame();
                                if st.midi.plugin_ring.lease.is_some() {
                                    let wait = st.plugin_ring_wait(Instant::now(), Duration::from_millis(100));
                                    let (guard, _) = inner.wake.wait_timeout(st, wait).unwrap();
                                    st = guard;
                                }
                                continue;
                            }
                            if !st.chans.is_empty() && let Some(light) = st.stopwatch_light() {
                                st.frame();
                                let ms = if light == StopwatchLight::Paused { 500 } else { 50 };
                                let wait = st.next_frame_wait(Duration::from_millis(ms));
                                st = inner.wake.wait_timeout(st, wait).unwrap().0;
                                continue;
                            }
                            if st.clock_fn.is_some() && !st.clock.is_empty() {
                                st.frame();
                                let (guard, _) = inner.wake.wait_timeout(st, Duration::from_secs(1)).unwrap();
                                st = guard;
                                continue;
                            }
                            st = inner.wake.wait(st).unwrap();
                            continue;
                        }
                        st.frame();
                        if st.until.is_some_and(|u| Instant::now() >= u) {
                            drop(st);
                            inner.set_inner(Mode::Off, false);
                            st = inner.st.lock().unwrap();
                            continue;
                        }
                        let interval = if st.vol_flash.is_some() {
                            VOLUME_FRAME_INTERVAL
                        } else {
                            Duration::from_millis(40)
                        };
                        let wait = if !st.clock.is_empty() {
                            digits_wait(st.next_frame_wait(interval), unix_now())
                        } else {
                            st.next_frame_wait(interval)
                        };
                        let (guard, _) = inner.wake.wait_timeout(st, wait).unwrap();
                        st = guard;
                    }
                })
                .ok();
        }
        l
    }

    pub fn available(&self) -> bool {
        self.inner.st.lock().unwrap().available()
    }

    pub fn hardware_status(&self) -> serde_json::Value {
        let st = self.inner.st.lock().unwrap();
        serde_json::json!({
            "available": st.available(),
            "chans": st.chans.len(),
            "clock": st.clock.len(),
            "clock_write_errors": st.clock.iter().filter(|c| c.last == Chan::FAILED).count(),
            "clock_one_based": st.clock_one_based,
            "plum_rgb_segments": if st.plum_ring() {3} else {0},
            "capsule": capsule_leds(),
            "color_matrix": !st.matrix.is_identity(),
            "dim": st.dim,
            "alice_owns_clock": crate::alice::alice_owns_clock(),
            "mode": st.mode.name(),
        })
    }

    pub fn music_available(&self) -> bool {
        self.inner.st.lock().unwrap().supports_ring()
    }


    pub fn set_alice_timer(&self, shown: bool) {
        let mut st = self.inner.st.lock().unwrap();
        if st.midi.alice_timer != shown {
            st.midi.alice_timer = shown;
            if shown { st.drop_plugin_ring(); }
            self.inner.wake.notify_one();
        }
    }

    /// Регистрирует подсветку для событий из других частей Джарвиса (умный дом и т.п.).
    pub fn make_global(self: &Arc<Self>) {
        let _ = GLOBAL.set(Arc::downgrade(&self.inner));
    }

    /// Громкость голоса в микрофоне (0..1), пока Джарвис слушает — линия на часах Мини 3.
    pub fn hear(&self, v: f64) {
        let mut st = self.inner.st.lock().unwrap();
        if !st.clock.is_empty() {
            st.hear_t = st.hear_t.max(v.min(1.0));
        }
    }

    /// Громкость голоса Джарвиса прямо сейчас (0..1): кольцо вспыхивает в такт.
    pub fn level(&self, v: f64) {
        let mut st = self.inner.st.lock().unwrap();
        st.target = st.target.max(v.min(1.0));
        st.lvl_at = Instant::now();
    }

    pub fn set_doa(&self, deg: f64) {
        if deg.is_finite() {
            self.inner.st.lock().unwrap().doa = Some((deg, Instant::now()));
        }
    }

    pub fn set_muted(&self, muted: bool) {
        let mut st = self.inner.st.lock().unwrap();
        st.muted = muted;
        for c in &mut st.chans {
            c.last = -1;
        }
        st.frame();
        self.inner.wake.notify_one();
    }

    pub fn flash_volume(&self, lvl: i64) {
        self.flash_volume_step(lvl as f64, 0);
    }

    /// Громкость 0.0..10.0 (с половинками) и направление шага — для кольца и дисплея Миди.
    pub fn flash_volume_step(&self, level: f64, dir: i64) {
        let mut st = self.inner.st.lock().unwrap();
        // Алиса сама рисует число и кольцо на каждое изменение громкости.
        if st.firmware { return; }
        st.vol_flash = Some(VolumeFlash::new(level, st.vol_flash, Instant::now()));
        st.vol_dir = dir;
        st.frame();
        self.inner.wake.notify_one();
    }

    /// Шкала громкости по непрерывному положению пальца на кольце.
    pub fn volume_scrub(&self, level: f64) {
        let mut st = self.inner.st.lock().unwrap();
        if st.firmware { return; }
        st.vol_flash = Some(VolumeFlash::new(level, st.vol_flash, Instant::now()));
        st.frame();
        self.inner.wake.notify_one();
    }

    /// Палец отпустил кольцо: шкала гаснет через секунду.
    pub fn volume_scrub_end(&self) {
        let mut st = self.inner.st.lock().unwrap();
        st.frame();
        self.inner.wake.notify_one();
    }

    /// Алиса меняет громкость: пока она рисует свою шкалу, кольцо Lite 2 не занимаем.
    pub fn alice_volume(&self, _level: f64, _dir: i64) {
        let mut st = self.inner.st.lock().unwrap();
        let now = Instant::now();
        if st.firmware && st.plum_ring() {
            st.drop_plugin_ring();
            st.midi.plugin_ring.volume_until = Some(now + ALICE_VOLUME_END);
        }
    }

    /// Местное время: им сверяются часы, которые рисует прошивка.
    pub fn set_wall_clock(&self, f: Box<dyn Fn() -> (u8, u8) + Send + Sync>) {
        self.inner.st.lock().unwrap().midi.wall_fn = Some(f);
    }

    pub fn set_stopwatch(&self, light: Option<StopwatchLight>) {
        let mut st = self.inner.st.lock().unwrap();
        if st.stopwatch == light { return; }
        st.stopwatch = light;
        if st.mode == Mode::Off { st.frame(); }
        self.inner.wake.notify_one();
    }

    pub fn set_clock_source(&self, f: ClockSource) {
        self.inner.st.lock().unwrap().clock_fn = Some(f);
        self.inner.wake.notify_one();
    }

    /// Цвета и яркость из настроек.
    pub fn configure(&self, s: &LedSettings) {
        {
            let mut st = self.inner.st.lock().unwrap();
            let m = st.matrix;
            st.palette = palette_of(s, &m);
            st.bright_k = s.brightness.clamp(0, 100) as f64 / 100.0;
            st.off = !s.enabled;
            if !s.enabled {
                st.drop_plugin_ring();
            }
            if st.stopwatch.is_some() && st.mode == Mode::Off { st.frame(); }
        }
        if !s.enabled {
            self.inner.set_inner(Mode::Off, true);
        }
        self.inner.wake.notify_one();
    }

    /// Показать цвет на dur (примерка цвета в настройках). Работает и при выключенной подсветке.
    pub fn show(self: &Arc<Self>, mode: Mode, hex: &str, bright: i64, dur: Duration) {
        self.show_with_style(mode, hex, bright, None, dur);
    }

    pub fn show_with_style(
        self: &Arc<Self>,
        mode: Mode,
        hex: &str,
        bright: i64,
        _style: Option<&str>,
        dur: Duration,
    ) {
        let same = {
            let mut st = self.inner.st.lock().unwrap();
            let c = color_rgbw_with_matrix(hex, bright, &st.matrix);
            st.palette.set(mode, c);
            st.bright_k = bright.clamp(0, 100) as f64 / 100.0;
            st.since = Instant::now();
            let same = st.mode == mode;
            if same {
                st.frame();
            }
            same
        };
        if !same {
            self.inner.set_inner(mode, true);
        }
        {
            let mut st = self.inner.st.lock().unwrap();
            if st.mode == mode {
                st.until = Some(Instant::now() + dur);
                self.inner.wake.notify_one();
            }
        }
    }

    pub fn flash_error(self: &Arc<Self>) {
        let s = (self.inner.source)();
        if !s.enabled {
            return;
        }
        self.show(Mode::Error, "#ef4444", s.brightness.max(65), Duration::from_secs(2));
    }

    pub fn flash_bluetooth(self: &Arc<Self>) {
        let s = (self.inner.source)();
        if !s.enabled {
            return;
        }
        self.show(Mode::Bluetooth, "#2563eb", s.brightness.max(65), Duration::from_secs(4));
    }

    /// Что делает Джарвис (даже если подсветки нет) — для панели.
    pub fn phase(&self) -> Mode {
        self.inner.st.lock().unwrap().phase
    }

    pub fn set(&self, mode: Mode) {
        self.inner.set_inner(mode, false)
    }

    /// Кто рисует кольцо, громкость и музыку: прошивка Алисы или Джарвис.
    pub fn set_firmware(&self, draws: bool) {
        let mut st = self.inner.st.lock().unwrap();
        st.midi.plugin_ring.initialized = true;
        if st.firmware == draws && st.firmware_music == draws {
            return;
        }
        if st.firmware != draws {
            log::info!("подсветка: кольцо под музыку, громкость и смену трека рисует {}", if draws { "Алиса" } else { "Джарвис" });
            if draws {
                st.vol_flash = None;
            }
        }
        st.firmware = draws;
        st.firmware_music = draws;
        if st.plum_ring() && st.mode == Mode::Off && st.firmware_music {
            st.finish_idle_overlay();
        } else if st.stopwatch.is_some() && st.mode == Mode::Off {
            st.frame();
        }
        self.inner.wake.notify_one();
    }

    /// Сообщает подсветке, активна ли сейчас штатная Алиса (отдаём ей кольцо в режиме Off).
    pub fn set_alice_active(&self, until: Option<Instant>) {
        let mut st = self.inner.st.lock().unwrap();
        st.alice_active_until = until;
        if st.mode == Mode::Off && until.is_some_and(|u| Instant::now() < u) {
            if st.plum_ring() { st.finish_idle_overlay(); }
        }
        self.inner.wake.notify_one();
    }

    pub fn keep_alive(&self) {
        let activate = {
            let mut st = self.inner.st.lock().unwrap();
            match st.mode {
                Mode::Listening => {
                    st.until = Some(Instant::now() + Duration::from_secs(20));
                    false
                }
                Mode::Off => !st.off && st.available(),
                Mode::Thinking | Mode::Speaking | Mode::Alarm | Mode::Error | Mode::Bluetooth => false,
            }
        };
        if activate {
            self.set(Mode::Listening);
        }
    }
}

static GLOBAL: std::sync::OnceLock<std::sync::Weak<Inner>> = std::sync::OnceLock::new();
static STANDALONE_RING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Событие подсветки чужих моделей (клипы дисплея Миди): на капсуле показывать нечем.
pub fn fire_event(_event: &str) {}
/// Событие станционной подсветки (дисплей/лицо Миди и Мини 2) — на капсуле нечем показать.
pub fn station_event(_name: &'static str) {}

/// Смена состояния плеера: плагинному кольцу Lite 2 полезно знать про паузу.
pub fn transport_event(op: &str) {
    if matches!(op, "pause" | "stop") {
        plugin_ring::transport_stopped();
    }
}

impl Inner {
    fn set_inner(&self, mode: Mode, force: bool) {
        let mut st = self.st.lock().unwrap();
        if !force {
            st.phase = mode;
        }
        if st.mode == Mode::Off && mode != Mode::Off && !force {
            let s = (self.source)();
            let m = st.matrix;
            st.palette = palette_of(&s, &m);
            st.bright_k = s.brightness.clamp(0, 100) as f64 / 100.0;
            st.off = !s.enabled;
        }
        if mode == st.mode || !st.available() || (st.off && mode != Mode::Off && !force) {
            return;
        }
        if st.mode == Mode::Off {
            st.finish_idle_overlay();
            let paths: Vec<PathBuf> = st.chans.iter().chain(st.clock.iter())
                .map(|c| c.path.clone()).collect();
            for p in paths {
                let v = read_int(&p);
                st.saved.insert(p, v);
            }
            st.remember_firmware_minute();
            st.hear = 0.0;
            st.hear_t = 0.0;
            st.take_triggers();
        }
        st.mode = mode;
        if mode != Mode::Off {
            st.alice_active_until = None;
        }
        st.since = Instant::now();
        if mode == Mode::Off {
            st.advance_firmware_minute();
            let St { chans, clock, saved, .. } = &mut *st;
            for c in chans.iter_mut() {
                // Для каналов со штатным триггером ядра (ledfb-logo на Мини 3, led_ring_fb на Лайт 2)
                // чтение brightness до захвата может вернуть 255 — гасим в 0 перед возвратом триггера,
                // иначе при возврате триггера кольцо может остаться гореть белым.
                let val = if !c.trig.is_empty() || STANDALONE_RING.load(std::sync::atomic::Ordering::Acquire) {
                    0
                } else {
                    saved.get(&c.path).copied().unwrap_or(0).max(0)
                };
                write(&c.path, val);
                c.last = -1;
            }
            for c in clock.iter_mut() {
                if let Some(&v) = saved.get(&c.path)
                    && v >= 0
                {
                    write(&c.path, v);
                }
                c.last = -1;
            }
            st.restore_triggers();
        } else {
            st.frame();
        }
        st.until = match mode {
            Mode::Listening => Some(Instant::now() + Duration::from_secs(20)),
            Mode::Error | Mode::Bluetooth => Some(Instant::now() + Duration::from_secs(30)),
            Mode::Thinking | Mode::Speaking | Mode::Alarm => Some(Instant::now() + Duration::from_secs(600)),
            Mode::Off => None,
        };
        self.wake.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;








    #[test]
    fn volume_retargets_from_current_frame_and_fades() {
        let now = Instant::now();
        // загорается сразу, без проявления
        let initial = VolumeFlash::new(1.0, None, now);
        assert_eq!(initial.sample(now), Some((1.0, 1.0)));
        let settled = now + VOLUME_TRANSITION;
        let upward = VolumeFlash::new(10.0, Some(initial), settled);
        let middle = settled + VOLUME_TRANSITION / 2;
        assert_eq!(upward.sample(middle), Some((5.5, 1.0)));

        let downward = VolumeFlash::new(1.0, Some(upward), middle);
        assert_eq!(downward.sample(middle), upward.sample(middle));
        assert_eq!(downward.sample(middle + VOLUME_TRANSITION), Some((1.0, 1.0)));
        // гаснет плавно
        let fading = middle + (VOLUME_FADE_START + VOLUME_END) / 2;
        assert_eq!(downward.sample(fading), Some((1.0, 0.5)));
        let again = VolumeFlash::new(10.0, Some(downward), fading);
        assert_eq!(again.sample(fading), Some((1.0, 1.0)));
        assert_eq!(downward.sample(middle + VOLUME_END), None);
    }

    #[test]
    fn colors() {
        let c = super::color("#ff8000", 50);
        assert!((c["red"] - 0.5).abs() < 1e-9 && (c["green"] - 0.5 * 128.0 / 255.0).abs() < 1e-9 && c["blue"] == 0.0);
        assert_eq!(super::current_trigger("none [led_ring_fb] timer"), "led_ring_fb");
    }

    #[test]
    fn clock_digit_positions_and_cucumber_hyphens() {
        assert_eq!(clock_digit_pos("g0", false), Some(0));
        assert_eq!(clock_digit_pos("g3", false), Some(3));
        assert_eq!(clock_digit_pos("g4", false), None);
        assert_eq!(clock_digit_pos("g1", true), Some(0));
        assert_eq!(clock_digit_pos("-g1", true), Some(0));
        assert_eq!(clock_digit_pos("-g4", true), Some(3));
        assert_eq!(clock_digit_pos("-g0", true), None);
    }

    #[test]
    fn color_matrix_parses_and_applies_calibration() {
        assert!(ColorMatrix::default().is_identity());
        let json = r#"{
            "type": "matrix",
            "matrix": [
                [ 1.70072241, -0.03917464,  0.00178461],
                [-0.02220283,  0.91253246, -0.01973520],
                [ 0.00005992,  0.03041158,  1.09972602]
            ]
        }"#;
        let m = ColorMatrix::parse(json).unwrap();
        assert!(!m.is_identity());
        let (r, g, b) = m.apply(0.5, 0.5, 0.0);
        let lr = 0.5f64.powf(2.2);
        let expected = [
            ((1.70072241 - 0.03917464) * lr).powf(1.0 / 2.2),
            ((-0.02220283 + 0.91253246) * lr).powf(1.0 / 2.2),
            ((0.00005992 + 0.03041158) * lr).powf(1.0 / 2.2),
        ];
        assert!((r - expected[0]).abs() < 1e-6);
        assert!((g - expected[1]).abs() < 1e-6);
        assert!((b - expected[2]).abs() < 1e-6);
        assert_eq!(m.apply(1.0, 0.0, 0.0).0, 1.0); // proportional scale keeps dominant primary at 1.0
        assert_eq!(m.apply(0.0, 1.0, 0.0).0, 0.0); // clamp negative off-diagonal

        // Red shell matrix (high green gain) must keep orange (#FF6B00, #FF9800) and white neutral
        // in linear light rather than saturating green into yellow-green.
        let red_json = r#"{
            "type": "matrix",
            "matrix": [
                [ 0.229906108, -0.0894722889, -0.0280530642],
                [ 0.0275730587, 5.49507443,    0.407274652],
                [-0.000074085751, 0.0153779975, 1.00720711]
            ]
        }"#;
        let red_m = ColorMatrix::parse(red_json).unwrap();
        let inv_red = [
            [4.3412, 0.0704, 0.0924],
            [-0.0218, 0.1818, -0.0741],
            [0.0007, -0.0028, 0.9940],
        ];
        for (rgb, min_r_over_g) in [
            ([1.0, 0x6B as f64 / 255.0, 0.0], 4.5), // #FF6B00: Chillout with Mozart
            ([1.0, 0x98 as f64 / 255.0, 0.0], 2.5), // #FF9800: 10 капель
        ] {
            let (ar, ag, ab) = red_m.apply(rgb[0], rgb[1], rgb[2]);
            let pwm = [
                gamma_brightness(ar, 255) as f64 / 255.0,
                gamma_brightness(ag, 255) as f64 / 255.0,
                gamma_brightness(ab, 255) as f64 / 255.0,
            ];
            let seen_r = inv_red[0][0] * pwm[0] + inv_red[0][1] * pwm[1] + inv_red[0][2] * pwm[2];
            let seen_g = inv_red[1][0] * pwm[0] + inv_red[1][1] * pwm[1] + inv_red[1][2] * pwm[2];
            assert!(seen_r > seen_g * min_r_over_g, "expected orange, got seen_r={seen_r} seen_g={seen_g}");
        }
        let (wr, wg, wb) = red_m.apply(1.0, 1.0, 1.0);
        let wpwm = [
            gamma_brightness(wr, 255) as f64 / 255.0,
            gamma_brightness(wg, 255) as f64 / 255.0,
            gamma_brightness(wb, 255) as f64 / 255.0,
        ];
        let wseen = [
            inv_red[0][0] * wpwm[0] + inv_red[0][1] * wpwm[1] + inv_red[0][2] * wpwm[2],
            inv_red[1][0] * wpwm[0] + inv_red[1][1] * wpwm[1] + inv_red[1][2] * wpwm[2],
            inv_red[2][0] * wpwm[0] + inv_red[2][1] * wpwm[1] + inv_red[2][2] * wpwm[2],
        ];
        assert!((wseen[0] - wseen[1]).abs() < 0.05 && (wseen[1] - wseen[2]).abs() < 0.05, "expected white, got {wseen:?}");
    }

    #[test]
    fn serial_to_shell_color_and_gamma() {
        let cmdline = "console=ttyS0 androidboot.serialno=LR000000000000000000000000000000 root=/dev/ram0";
        assert_eq!(
            extract_serial_from_cmdline(cmdline).and_then(shell_color_from_serial),
            Some("red")
        );
        assert_eq!(shell_color_from_serial("LB123"), Some("beige"));
        assert_eq!(shell_color_from_serial("LK123"), Some("pink"));
        assert_eq!(shell_color_from_serial("LP123"), Some("purple"));
        assert_eq!(shell_color_from_serial("LY123"), Some("yellow"));
        assert_eq!(shell_color_from_serial("LG123"), Some("green"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4R"), Some("red"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4B"), Some("blue"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4K"), Some("black"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4G"), Some("gray"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4Z"), Some("green"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4N"), Some("pink"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4T"), Some("cyan"));
        assert_eq!(shell_color_from_serial("R104WGC005FD4X"), None);

        assert_eq!(gamma_brightness(0.0, 255), 0);
        assert_eq!(gamma_brightness(1.0, 255), 255);
        assert_eq!(gamma_brightness(0.01, 255), 1); // мягкий пол, не тухнет на минимальном дыхании
        assert!(gamma_brightness(0.5, 255) < 64); // 0.5^2.2 ≈ 0.217 -> 55

        let dir = std::env::temp_dir().join(format!("jarvis-ledcfg-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("red.json"),
            r#"{"type":"matrix","matrix":[[0.23,-0.08,0.0],[0.02,5.49,0.40],[0.0,0.01,1.0]]}"#,
        )
        .unwrap();
        // Midi firmware without colorCorrection in quasar.cfg must keep identity even with red.json present.
        let midi_mat = load_color_matrix_from(
            "androidboot.serialno=R104WGC005FD4R",
            Some("Yandex Cucumber\0"),
            Some(r#"{"leds":{"clock":{}}}"#),
            &dir,
        );
        assert!(midi_mat.is_identity());
        // If quasar.cfg enables colorCorrection/ledconfigs, calibration loads.
        let enabled_mat = load_color_matrix_from(
            "androidboot.serialno=R104WGC005FD4R",
            Some("Yandex Cucumber\0"),
            Some(r#"{"colorCorrection":{"path":"ledconfigs"}}"#),
            &dir,
        );
        assert!(!enabled_mat.is_identity());
        // Legacy Lite serial (32 chars L*) keeps loading red.json directly.
        let lite_mat = load_color_matrix_from(
            "androidboot.serialno=LR000000000000000000000000000000",
            Some("Yandex Mini\0"),
            None,
            &dir,
        );
        assert!(!lite_mat.is_identity());
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn clock_digits_mask_renders_time() {
        let m = clock_digits_mask(12, 30);
        // digit 1: b, c only
        assert_eq!(m[0], [false, true, true, false, false, false, false]);
        // digit 2: a, b, d, e, g
        assert_eq!(m[1], [true, true, false, true, true, false, true]);
        // digit 3: a, b, c, d, g
        assert_eq!(m[2], [true, true, true, true, false, false, true]);
        // digit 0: a, b, c, d, e, f
        assert_eq!(m[3], [true, true, true, true, true, true, false]);
        assert_eq!(clock_seg_lit("a0", false, &m), Some(false));
        assert_eq!(clock_seg_lit("b0", false, &m), Some(true));
    }

    #[test]
    fn boot_ring_framebuffer_is_cleared_but_screen_is_not() {
        let dir = std::env::temp_dir().join(format!("jarvis-fb-test-{}", crate::settings::rand_hex(6)));
        let (sys, dev) = (dir.join("sys"), dir.join("dev"));
        for (fb, name, size, stride) in [("fb0", "YNDX LED ring", "3,1", "9"), ("fb1", "osd", "800,480", "3200")] {
            std::fs::create_dir_all(sys.join(fb)).unwrap();
            std::fs::write(sys.join(fb).join("name"), format!("{name}
")).unwrap();
            std::fs::write(sys.join(fb).join("virtual_size"), format!("{size}
")).unwrap();
            std::fs::write(sys.join(fb).join("stride"), format!("{stride}
")).unwrap();
        }
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("fb0"), [0x80, 0, 0xff, 0x80, 0, 0xff, 0x80, 0, 0xff]).unwrap();
        std::fs::write(dev.join("fb1"), [7u8; 16]).unwrap();
        assert_eq!(super::clear_led_framebuffers(&sys, &dev), 1);
        assert_eq!(std::fs::read(dev.join("fb0")).unwrap(), vec![0u8; 9]);
        assert_eq!(std::fs::read(dev.join("fb1")).unwrap(), vec![7u8; 16]);
        let _ = std::fs::remove_dir_all(&dir);
    }






    #[test]
    fn clear_sysfs_boot_leds_turns_off_ring_while_preserving_clock_mute_and_fb() {
        let dir = std::env::temp_dir().join(format!("jarvis-sys-leds-{}", crate::settings::rand_hex(6)));
        for (name, trig, val) in [
            ("mini2_blue_ring0", "[default-on] none", "255"),
            ("mini2_white_clock-a1", "[none]", "180"),
            ("mini2_red_mute", "[none]", "128"),
            ("cucumber_red_ring0", "none [ledfb-ring] ledfb-logo", "120"),
            ("cucumber_blue_logo0", "none [ledfb-logo]", "90"),
            ("lite2_red_ring0", "none [led_ring_fb]", "75"),
            ("micro_blue_ring1", "[none] led_ring_fb timer", "12"),
            ("micro_blue_ring2", "none [led_ring_fb] timer", "12"),
        ] {
            let p = dir.join(name);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("trigger"), trig).unwrap();
            std::fs::write(p.join("brightness"), val).unwrap();
        }
        assert_eq!(super::clear_sysfs_boot_leds(&dir), 2);
        assert_eq!(std::fs::read_to_string(dir.join("mini2_blue_ring0").join("trigger")).unwrap(), "none");
        assert_eq!(std::fs::read_to_string(dir.join("mini2_blue_ring0").join("brightness")).unwrap(), "0");
        assert_eq!(std::fs::read_to_string(dir.join("mini2_white_clock-a1").join("brightness")).unwrap(), "180");
        assert_eq!(std::fs::read_to_string(dir.join("mini2_red_mute").join("brightness")).unwrap(), "128");
        assert_eq!(std::fs::read_to_string(dir.join("cucumber_red_ring0").join("trigger")).unwrap(), "none [ledfb-ring] ledfb-logo");
        assert_eq!(std::fs::read_to_string(dir.join("cucumber_red_ring0").join("brightness")).unwrap(), "120");
        assert_eq!(std::fs::read_to_string(dir.join("cucumber_blue_logo0").join("trigger")).unwrap(), "none [ledfb-logo]");
        assert_eq!(std::fs::read_to_string(dir.join("cucumber_blue_logo0").join("brightness")).unwrap(), "90");
        assert_eq!(std::fs::read_to_string(dir.join("lite2_red_ring0").join("trigger")).unwrap(), "none [led_ring_fb]");
        assert_eq!(std::fs::read_to_string(dir.join("lite2_red_ring0").join("brightness")).unwrap(), "75");
        assert_eq!(std::fs::read_to_string(dir.join("micro_blue_ring1").join("brightness")).unwrap(), "0");
        assert_eq!(std::fs::read_to_string(dir.join("micro_blue_ring2").join("brightness")).unwrap(), "12");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mini3_ring_returns_to_kernel_after_a_leftover_red_frame() {
        let raw = "[none] rfkill-any ledfb-logo ledfb-logo-sync";
        assert_eq!(mini3_fb_trigger_fix("bergamot:red:logo0", raw), Some("ledfb-logo"));
        assert_eq!(mini3_fb_trigger_fix("red:logo0", raw), Some("ledfb-logo"));
        assert_eq!(mini3_fb_trigger_fix("logo:sync", raw), None);
        assert_eq!(mini3_fb_trigger_fix("cucumber:red:logo0", raw), None);
        assert_eq!(mini3_fb_trigger_fix("bergamot:red:logo0", "none [ledfb-logo]"), None);
        assert_eq!(mini3_fb_trigger_fix("bergamot:red:logo0", "[none] timer"), None);

        let dir = std::env::temp_dir().join(format!("jarvis-mini3-trig-{}", crate::settings::rand_hex(6)));
        for (name, value) in [("bergamot_red_logo0", "25"), ("bergamot_blue_logo0", "0")] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("trigger"), raw).unwrap();
            std::fs::write(dir.join(name).join("brightness"), value).unwrap();
        }
        assert_eq!(ensure_mini3_triggers(&dir), 2);
        assert_eq!(std::fs::read_to_string(dir.join("bergamot_red_logo0/trigger")).unwrap(), "ledfb-logo");
        assert_eq!(std::fs::read_to_string(dir.join("bergamot_red_logo0/brightness")).unwrap(), "0");
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn clock_retries_failed_writes_without_waiting_for_a_new_minute() {
        let dir = std::env::temp_dir().join(format!("jarvis-segment-{}", crate::settings::rand_hex(8)));
        let mut segment = Chan {
            path: dir.join("brightness"), color: "a1".into(), color_idx: 3,
            max: 255, group: 0, last: -1, trig: String::new(),
        };
        segment.write_segment(150, false);
        assert_eq!(segment.last, Chan::FAILED);
        std::fs::create_dir(&dir).unwrap();
        segment.write_segment(150, false);
        assert_eq!(std::fs::read_to_string(&segment.path).unwrap(), "150");
        assert_eq!(segment.last, 150);
        std::fs::remove_file(&segment.path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        segment.write_segment(150, true);
        assert_eq!(segment.last, Chan::FAILED);
        std::fs::create_dir(&dir).unwrap();
        segment.write_segment(0, false);
        assert_eq!(std::fs::read_to_string(&segment.path).unwrap(), "0");
        std::fs::remove_file(&segment.path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    fn mini2_segment(dir_name: &str, seg: &str) -> Chan {
        Chan {
            path: PathBuf::from(format!("/sys/class/leds/{dir_name}/brightness")),
            color: seg.into(),
            color_idx: 3,
            max: 255,
            group: 0,
            last: -1,
            trig: String::new(),
        }
    }











    #[cfg(unix)]
    fn red_or_dark(p: &Path) -> bool {
        std::fs::read(p).unwrap().chunks(3).all(|px| px[1] == 0 && px[2] == 0)
    }

    pub(super) fn station2_fixture() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("station2-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir(&dir).unwrap();
        let fb = dir.join("fb0");
        std::fs::write(&fb, [9u8; 356]).unwrap();
        for (attr, value) in [("name", "YNDX LED screen"), ("virtual_size", "89,1"), ("stride", "356"), ("bits_per_pixel", "32")] {
            std::fs::write(dir.join(attr), format!("{value}\n")).unwrap();
        }
        (dir, fb)
    }











    /// Часы из файлов: сегменты a1..g4, как у Мини 3 и Лайт с часами.
    fn file_clock(name: &str) -> (PathBuf, Vec<Chan>) {
        let dir = std::env::temp_dir().join(format!("{name}-{}", crate::settings::rand_hex(6)));
        let clock = (1..=4).flat_map(|d| "abcdefg".chars().map(move |c| format!("{c}{d}"))).map(|seg| {
            let folder = dir.join(format!("clock-{seg}"));
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("brightness");
            std::fs::write(&path, "0").unwrap();
            Chan { path, color: seg, color_idx: 3, max: 255, group: 0, last: -1, trig: String::new() }
        }).collect();
        (dir, clock)
    }

    fn firmware_shows(st: &St, hh: u8, mm: u8, value: i64) {
        let mask = clock_digits_mask(hh, mm);
        for c in &st.clock {
            let lit = clock_seg_lit(&c.color, true, &mask).unwrap();
            std::fs::write(&c.path, if lit { value } else { 0 }.to_string()).unwrap();
        }
    }

    fn shown(st: &St) -> Vec<i64> { st.clock.iter().map(|c| read_int(&c.path)).collect() }

    fn inner_of(st: St) -> Inner {
        Inner { st: Mutex::new(st), wake: Condvar::new(), source: Box::new(crate::settings::default_led) }
    }


    /// Шесть цветных светодиодов, как у Мини 2 (без триггера) или у Лайт (кольцо ведёт ядро).
    fn six_leds(name: &str, trigger: &str) -> (PathBuf, Vec<Chan>) {
        let dir = std::env::temp_dir().join(format!("{name}-{}", crate::settings::rand_hex(6)));
        let chans = ["blue", "green", "red"].iter().flat_map(|color| (0..6).map(move |group| (*color, group))).map(|(color, group)| {
            let folder = dir.join(format!("{name}-{color}-ring{}", group + 1));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("brightness"), "0").unwrap();
            std::fs::write(folder.join("trigger"), trigger).unwrap();
            Chan { path: folder.join("brightness"), color: color.into(), color_idx: color_idx(color), max: 255, group, last: -1, trig: String::new() }
        }).collect();
        (dir, chans)
    }




    #[test]
    fn frames_go_faster_while_the_firmware_writes_a_new_minute() {
        let usual = Duration::from_millis(40);
        let at = |ms: u64| digits_wait(usual, Duration::from_millis(60_000 * 7 + ms));
        for ms in [880, 910] {
            assert!(at(ms) <= Duration::from_millis(5), "{ms} мс: цифры видно целый кадр");
        }
        for ms in [0, 300, 1_500, 30_000, 59_990] {
            assert_eq!(at(ms), usual, "{ms} мс: лишняя работа");
        }
        assert_eq!(digits_wait(Duration::from_millis(2), Duration::from_millis(900)), Duration::from_millis(2));
    }




    pub(crate) fn plum_fixture() -> (PathBuf, Arc<Leds>) {
        let dir = std::env::temp_dir().join(format!("plum-led-{}", crate::settings::rand_hex(8)));
        std::fs::create_dir(&dir).unwrap();
        for group in 1..=3 {
            for color in ["red","green","blue"] {
                let node=dir.join(format!("plum:{color}:ring{group}"));
                std::fs::create_dir(&node).unwrap();
                std::fs::write(node.join("max_brightness"),"255").unwrap();
                std::fs::write(node.join("brightness"),if color=="red" {"23"} else {"0"}).unwrap();
                std::fs::write(node.join("trigger"),if color=="red" {"[none] led_ring_fb"} else {"none [led_ring_fb]"}).unwrap();
            }
        }
        for name in ["plum:red:mute","plum:white:clock-a1","plum:sync:clock-0"] {
            let node=dir.join(name);std::fs::create_dir(&node).unwrap();
            std::fs::write(node.join("brightness"),"77").unwrap();
            std::fs::write(node.join("max_brightness"),"255").unwrap();
            std::fs::write(node.join("trigger"),"[none]").unwrap();
        }
        let leds=Leds::new_at(Box::new(|| LedSettings { auto_brightness:false,..crate::settings::default_led() }),&dir);
        leds.set_firmware(false);
        (dir,leds)
    }

    pub(crate) fn cleanup_plum_fixture(dir: PathBuf, leds: Arc<Leds>) {
        drop(leds);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn plum_layout_and_all_virtual_pixels_project_to_only_three_zones() {
        assert_eq!(plum_channel("plum:blue:ring3"),Some((2,2)));
        for name in ["plum:red:ring0","plum:red:ring4","plum:white:ring1","plum:red:ring1-extra","plum:red:mute","plum:white:clock-a1","other:red:ring1"] {
            assert_eq!(plum_channel(name),None);
        }
        for i in 0..RING {
            let mut px=[[0.;3];RING];px[i]=[1.,0.4,0.];
            let result=plum_project(&px);
            let group=i/(RING/3);
            for (g,rgb) in result.iter().enumerate() {
                if group==g { assert!(rgb[0]>0.6 && rgb[1]>0.24 && rgb[1]<rgb[0] && rgb[2]==0.); }
                else { assert_eq!(*rgb,[0.;3]); }
            }
        }
        let uniform=plum_project(&[[0.8,0.3,0.6];RING]);
        assert!(uniform.iter().all(|rgb|rgb.iter().zip([0.8,0.3,0.6]).all(|(&x,y)|(x-y).abs()<1e-10)));
    }

    #[test]
    fn plum_capability_is_exact_and_unknown_trigger_fails_closed() {
        let (dir,leds)=plum_fixture();
        assert!(leds.music_available());
        assert_eq!(leds.hardware_status()["plum_rgb_segments"],3);
        let mut st=leds.inner.st.lock().unwrap();
        assert!(st.plum_ring());
        let missing=st.chans.pop().unwrap();
        assert!(!st.plum_ring() && !st.supports_ring());
        st.chans.push(missing);
        let node=dir.join("plum:blue:ring3");
        std::fs::write(node.join("trigger"),"none [timer]").unwrap();
        st.paint_sysfs_ring(&[[1.,0.,0.];RING],1.);
        assert!(st.idle_overlay.is_none());
        for c in &st.chans {
            assert!(c.trig.is_empty());
            assert_eq!(read_int(&c.path),if c.color_idx==0 {23} else {0});
        }
        assert_eq!(std::fs::read_to_string(node.join("trigger")).unwrap(),"none [timer]");
        drop(st);cleanup_plum_fixture(dir,leds);
    }
}
