//! Reloj y diagnóstico del vídeo directo. Tiempos de presentación en ms,
//! independientes de la frecuencia de refresco del compositor.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const RETRY_MS: u64 = 250;

pub(super) struct Keyframes {
    interval_ms: u64,
    confirmed: Option<u64>,
    pending: Option<(u64, u64)>,
}

impl Keyframes {
    pub(super) fn new(frames: u32, fps: u32) -> Self {
        Self {
            interval_ms: (u64::from(frames) * 1000 / u64::from(fps.max(1))).max(1),
            confirmed: None,
            pending: None,
        }
    }

    /// Sólo se llama al entrar un cuadro real en NVENC. No se acumulan
    /// peticiones si se detiene WGC ni se cuentan cuadros de la vista previa.
    pub(super) fn request(&mut self, pts: u64, explicit: bool) -> bool {
        if let Some((first, sent)) = self.pending {
            if pts >= sent && pts - sent < RETRY_MS {
                return false;
            }
            self.pending = Some((first.min(pts), pts));
            return true;
        } else if !explicit
            && let Some(last) = self.confirmed
            && pts >= last
            && pts - last < self.interval_ms
        {
            return false;
        }
        self.pending = Some((pts, pts));
        true
    }

    /// Sólo la salida confirma una imagen clave. Una imagen anterior que
    /// seguía en vuelo no satisface una petición posterior.
    pub(super) fn confirm(&mut self, pts: u64) {
        if self.pending.is_some_and(|(first, _)| pts >= first) {
            self.pending = None;
        }
        self.confirmed = Some(pts);
    }
}

/// Histograma fijo con resolución de 1 ms. El último cubo agrupa 250 ms o más.
struct Intervals {
    bins: [u32; 251],
    count: u32,
    maximum: u64,
    over_50: u32,
}

impl Default for Intervals {
    fn default() -> Self {
        Self {
            bins: [0; 251],
            count: 0,
            maximum: 0,
            over_50: 0,
        }
    }
}

impl Intervals {
    fn add(&mut self, ms: u64) {
        self.bins[ms.min(250) as usize] += 1;
        self.count += 1;
        self.maximum = self.maximum.max(ms);
        self.over_50 += u32::from(ms > 50);
    }

    fn percentile(&self, p: u32) -> usize {
        let rank = (self.count * p).div_ceil(100);
        let mut total = 0;
        self.bins
            .iter()
            .position(|&n| {
                total += n;
                total >= rank
            })
            .unwrap_or(250)
    }
}

/// Separa los intervalos de presentación de las llegadas al hilo de cada etapa.
/// Memoria fija y un resumen cada cinco segundos, sin guardar vídeo ni audio.
#[derive(Default)]
pub struct Cadence {
    start: Option<Instant>,
    previous: Option<(u64, Instant)>,
    pts: Intervals,
    arrivals: Intervals,
    backwards: u32,
    max_gop: u64,
    last_key: Option<u64>,
}

impl Cadence {
    pub fn observe(&mut self, stage: &'static str, pts_ms: u64, keyframe: bool) {
        let now = Instant::now();
        if let Some(trace) = TRACE.get() {
            trace.sample(stage, pts_ms, keyframe);
        }
        let since = *self.start.get_or_insert(now);
        if let Some((pts, arrival)) = self.previous.replace((pts_ms, now)) {
            self.backwards += u32::from(pts_ms <= pts);
            self.pts.add(pts_ms.saturating_sub(pts));
            self.arrivals
                .add(now.duration_since(arrival).as_millis() as u64);
        }
        if keyframe && let Some(prev) = self.last_key.replace(pts_ms) {
            self.max_gop = self.max_gop.max(pts_ms.saturating_sub(prev));
        }
        if now.duration_since(since) >= Duration::from_secs(5) {
            self.report(stage);
            self.start = Some(now);
        }
    }

    pub fn report(&mut self, stage: &str) {
        if self.pts.count == 0 {
            return;
        }
        let report_start = FrameTrace::mark();
        log::info!(
            "Cadencia {stage} n={} PTS ms p50={} p95={} p99={} max={} >50={} sin_avance={} llegada_ms_p99={} GOP_max_ms={}",
            self.pts.count,
            self.pts.percentile(50),
            self.pts.percentile(95),
            self.pts.percentile(99),
            self.pts.maximum,
            self.pts.over_50,
            self.backwards,
            self.arrivals.percentile(99),
            self.max_gop
        );
        FrameTrace::end(report_start, "cadence", stage);
        self.pts = Intervals::default();
        self.arrivals = Intervals::default();
        self.backwards = 0;
        self.max_gop = 0;
    }
}

// Sólo se activa en la prueba por fases, que hace una grabación por proceso.
// Un vector por etapa evita serializar captura, codificador y grabador.
const STAGES: [&str; 9] = [
    "WGC",
    "NV12",
    "NVENC",
    "AMF",
    "salida",
    "RAM",
    "MP4",
    "WGC-ref",
    "WGC-filter",
];
static TRACE: OnceLock<FrameTrace> = OnceLock::new();

#[derive(Default)]
struct Samples {
    rows: Vec<(i64, u64, bool)>,
    omitted: u64,
}

pub struct FrameTrace {
    stages: [Mutex<Samples>; STAGES.len()],
    events: Mutex<Vec<(i64, i64, &'static str, String)>>,
}

impl FrameTrace {
    pub fn begin(seconds: u64) -> &'static Self {
        let capacity = (seconds.min(900) as usize + 2) * 60;
        TRACE.get_or_init(|| Self {
            events: Mutex::new(Vec::with_capacity(capacity / 2)),
            stages: std::array::from_fn(|_| {
                Mutex::new(Samples {
                    rows: Vec::with_capacity(capacity),
                    omitted: 0,
                })
            }),
        })
    }

    /// Sólo para operaciones periódicas del diagnóstico. Nunca emitir un
    /// mensaje desde aquí, porque el propio registro puede ser lo medido.
    pub fn mark() -> Option<i64> {
        TRACE.get()?;
        let mut qpc = 0;
        // SAFETY: el contador se escribe en un entero local válido.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut qpc) };
        Some(qpc)
    }

    pub fn end(start: Option<i64>, kind: &'static str, stage: &str) {
        if let (Some(start), Some(trace), Some(stop)) = (start, TRACE.get(), Self::mark()) {
            let mut events = trace.events.lock().unwrap_or_else(|e| e.into_inner());
            if events.len() < events.capacity() {
                events.push((start, stop, kind, stage.to_owned()));
            }
        }
    }

    fn sample(&self, stage: &str, pts_ms: u64, keyframe: bool) {
        use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
        let mut qpc = 0;
        // SAFETY: el contador se escribe en un entero local válido.
        unsafe { QueryPerformanceCounter(&mut qpc) };
        self.sample_at(stage, qpc, pts_ms, keyframe);
    }

    pub(super) fn filter_sample(stage: &str, qpc: i64, slot: u64, fps: u32) {
        if let Some(trace) = TRACE.get() {
            trace.sample_at(
                stage,
                qpc,
                slot.saturating_mul(1000) / u64::from(fps.max(1)),
                false,
            );
        }
    }

    fn sample_at(&self, stage: &str, qpc: i64, pts_ms: u64, keyframe: bool) {
        let Some(index) = STAGES.iter().position(|&name| name == stage) else {
            return;
        };
        let mut samples = self.stages[index].lock().unwrap_or_else(|e| e.into_inner());
        if samples.rows.len() < samples.rows.capacity() {
            samples.rows.push((qpc, pts_ms, keyframe));
        } else {
            samples.omitted += 1;
        }
    }

    /// Después del cierre del MP4. Las filas se agrupan por etapa, cada
    /// una con su propia secuencia. Al descartar se pueden desalinear.
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        use std::io::{BufWriter, Write};
        use windows_sys::Win32::System::Performance::QueryPerformanceFrequency;
        let mut hz = 0;
        // SAFETY: la frecuencia se escribe en un entero local válido.
        if unsafe { QueryPerformanceFrequency(&mut hz) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut file = BufWriter::new(std::fs::File::create_new(path)?);
        writeln!(file, "stage\tseq\tqpc\thz\tpts_ms\tkeyframe")?;
        let mut omitted = 0;
        for (stage, samples) in STAGES.iter().zip(&self.stages) {
            let data = std::mem::take(&mut *samples.lock().unwrap_or_else(|e| e.into_inner()));
            omitted += data.omitted;
            for (i, (qpc, pts, key)) in data.rows.into_iter().enumerate() {
                writeln!(file, "{stage}\t{i}\t{qpc}\t{hz}\t{pts}\t{}", u8::from(key))?;
            }
        }
        file.flush()?;
        let mut events =
            std::mem::take(&mut *self.events.lock().unwrap_or_else(|e| e.into_inner()));
        events.sort_unstable_by_key(|e| e.0);
        let mut sidecar = BufWriter::new(std::fs::File::create_new(
            path.with_extension("events.tsv"),
        )?);
        writeln!(sidecar, "kind\tstage\tstart_qpc\tend_qpc\thz")?;
        for (start, stop, kind, stage) in events {
            writeln!(sidecar, "{kind}\t{stage}\t{start}\t{stop}\t{hz}")?;
        }
        sidecar.flush()?;
        if omitted != 0 {
            return Err(std::io::Error::other(format!(
                "traza incompleta, {omitted} muestras omitidas"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_seconds_even_when_the_source_slows_down() {
        for actual in [60, 30, 15] {
            let mut clock = Keyframes::new(120, 60);
            let mut keys = Vec::new();
            for i in 0..=actual * 6 {
                let pts = i * 1000 / actual;
                if clock.request(pts, false) {
                    clock.confirm(pts);
                    keys.push(pts);
                }
            }
            assert_eq!(keys, [0, 2000, 4000, 6000]);
        }
    }

    #[test]
    fn irregular_input_requests_only_at_the_first_available_frame() {
        let mut clock = Keyframes::new(120, 60);
        let mut keys = Vec::new();
        for pts in [0, 17, 1983, 2016, 4000, 4015, 4050, 10400, 10417] {
            if clock.request(pts, false) {
                clock.confirm(pts);
                keys.push(pts);
            }
        }
        assert_eq!(keys, [0, 2016, 4050, 10400]);
    }

    #[test]
    fn retries_until_confirmed_including_recovery() {
        let mut clock = Keyframes::new(120, 60);
        clock.confirm(0);
        assert!(clock.request(700, true));
        clock.confirm(650);
        assert!(!clock.request(730, false));
        assert!(clock.request(950, false));
        clock.confirm(700);
        assert!(!clock.request(2699, false));
        assert!(clock.request(2700, false));
    }

    #[test]
    fn pauses_and_late_samples_are_visible_without_unbounded_storage() {
        let mut cadence = Cadence::default();
        for pts in [0, 16, 32, 82, 133, 133, 100, 600] {
            cadence.observe("test", pts, pts == 0 || pts == 600);
        }
        assert_eq!(cadence.pts.percentile(50), 16);
        assert_eq!(cadence.pts.percentile(99), 250);
        assert_eq!(cadence.pts.maximum, 500);
        assert_eq!(cadence.pts.over_50, 2);
        assert_eq!(cadence.backwards, 2);
        assert_eq!(cadence.max_gop, 600);
    }
}
