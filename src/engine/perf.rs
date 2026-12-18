//! Tiempos de cada imagen para el banco de rendimiento (`--selftest --perf`).
//!
//! Con `MIDULIVE_FRAME_TIMINGS=1` cada imagen se escribe en el log (para
//! mirar a mano); con `--perf` se acumula aquí, sin tocar el disco en cada
//! imagen, y el selftest la resume en percentiles al final. Funciona igual en
//! Linux, Windows y macOS: el banco no depende de scripts de cada sistema.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static COLLECT: AtomicBool = AtomicBool::new(false);
static SAMPLES: Mutex<Vec<FrameSample>> = Mutex::new(Vec::new());
/// Una hora a 60 fps son 216 000: de sobra para cualquier pasada del banco.
const MAX_SAMPLES: usize = 500_000;

/// Lo que tardó una vuelta del hilo de composición.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameSample {
    /// Toda la vuelta (componer, leer de la GPU, entregar al codificador…).
    pub total_ms: f32,
    /// Sólo el programa: componer y esperar a leerlo de la GPU.
    pub program_ms: f32,
    /// Se pasó del plazo de una imagen (1/fps).
    pub late: bool,
}

/// Empieza a acumular tiempos (lo llama el selftest antes de crear el motor).
pub fn collect() {
    COLLECT.store(true, Ordering::Relaxed);
}

/// ¿Hay que medir cada imagen? (para el log o para el banco).
pub fn enabled() -> bool {
    COLLECT.load(Ordering::Relaxed) || log_each_frame()
}

/// ¿Se escribe cada imagen en el log?
pub fn log_each_frame() -> bool {
    std::env::var_os("MIDULIVE_FRAME_TIMINGS").is_some_and(|v| v == "1")
}

pub fn record(sample: FrameSample) {
    if COLLECT.load(Ordering::Relaxed) {
        let mut samples = SAMPLES.lock();
        if samples.len() < MAX_SAMPLES {
            samples.push(sample);
        }
    }
}

/// Lo acumulado hasta ahora (y empieza de cero).
pub fn take() -> Vec<FrameSample> {
    std::mem::take(&mut *SAMPLES.lock())
}

/// Resumen de una pasada: percentiles de la vuelta completa y del programa.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Summary {
    pub frames: usize,
    pub p50_ms: f32,
    pub p95_ms: f32,
    pub p99_ms: f32,
    pub max_ms: f32,
    pub program_p95_ms: f32,
    /// Imágenes que se pasaron de plazo, en %.
    pub late_percent: f32,
}

pub fn summarize(samples: &[FrameSample]) -> Option<Summary> {
    if samples.is_empty() {
        return None;
    }
    let sorted = |f: fn(&FrameSample) -> f32| {
        let mut v: Vec<f32> = samples.iter().map(f).collect();
        v.sort_by(f32::total_cmp);
        v
    };
    let total = sorted(|s| s.total_ms);
    let program = sorted(|s| s.program_ms);
    let late = samples.iter().filter(|s| s.late).count();
    Some(Summary {
        frames: samples.len(),
        p50_ms: percentile(&total, 50.0),
        p95_ms: percentile(&total, 95.0),
        p99_ms: percentile(&total, 99.0),
        max_ms: total[total.len() - 1],
        program_p95_ms: percentile(&program, 95.0),
        late_percent: late as f32 * 100.0 / samples.len() as f32,
    })
}

/// Percentil por rango más cercano sobre valores ya ordenados.
fn percentile(sorted: &[f32], q: f32) -> f32 {
    let rank = ((q / 100.0) * sorted.len() as f32).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(total_ms: f32, late: bool) -> FrameSample {
        FrameSample { total_ms, program_ms: total_ms / 2.0, late }
    }

    #[test]
    fn the_summary_gives_nearest_rank_percentiles() {
        // 1..=100 ms: el p50 es 50, el p95 95, el p99 99 y el máximo 100.
        let samples: Vec<_> = (1..=100).rev().map(|ms| frame(ms as f32, ms > 90)).collect();
        let s = summarize(&samples).unwrap();
        assert_eq!((s.frames, s.p50_ms, s.p95_ms, s.p99_ms, s.max_ms), (100, 50.0, 95.0, 99.0, 100.0));
        assert_eq!(s.program_p95_ms, 47.5);
        assert_eq!(s.late_percent, 10.0);
    }

    #[test]
    fn a_single_frame_is_every_percentile() {
        let s = summarize(&[frame(7.0, false)]).unwrap();
        assert_eq!((s.p50_ms, s.p99_ms, s.max_ms, s.late_percent), (7.0, 7.0, 7.0, 0.0));
        assert_eq!(summarize(&[]), None);
    }
}
