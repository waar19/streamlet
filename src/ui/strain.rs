//! Por qué se corta la imagen en directo: la composición llega tarde (GPU
//! ocupada), el codificador no da abasto (GPU o procesador) o la conexión no
//! deja salir el vídeo. Compara los contadores del motor en una ventana de
//! unos segundos y avisa de cada causa como mucho cada dos minutos.

use crate::engine::Stats;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Lo que se mira hacia atrás para calcular cuánto se pierde.
const WINDOW: Duration = Duration::from_secs(10);
/// Hace falta al menos esto de historia para juzgar (un pico suelto no cuenta).
const MIN_SPAN: Duration = Duration::from_secs(5);
/// Proporción de imágenes perdidas a partir de la que se avisa.
const THRESHOLD: f64 = 0.02;
/// Y un mínimo absoluto, para no avisar por dos imágenes.
const MIN_LOST: u64 = 5;
/// Una misma causa no se repite antes de esto.
const COOLDOWN: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// La composición no llega a tiempo: la GPU está ocupada con otra cosa.
    Render,
    /// El codificador pierde imágenes; `hardware` dice si es la gráfica.
    Encoder { hardware: bool },
    /// Los destinos descartan vídeo: la subida no da abasto.
    Network,
}

/// Cuántas imágenes se perdieron de cuántas, en la ventana.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loss {
    pub lost: u64,
    pub of: u64,
    pub secs: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct Counters {
    lagged: u64,
    dropped: u64,
    encoded: u64,
    net_dropped: u64,
    net_total: u64,
}

impl Counters {
    fn of(stats: &Stats) -> Self {
        Self {
            lagged: stats.frames_lagged,
            dropped: stats.frames_dropped,
            encoded: stats.frames_encoded,
            net_dropped: stats.dests.iter().map(|d| d.dropped_frames).sum(),
            net_total: stats.dests.iter().map(|d| d.total_frames).sum(),
        }
    }
}

#[derive(Default)]
pub struct StrainWatch {
    samples: VecDeque<(Instant, Counters)>,
    warned: Vec<(Cause, Instant)>,
}

impl StrainWatch {
    /// Las causas nuevas desde la última vez (vacío si no se emite ni graba).
    pub fn update(&mut self, now: Instant, stats: &Stats) -> Vec<(Cause, Loss)> {
        if !stats.streaming && !stats.recording {
            self.samples.clear();
            return Vec::new();
        }
        let current = Counters::of(stats);
        // Un contador que baja (otro directo, codificadores nuevos) empieza la cuenta.
        if self.samples.back().is_some_and(|(_, c)| c.encoded > current.encoded || c.net_total > current.net_total) {
            self.samples.clear();
        }
        self.samples.push_back((now, current));
        while self.samples.len() > 2 && self.samples.get(1).is_some_and(|(t, _)| now.saturating_duration_since(*t) >= WINDOW) {
            self.samples.pop_front();
        }
        let Some(&(since, before)) = self.samples.front() else { return Vec::new() };
        let span = now.saturating_duration_since(since);
        if span < MIN_SPAN {
            return Vec::new();
        }
        let delta = |a: u64, b: u64| a.saturating_sub(b);
        let lagged = delta(current.lagged, before.lagged);
        let dropped = delta(current.dropped, before.dropped);
        let encoded = delta(current.encoded, before.encoded);
        let net_dropped = delta(current.net_dropped, before.net_dropped);
        let net_total = delta(current.net_total, before.net_total);
        let hardware = stats.encoders.iter().all(|e| e.hardware != Some(false));
        let secs = span.as_secs();
        let candidates = [
            (Cause::Render, Loss { lost: lagged, of: encoded + lagged, secs }),
            (Cause::Encoder { hardware }, Loss { lost: dropped, of: encoded + dropped, secs }),
            (Cause::Network, Loss { lost: net_dropped, of: net_total, secs }),
        ];
        self.warned.retain(|(_, at)| now.saturating_duration_since(*at) < COOLDOWN);
        let mut out = Vec::new();
        for (cause, loss) in candidates {
            let heavy = loss.lost >= MIN_LOST && loss.of > 0 && loss.lost as f64 / loss.of as f64 >= THRESHOLD;
            if heavy && !self.warned.iter().any(|(c, _)| *c == cause) {
                self.warned.push((cause, now));
                out.push((cause, loss));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::DestStats;

    fn stats(encoded: u64, dropped: u64, lagged: u64, net: (u64, u64)) -> Stats {
        Stats {
            streaming: true,
            frames_encoded: encoded,
            frames_dropped: dropped,
            frames_lagged: lagged,
            dests: vec![DestStats { id: 1, state: None, kbps: 0, dropped_frames: net.0, total_frames: net.1 }],
            ..Stats::default()
        }
    }

    /// Un segundo a 60 fps en el que se pierde `per_sec` en cada sitio.
    fn run(watch: &mut StrainWatch, start: Instant, secs: u64, lost: (u64, u64, u64)) -> Vec<(Cause, Loss)> {
        let mut found = Vec::new();
        for s in 0..=secs {
            let st = stats(60 * s, lost.0 * s, lost.1 * s, (lost.2 * s, 60 * s));
            found.extend(watch.update(start + Duration::from_secs(s), &st));
        }
        found
    }

    #[test]
    fn a_saturated_encoder_is_named_once() {
        let mut watch = StrainWatch::default();
        let found = run(&mut watch, Instant::now(), 30, (3, 0, 0));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, Cause::Encoder { hardware: true });
        assert!(found[0].1.lost >= MIN_LOST);
    }

    #[test]
    fn each_cause_is_told_apart() {
        let start = Instant::now();
        let causes = |lost| run(&mut StrainWatch::default(), start, 12, lost).into_iter().map(|(c, _)| c).collect::<Vec<_>>();
        assert_eq!(causes((0, 2, 0)), [Cause::Render]);
        assert_eq!(causes((0, 0, 4)), [Cause::Network]);
        assert_eq!(causes((0, 0, 0)), []);
    }

    #[test]
    fn a_short_burst_is_not_reported() {
        let mut watch = StrainWatch::default();
        let start = Instant::now();
        // Seis imágenes de golpe y después nada: menos del 2 % en la ventana.
        let mut found = Vec::new();
        for s in 0..=20u64 {
            let lost = if s >= 3 { 6 } else { 0 };
            found.extend(watch.update(start + Duration::from_secs(s), &stats(600 * s, lost, 0, (0, 0))));
        }
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn nothing_is_watched_off_air() {
        let mut watch = StrainWatch::default();
        let start = Instant::now();
        let mut found = Vec::new();
        for s in 0..=20u64 {
            let mut st = stats(60 * s, 10 * s, 0, (0, 0));
            st.streaming = false;
            found.extend(watch.update(start + Duration::from_secs(s), &st));
        }
        assert!(found.is_empty());
    }
}
