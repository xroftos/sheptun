//! Замена station/jarvis_bio.c: ReDimNet2-B0 на tract, тот же протокол `--bio`.
//! Модель `redimnet2-b0.onnx` лежит рядом с программой.
//!
//! Режимы:
//!   --bio       один запрос: stdin [u32_le n][s16le] (или просто s16le), ответ — строка JSON.
//!   --selftest  тон вместо голоса: проверяем только, что модель считается.
//!   --serve     демон: модель грузится один раз, дальше на каждый запрос
//!               [u32_le n][s16le] отвечаем строкой JSON. Первой строкой
//!               печатаем {"ready":true,...} — ядро ждёт её с большим таймаутом.
//!
//! Инференс занимает секунды, а загрузка и оптимизация графика tract на CPU
//! капсулы — до двадцати: одношотовый запуск из ядра не укладывался в лимит,
//! поэтому для биометрии ядро держит --serve и грузит модель при старте.
use std::io::{Read, Write};
use tract_onnx::prelude::*;

const MODEL_TAG: &str = "redimnet2-b0-vox2";
/// Вход модели фиксирован: короткую запись повторяем по кругу, от длинной берём начало.
const WINDOW: usize = 16000 * 3;
/// Ниже столько отсчётов голос не бинаризуем: пустой шум даст случайный вектор.
const MIN_SAMPLES: usize = 8000;

type Model = std::sync::Arc<TypedRunnableModel>;

struct Engine {
    model: Model,
}

impl Engine {
    fn load() -> TractResult<Self> {
        let path = std::env::current_exe()?.with_file_name("redimnet2-b0.onnx");
        let model = tract_onnx::onnx()
            .with_ignore_output_shapes(true)
            .model_for_path(path)?
            .with_input_fact(0, f32::fact([1, WINDOW]).into())?
            .into_optimized()?
            .into_runnable()?;
        Ok(Self { model })
    }

    fn embed(&mut self, pcm: &[i16]) -> TractResult<Vec<f32>> {
        let wave: Vec<f32> = pcm.iter().cycle().take(WINDOW).map(|&s| s as f32 / 32768.0).collect();
        let out = self.model.run(tvec!(Tensor::from_shape(&[1, WINDOW], &wave)?.into()))?;
        let mut emb: Vec<f32> = out[0].to_plain_array_view::<f32>()?.iter().copied().collect();
        let norm = emb.iter().map(|x| x * x).sum::<f32>().sqrt();
        if !norm.is_finite() || norm < 1e-6 {
            return Err(TractError::msg("пустой эмбеддинг"));
        }
        emb.iter_mut().for_each(|x| *x /= norm);
        Ok(emb)
    }
}

/// Ответ одной строкой — так же, как отвечал --bio.
fn answer(emb: &[f32], frames: usize) {
    let list: Vec<String> = emb.iter().map(|x| format!("{x:.6}")).collect();
    // Возраст и пол эта модель не определяет: age 0 означает «не ребёнок».
    println!(
        "{{\"ok\":true,\"emb\":[{}],\"age\":0.0,\"gender\":0.0,\"frames\":{},\"model\":\"{MODEL_TAG}\",\"stock\":false}}",
        list.join(","),
        frames
    );
}

fn fail(code: i32, rc: i32, why: &str) -> ! {
    eprintln!("jarvis-bio: {why}");
    println!("{{\"ok\":false,\"rc\":{rc}}}");
    std::process::exit(code);
}

/// stdin: [u32_le n][s16le] или просто s16le, 16 кГц моно.
fn read_pcm() -> Vec<i16> {
    let mut raw = Vec::new();
    let _ = std::io::stdin().take(16000 * 60 * 2 + 4).read_to_end(&mut raw);
    let has_header = raw.len() >= 4
        && (u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize)
            .checked_mul(2)
            == Some(raw.len() - 4);
    raw[if has_header { 4 } else { 0 }..]
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect()
}

fn read_exact_or_eof(mut rd: impl Read, buf: &mut [u8]) -> std::io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = rd.read(&mut buf[filled..])?;
        if n == 0 {
            return Ok(false); // EOF
        }
        filled += n;
    }
    Ok(true)
}

fn serve() {
    let mut engine = match Engine::load() {
        Ok(engine) => engine,
        Err(e) => fail(3, -2, &format!("модель голоса не открылась: {e:#}").replace('\n', " ")),
    };
    // Готовность: ядро ждёт эту строку, пока грузится модель.
    println!("{{\"ready\":true,\"model\":\"{MODEL_TAG}\",\"emb_dim\":{}}}", 192);
    let _ = std::io::stdout().flush();
    let stdin = std::io::stdin();
    loop {
        let mut head = [0u8; 4];
        if !read_exact_or_eof(&stdin, &mut head).unwrap_or(false) {
            return; // EOF — ядро закрылось, выходим спокойно
        }
        let n = u32::from_le_bytes(head) as usize;
        if n == 0 || n > 16000 * 60 {
            println!("{{\"ok\":false,\"rc\":-1}}"); // некорректная длина — пропускаем запрос
            let _ = std::io::stdout().flush();
            continue;
        }
        let mut raw = vec![0u8; n * 2];
        if !read_exact_or_eof(&stdin, &mut raw).unwrap_or(false) {
            return; // обрыв посреди запроса
        }
        let pcm: Vec<i16> = raw.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        if pcm.len() < MIN_SAMPLES {
            println!("{{\"ok\":false,\"rc\":-1}}");
            let _ = std::io::stdout().flush();
            continue;
        }
        match engine.embed(&pcm) {
            Ok(emb) => answer(&emb, pcm.len().min(WINDOW) / 160),
            Err(e) => {
                eprintln!("jarvis-bio: {e:#}");
                println!("{{\"ok\":false,\"rc\":-3}}");
            }
        }
        let _ = std::io::stdout().flush();
    }
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode == "--serve" {
        serve();
        std::process::exit(0);
    }
    let pcm = match mode.as_str() {
        "--bio" => read_pcm(),
        // тон вместо голоса: проверяем только, что модель считается
        "--selftest" => (0..48000)
            .map(|i| (8000.0 * (i as f32 * 220.0 * std::f32::consts::TAU / 16000.0).sin()) as i16)
            .collect(),
        "--ca" => fail(4, -1, "контрактивация в этой сборке не поддерживается"),
        _ => {
            eprintln!("usage: jarvis-bio [--bio | --selftest | --serve]");
            std::process::exit(1);
        }
    };
    if pcm.len() < MIN_SAMPLES {
        fail(3, -1, "слишком короткая запись");
    }
    let mut engine = match Engine::load() {
        Ok(engine) => engine,
        Err(e) => fail(3, -2, &format!("модель голоса не открылась: {e:#}").replace('\n', " ")),
    };
    let emb = match engine.embed(&pcm) {
        Ok(e) => e,
        Err(e) => fail(3, -2, &format!("модель голоса не открылась: {e:#}").replace('\n', " ")),
    };
    if mode == "--selftest" {
        println!("{{\"ok\":true,\"model\":\"{MODEL_TAG}\",\"emb_dim\":{}}}", emb.len());
        return;
    }
    answer(&emb, pcm.len().min(WINDOW) / 160);
}
