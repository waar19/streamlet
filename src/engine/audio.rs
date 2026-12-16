//! Mezclador de audio (48 kHz estéreo float) y codificador AAC-LC (AudioToolbox).

use super::flv::{self, MediaPacket};
use super::voice::{ClipDetector, LIMITER_LOOKAHEAD, Limiter, VoiceChain};
use anyhow::{Result, bail};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const SAMPLE_RATE: u32 = 48_000;
pub const BLOCK_FRAMES: usize = 1024;
const CHANNELS: usize = 2;
/// Latencia máxima acumulada por entrada antes de descartar (≈170 ms).
const MAX_BUFFERED: usize = BLOCK_FRAMES * 8;

/// Lo que se espera a que llegue el audio antes de mezclar un bloque. En
/// Linux (PipeWire) y Windows cada captura entrega paquetes de 10 a 43 ms al
/// terminarlos y con unos ms de retraso: sin esperar, el final de casi cada
/// bloque saldría en silencio y su audio se tiraría al llegar. Las marcas de
/// tiempo no cambian (la sincronía con el vídeo tampoco): el audio sólo sale
/// este rato más tarde. Core Audio entrega antes de la hora.
pub(crate) const INPUT_LATENCY: Duration = Duration::from_millis(if cfg!(target_os = "macos") { 0 } else { 50 });

/// Cuándo se mezcla el bloque que termina en `block_end`.
fn mix_due(block_end: Instant) -> Instant {
    block_end + INPUT_LATENCY
}
/// Retardo máximo de una entrada (ver `AudioInput::set_delay`).
pub const MAX_DELAY: Duration = Duration::from_millis(1000);

fn sample_distance_of(d: Duration) -> usize {
    (d.as_nanos() * SAMPLE_RATE as u128 / 1_000_000_000) as usize
}
const PRIME_LEVEL: usize = BLOCK_FRAMES * 2;
/// Desfase máximo absorbido como flujo continuo (25 ms = 1200 muestras):
/// evita insertar ceros o recortar muestras por el jitter de los relojes de captura.
const JITTER_TOLERANCE: usize = SAMPLE_RATE as usize / 40;
/// Desfase sostenido (≈4 ms) a partir del cual se corrige la deriva del reloj
/// del dispositivo con una muestra de más o de menos por paquete: muy por
/// encima del jitter de entrega y muy por debajo de `JITTER_TOLERANCE`. Sin
/// esto, un micro USB a 50 ppm acumula 25 ms en unos minutos y se corrige de
/// golpe (un corte con fundido audible) decenas de veces en un directo largo.
const DRIFT_SLIP: usize = SAMPLE_RATE as usize / 250;

fn load_f32(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}

fn store_f32(a: &AtomicU32, v: f32) {
    a.store(v.to_bits(), Ordering::Relaxed);
}

/// Una entrada del mezclador (micrófono, audio del sistema…).
pub struct AudioInput {
    buf: Mutex<InputBuffer>,
    resampler: Mutex<Resampler>,
    resampled: AtomicBool,
    primed: AtomicBool,
    volume: AtomicU32,
    muted: AtomicBool,
    peak: [AtomicU32; 2],
    /// Marca de tiempo (ns) del último push; para saber si la entrada está viva.
    last_push_ns: AtomicU64,
    /// Última señal no silenciosa que realmente llegó a la mezcla.
    #[cfg(windows)]
    last_mixed_signal_ns: AtomicU64,
    /// Retardo (ns) que se suma a la marca de tiempo de cada paquete.
    delay: AtomicU64,
    /// Micrófono: si sólo llega señal por un canal, se oye por los dos.
    fix_one_sided: bool,
    /// Paso alto y compresor (ver `voice`), antes del volumen.
    voice_processing: AtomicBool,
    /// Micrófono: vigila si la señal ya llega recortada del dispositivo.
    detect_clips: bool,
    /// Marca de tiempo (ns) del último recorte en la entrada.
    last_clip_ns: AtomicU64,
    /// Último aviso en el registro y recortes contados desde entonces.
    clip_log: Mutex<(u64, u32)>,
    /// Si se oye en el directo y si se graba (ver `Mixer::start_record_audio`).
    to_stream: AtomicBool,
    to_record: AtomicBool,
    /// Canal del mezclador al que pertenece (`CHANNEL_*`; 0 = ninguno, como el
    /// audio de un vídeo). Decide su pista propia en la grabación.
    channel: AtomicU8,
}

/// Etiquetas de canal (ver `AudioInput::set_channel`). Las apps van desde `CHANNEL_FIRST_APP`.
pub const CHANNEL_MIC: u8 = 1;
pub const CHANNEL_SYSTEM: u8 = 2;
pub const CHANNEL_FIRST_APP: u8 = 3;

/// Tiempo que el mezclador muestra el aviso de saturación tras un recorte.
const CLIP_HOLD_NS: u64 = 3_000_000_000;
/// Como mucho un aviso de saturación por minuto en el registro.
const CLIP_LOG_INTERVAL_NS: u64 = 60_000_000_000;

#[derive(Default)]
struct InputBuffer {
    samples: VecDeque<[f32; CHANNELS]>,
    /// Ancla temporal cuando la fuente tiene reloj de presentación: instante de
    /// referencia y muestras ya consumidas desde él (sin acumular redondeos a ns).
    anchor: Option<(Instant, u64)>,
    /// Lo siguiente que llegue debe entrar con fundido (el último paquete se
    /// descartó entero tras un fundido de salida).
    fade_next: bool,
    one_sided: OneSided,
    voice: VoiceChain,
    /// Si el último bloque pasó por `voice` (al reactivarlo se parte de cero).
    voice_active: bool,
    clips: ClipDetector,
}

/// Detecta un micro que sólo entrega por un canal (una interfaz de dos entradas
/// con el micro en la 1): sin esto, la voz saldría sólo por la izquierda.
#[derive(Default)]
struct OneSided {
    /// Canal que se copia al otro.
    active: Option<usize>,
    /// Muestras seguidas con señal en un solo canal / en los dos.
    one: usize,
    both: usize,
}

/// Con señal: por encima de -50 dBFS (RMS del paquete).
const ONE_SIDED_SIGNAL: f32 = 0.003;
/// El otro canal, 40 dB (o más) por debajo: mudo.
const ONE_SIDED_RATIO: f32 = 0.01;
/// Un segundo seguido antes de cambiar de modo.
const ONE_SIDED_HOLD: usize = SAMPLE_RATE as usize;

impl OneSided {
    /// Analiza las muestras recién añadidas y, si toca, copia el canal con voz al otro.
    fn process(&mut self, samples: &mut VecDeque<[f32; CHANNELS]>, from: usize) {
        let n = samples.len().saturating_sub(from);
        if n == 0 {
            return;
        }
        let mut energy = [0f32; 2];
        for s in samples.range(from..) {
            energy[0] += s[0] * s[0];
            energy[1] += s[1] * s[1];
        }
        let rms = energy.map(|e| (e / n as f32).sqrt());
        let loud = if rms[0] >= rms[1] { 0 } else { 1 };
        if rms[loud] > ONE_SIDED_SIGNAL {
            if rms[1 - loud] < rms[loud] * ONE_SIDED_RATIO {
                self.one += n;
                self.both = 0;
                if self.active.is_none() && self.one >= ONE_SIDED_HOLD {
                    self.active = Some(loud);
                    log::info!("Micrófono: sólo llega señal por el canal {}; se oye por los dos", if loud == 0 { "izquierdo" } else { "derecho" });
                }
            } else if rms[1 - loud] >= rms[loud] * 0.1 {
                self.both += n;
                self.one = 0;
                if self.active.is_some() && self.both >= ONE_SIDED_HOLD {
                    self.active = None;
                    log::info!("Micrófono: llega señal por los dos canales; vuelve a estéreo");
                }
            }
        }
        if let Some(ch) = self.active {
            for s in samples.range_mut(from..) {
                s[1 - ch] = s[ch];
            }
        }
    }
}

impl InputBuffer {
    fn start(&self) -> Option<Instant> {
        self.anchor.map(|(origin, pos)| origin + sample_duration_u64(pos))
    }

    fn end(&self) -> Option<Instant> {
        self.anchor.map(|(origin, pos)| origin + sample_duration_u64(pos + self.samples.len() as u64))
    }

    fn advance(&mut self, samples: usize) {
        if let Some((_, pos)) = &mut self.anchor {
            *pos += samples as u64;
        }
    }
}

fn sample_duration_u64(samples: u64) -> Duration {
    Duration::from_nanos((u128::from(samples) * 1_000_000_000 / u128::from(SAMPLE_RATE)) as u64)
}

#[cfg(test)]
fn sample_duration(samples: usize) -> Duration {
    sample_duration_u64(samples as u64)
}

fn sample_distance(later: Instant, earlier: Instant) -> usize {
    ((later.saturating_duration_since(earlier).as_nanos() * u128::from(SAMPLE_RATE) + 500_000_000)
        / 1_000_000_000) as usize
}

/// Sello de tiempo de los bloques de una captura. La hora de llegada no sirve:
/// con el equipo cargado (un juego), el hilo de captura se atasca y entrega
/// varios bloques de golpe; el mezclador vería un hueco (y metería silencio) y
/// luego un solapamiento (y recortaría audio). Se usa la marca de tiempo de la
/// propia captura (PTS), anclada a la llegada del primer bloque.
#[derive(Default)]
pub struct CaptureClock {
    anchor: Option<(Instant, Duration)>,
}

impl CaptureClock {
    /// Más lejos que esto de la llegada, el sello ya no es fiable (la captura
    /// se reinició o su reloj saltó): se vuelve a anclar.
    const RESYNC: Duration = Duration::from_millis(500);

    /// Instante de la primera muestra de un bloque de `frames` muestras con
    /// sello `pts` que llega en `arrival` (que marca su final).
    pub fn stamp(&mut self, pts: Option<Duration>, frames: usize, arrival: Instant) -> Instant {
        let arrived = arrival.checked_sub(sample_duration_u64(frames as u64)).unwrap_or(arrival);
        let Some(pts) = pts else { return arrived };
        if let Some((origin, base)) = self.anchor
            && let Some(offset) = pts.checked_sub(base)
        {
            let at = origin + offset;
            let drift = if at > arrived { at - arrived } else { arrived - at };
            if drift <= Self::RESYNC {
                return at;
            }
        }
        self.anchor = Some((arrived, pts));
        arrived
    }
}

#[derive(Default)]
struct Resampler {
    rate: u32,
    /// Posición de la siguiente muestra de salida en unidades de 1/48 000 de muestra de entrada.
    next: i64,
    previous: [f32; CHANNELS],
}

impl Default for AudioInput {
    fn default() -> Self {
        Self {
            buf: Mutex::default(),
            resampler: Mutex::default(),
            resampled: AtomicBool::new(false),
            primed: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
            peak: [AtomicU32::new(0), AtomicU32::new(0)],
            last_push_ns: AtomicU64::new(0),
            #[cfg(windows)]
            last_mixed_signal_ns: AtomicU64::new(0),
            fix_one_sided: false,
            voice_processing: AtomicBool::new(false),
            detect_clips: false,
            last_clip_ns: AtomicU64::new(0),
            clip_log: Mutex::new((0, 0)),
            to_stream: AtomicBool::new(true),
            to_record: AtomicBool::new(true),
            channel: AtomicU8::new(0),
            delay: AtomicU64::new(0),
        }
    }
}

#[inline(always)]
fn sanitize_stereo([l, r]: [f32; 2]) -> [f32; 2] {
    [if l.is_finite() { l } else { 0.0 }, if r.is_finite() { r } else { 0.0 }]
}

impl AudioInput {
    /// Entrada del micrófono (ver `OneSided`).
    pub fn microphone() -> Self {
        Self { fix_one_sided: true, detect_clips: true, ..Self::default() }
    }

    /// Paso alto y compresor de voz (ver `voice`).
    pub fn set_voice_processing(&self, on: bool) {
        self.voice_processing.store(on, Ordering::Relaxed);
    }

    /// La señal llegó recortada del dispositivo hace poco: hay que bajar la
    /// ganancia de entrada (en el micro, la interfaz o Ajustes del Sistema).
    pub fn clipping(&self) -> bool {
        let last = self.last_clip_ns.load(Ordering::Relaxed);
        last != 0 && super::sys::now_ns().saturating_sub(last) < CLIP_HOLD_NS
    }

    fn report_clips(&self, clips: u32) {
        let now = super::sys::now_ns();
        self.last_clip_ns.store(now, Ordering::Relaxed);
        let mut log = self.clip_log.lock();
        log.1 = log.1.saturating_add(clips);
        if log.0 == 0 || now.saturating_sub(log.0) >= CLIP_LOG_INTERVAL_NS {
            log::warn!(
                "Micrófono: la señal llega saturada del dispositivo ({} recortes); baja la ganancia de entrada",
                log.1
            );
            *log = (now, 0);
        }
    }

    /// Antes del volumen: cuenta los recortes de la entrada y aplica la cadena
    /// de voz a las `n` muestras que se van a mezclar.
    fn process_voice(&self, buf: &mut InputBuffer, n: usize) {
        let voice = self.voice_processing.load(Ordering::Relaxed);
        if voice != buf.voice_active {
            buf.voice.reset();
            buf.voice_active = voice;
        }
        if !voice && !self.detect_clips {
            return;
        }
        let InputBuffer { samples, voice: chain, clips: detector, .. } = buf;
        let (front, back) = samples.as_mut_slices();
        let in_front = n.min(front.len());
        let mut clips = 0;
        for part in [&mut front[..in_front], &mut back[..n - in_front]] {
            if self.detect_clips {
                clips += detector.scan(part);
            }
            if voice {
                chain.process(part);
            }
        }
        if clips > 0 {
            self.report_clips(clips);
        }
    }

    pub fn set_volume(&self, v: f32) {
        let v = if v.is_finite() { v.clamp(0.0, 2.0) } else { 1.0 };
        store_f32(&self.volume, v);
    }

    pub fn set_muted(&self, m: bool) {
        self.muted.store(m, Ordering::Relaxed);
    }

    /// A qué salidas va: se aplica en el siguiente bloque.
    pub fn set_routes(&self, stream: bool, record: bool) {
        self.to_stream.store(stream, Ordering::Relaxed);
        self.to_record.store(record, Ordering::Relaxed);
    }

    pub fn set_channel(&self, tag: u8) {
        self.channel.store(tag, Ordering::Relaxed);
    }

    /// (directo, grabación)
    pub fn routes(&self) -> (bool, bool) {
        (self.to_stream.load(Ordering::Relaxed), self.to_record.load(Ordering::Relaxed))
    }

    pub fn channel(&self) -> u8 {
        self.channel.load(Ordering::Relaxed)
    }

    pub fn volume(&self) -> f32 {
        load_f32(&self.volume)
    }

    /// Pico por canal (0..1+) desde la última lectura.
    pub fn take_peak(&self) -> (f32, f32) {
        (
            f32::from_bits(self.peak[0].swap(0, Ordering::Relaxed)),
            f32::from_bits(self.peak[1].swap(0, Ordering::Relaxed)),
        )
    }

    pub fn is_live(&self) -> bool {
        let last = self.last_push_ns.load(Ordering::Relaxed);
        last != 0 && super::sys::now_ns().saturating_sub(last) < 500_000_000
    }

    #[cfg(windows)]
    pub fn has_recent_mixed_signal(&self, now_ns: u64) -> bool {
        let last = self.last_mixed_signal_ns.load(Ordering::Relaxed);
        last != 0 && now_ns.saturating_sub(last) < 2_000_000_000
    }

    /// Posición de la primera muestra respecto a ahora y tamaño del búfer.
    /// Sólo se consulta desde el diagnóstico del audio por app en Windows.
    #[cfg(windows)]
    pub fn diagnostic_buffer(&self) -> (usize, Option<i64>, bool, f32) {
        let buf = self.buf.lock();
        let now = Instant::now();
        let start_ms = buf.start().map(|start| {
            if start >= now {
                start.duration_since(now).as_millis() as i64
            } else {
                -(now.duration_since(start).as_millis() as i64)
            }
        });
        (buf.samples.len(), start_ms, self.muted.load(Ordering::Relaxed), load_f32(&self.volume))
    }

    /// Retrasa la entrada (sincronía con una cámara que llega tarde). Sólo
    /// afecta a las entradas con marca de tiempo; el cambio vacía el búfer.
    pub fn set_delay(&self, delay: Duration) {
        let delay = delay.min(MAX_DELAY).as_nanos() as u64;
        if self.delay.swap(delay, Ordering::Relaxed) != delay {
            self.clear();
        }
    }

    fn delay(&self) -> Duration {
        Duration::from_nanos(self.delay.load(Ordering::Relaxed))
    }

    pub fn clear(&self) {
        self.resampled.store(false, Ordering::Relaxed);
        *self.resampler.lock() = Resampler::default();
        let mut buf = self.buf.lock();
        buf.samples.clear();
        buf.anchor = None;
        buf.fade_next = false;
        buf.one_sided = OneSided::default();
        buf.voice.reset();
        buf.clips.reset();
        self.primed.store(false, Ordering::Relaxed);
    }

    // Si se supera la latencia máxima, sólo se conserva la mitad más reciente.
    // Descarta antes de copiar para que ni un bloque grande haga crecer el anillo.
    fn append(&self, frames: usize, at: Option<Instant>, write: impl FnOnce(&mut VecDeque<[f32; CHANNELS]>, std::ops::Range<usize>)) {
        // Con retardo, las muestras se colocan más tarde y el búfer guarda ese tramo de más.
        let delay = self.delay();
        let at = at.map(|at| at + delay);
        let max_buffered = MAX_BUFFERED + sample_distance_of(delay);
        let mut buf = self.buf.lock();
        let mut first = 0;
        let mut fade_in = std::mem::take(&mut buf.fade_next);
        // Corrección de deriva: +1 inserta una muestra, -1 la quita.
        let mut slip = 0i8;
        if let Some(at) = at {
            if let Some(end) = buf.end() {
                let gap = sample_distance(at, end);
                let overlap = sample_distance(end, at);
                if gap >= max_buffered {
                    buf.samples.clear();
                    buf.anchor = Some((at, 0));
                    fade_in = true;
                } else if gap > JITTER_TOLERANCE {
                    fade_tail(&mut buf.samples);
                    let capacity = max_buffered.saturating_sub(gap + frames);
                    let discard = buf.samples.len().saturating_sub(capacity);
                    buf.samples.drain(..discard);
                    buf.advance(discard);
                    buf.samples.extend(std::iter::repeat_n([0.; CHANNELS], gap));
                    fade_in = true;
                } else if overlap > JITTER_TOLERANCE {
                    first = overlap.min(frames);
                    if first > 0 {
                        fade_tail(&mut buf.samples);
                        fade_in = true;
                    }
                } else if gap > DRIFT_SLIP {
                    slip = 1;
                } else if overlap > DRIFT_SLIP && frames > 1 {
                    first = 1;
                    slip = -1;
                }
                // Con |at - end| <= JITTER_TOLERANCE el paquete sigue al anterior
                // sin insertar ceros ni recortar muestras (evita chasquidos cada 512 muestras).
            } else {
                buf.anchor = Some((at, 0));
            }
        }
        let buffered = buf.samples.len();
        let total = buffered + frames - first;
        if total > max_buffered {
            let discard = total - max_buffered / 2;
            buf.samples.drain(..discard.min(buffered));
            first += discard.saturating_sub(buffered);
            buf.advance(discard);
        }
        let added_at = buf.samples.len();
        buf.samples.reserve(frames - first + 1);
        write(&mut buf.samples, first..frames);
        // Un driver defectuoso o un archivo dañado nunca debe envenenar la mezcla,
        // los vúmetros ni el detector `OneSided` con NaN/Inf.
        for s in buf.samples.range_mut(added_at..) {
            *s = sanitize_stereo(*s);
        }
        if self.fix_one_sided {
            let buf = &mut *buf;
            buf.one_sided.process(&mut buf.samples, added_at);
        }
        if slip > 0 && buf.samples.len() > added_at {
            // Una muestra interpolada entre la anterior y la primera nueva.
            let next = buf.samples[added_at];
            let prev = if added_at > 0 { buf.samples[added_at - 1] } else { next };
            buf.samples.insert(added_at, [(prev[0] + next[0]) * 0.5, (prev[1] + next[1]) * 0.5]);
        }
        if fade_in {
            if buf.samples.len() > added_at {
                fade_head(&mut buf.samples, added_at);
            } else {
                buf.fade_next = true;
            }
        }
        self.last_push_ns.store(super::sys::now_ns(), Ordering::Relaxed);
    }

    fn push_with(&self, frames: usize, at: Option<Instant>, sample: impl Fn(usize) -> [f32; 2]) {
        self.append(frames, at, |buf, range| buf.extend(range.map(sample)));
    }

    /// Respaldo para dispositivos que no entregan 48 kHz. Interpola los dos
    /// canales en la misma pasada directamente sobre el anillo.
    pub fn push_resampled(&self, frames: usize, rate: u32, at: Option<Instant>, sample: impl Fn(usize) -> [f32; 2]) {
        if frames == 0 || rate == 0 {
            return;
        }
        self.resampled.store(true, Ordering::Relaxed);
        let unit = i64::from(SAMPLE_RATE);
        let step = i64::from(rate);
        let mut state = self.resampler.lock();
        if state.rate != rate {
            *state = Resampler { rate, next: step - unit, previous: sanitize_stereo(sample(0)) };
        }
        let first = state.next;
        let end = (frames as i64 - 1) * unit;
        let count = if first <= end { (end - first) / step + 1 } else { 0 };
        let at = at.map(|at| {
            let offset = Duration::from_secs_f64(first.unsigned_abs() as f64 / (unit * step) as f64);
            if first < 0 { at.checked_sub(offset).unwrap_or(at) } else { at + offset }
        });
        self.push_with(count as usize, at, |i| {
            let pos = first + i as i64 * step;
            let idx = pos.div_euclid(unit);
            let frac = pos.rem_euclid(unit) as f32 / unit as f32;
            let a = if idx < 0 { state.previous } else { sanitize_stereo(sample(idx as usize)) };
            let b = sanitize_stereo(sample(((idx + 1) as usize).min(frames - 1)));
            [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac]
        });
        state.next = first + count * step - frames as i64 * unit;
        state.previous = sanitize_stereo(sample(frames - 1));
    }

    fn reset_resampler_if_needed(&self) {
        if self.resampled.swap(false, Ordering::Relaxed) {
            *self.resampler.lock() = Resampler::default();
        }
    }

    /// Muestras intercaladas con `channels` canales.
    pub fn push_interleaved(&self, samples: &[f32], channels: usize, at: Option<Instant>) {
        self.reset_resampler_if_needed();
        match channels {
            0 => {}
            1 => self.push_with(samples.len(), at, |i| [samples[i]; 2]),
            2 => {
                let (stereo, _) = samples.as_chunks::<CHANNELS>();
                self.append(stereo.len(), at, |buf, range| buf.extend(&stereo[range]));
            }
            n => self.push_with(samples.len() / n, at, |i| [samples[i * n], samples[i * n + 1]]),
        }
    }

    pub fn push_planar(&self, left: &[f32], right: &[f32], at: Instant) {
        self.reset_resampler_if_needed();
        let frames = left.len().min(right.len());
        self.push_with(frames, Some(at), |i| [left[i], right[i]]);
    }

    pub fn push_i16_interleaved(&self, samples: &[i16], channels: usize, at: Option<Instant>) {
        self.reset_resampler_if_needed();
        let s = |v: i16| v as f32 / 32768.0;
        match channels {
            0 => {}
            1 => self.push_with(samples.len(), at, |i| [s(samples[i]); 2]),
            n => self.push_with(samples.len() / n, at, |i| [s(samples[i * n]), s(samples[i * n + 1])]),
        }
    }

    /// Suma un bloque al `mix`. Devuelve true si la entrada aportó muestras a la mezcla.
    fn mix_into(&self, mix: &mut [f32], block_time: Instant) -> bool {
        let (mix, remainder) = mix.as_chunks_mut::<CHANNELS>();
        debug_assert!(remainder.is_empty());
        let mut buf = self.buf.lock();
        let offset = if let Some(start) = buf.start() {
            let late = sample_distance(block_time, start).min(buf.samples.len());
            buf.samples.drain(..late);
            buf.advance(late);
            let start = buf.start().unwrap();
            let offset = sample_distance(start, block_time).min(mix.len());
            let count = (mix.len() - offset).min(buf.samples.len());
            buf.advance(count);
            if count == 0 {
                return false;
            }
            offset
        } else {
            if !self.primed.load(Ordering::Relaxed) {
                if buf.samples.len() < PRIME_LEVEL {
                    return false;
                }
                self.primed.store(true, Ordering::Relaxed);
            }
            if buf.samples.len() < mix.len() {
                self.primed.store(false, Ordering::Relaxed);
                if buf.samples.is_empty() {
                    return false;
                }
            }
            0
        };
        let mix = &mut mix[offset..];
        let gain = if self.muted.load(Ordering::Relaxed) { 0.0 } else { load_f32(&self.volume) };
        let mut peak = [0f32; 2];
        let n = mix.len().min(buf.samples.len());
        if gain == 0.0 {
            buf.samples.drain(..n);
            return false;
        }
        self.process_voice(&mut buf, n);
        let buf = &mut buf.samples;
        // Por tramos contiguos del búfer circular (bucles que el compilador vectoriza).
        let (front, back) = buf.as_slices();
        let front = &front[..n.min(front.len())];
        let back = &back[..n - front.len()];
        let (first, second) = mix[..n].split_at_mut(front.len());
        for (dst, src) in [(first, front), (second, back)] {
            for (out, sample) in dst.iter_mut().zip(src) {
                for ch in 0..CHANNELS {
                    let v = sample[ch] * gain;
                    out[ch] += v;
                    peak[ch] = peak[ch].max(v.abs());
                }
            }
        }
        buf.drain(..n);
        #[cfg(windows)]
        if peak[0].max(peak[1]) > 0.001 {
            self.last_mixed_signal_ns.store(super::sys::now_ns(), Ordering::Relaxed);
        }
        for ch in 0..2 {
            let prev = load_f32(&self.peak[ch]);
            if peak[ch] > prev {
                store_f32(&self.peak[ch], peak[ch]);
            }
        }
        true
    }
}

/// Rampa corta (≈0,67 ms a 48 kHz) para evitar chasquidos ante cortes reales o
/// correcciones de deriva en emisiones largas.
const FADE_SAMPLES: usize = 32;

fn fade_tail(samples: &mut VecDeque<[f32; CHANNELS]>) {
    let n = samples.len().min(FADE_SAMPLES);
    if n < 2 {
        return;
    }
    let start = samples.len() - n;
    for i in 0..n {
        let gain = (n - 1 - i) as f32 / (n - 1) as f32;
        for ch in 0..CHANNELS {
            samples[start + i][ch] *= gain;
        }
    }
}

fn fade_head(samples: &mut VecDeque<[f32; CHANNELS]>, from: usize) {
    let added = samples.len().saturating_sub(from);
    let n = added.min(FADE_SAMPLES);
    if n < 2 {
        return;
    }
    for i in 0..n {
        let gain = i as f32 / (n - 1) as f32;
        for ch in 0..CHANNELS {
            samples[from + i][ch] *= gain;
        }
    }
}

/// Limitador suave: deja pasar hasta 0,9 y comprime por encima, sin llegar
/// nunca a 1. Sin ramas, para que el bucle de la mezcla se vectorice.
#[inline(always)]
fn soft_clip(s: f32) -> f32 {
    // Un driver o dispositivo virtual defectuoso puede entregar NaN o infinitos:
    // nunca deben llegar al codificador AAC (también sin ramas).
    let s = if s.is_finite() { s } else { 0.0 };
    let a = s.abs();
    let over = (a - 0.9).max(0.0);
    let clipped = (0.9 + 0.1 * (over / (over + 0.1))).copysign(s);
    if a > 0.9 { clipped } else { s }
}

// ---------- AAC ----------

pub use platform::aac::AacEncoder;

/// Codificador AAC-LC a `rate` Hz para bloques de `BLOCK_FRAMES` frames estéreo a 48 kHz.
fn aac_encoder(rate: u32, bitrate_kbps: u32) -> Result<AacEncoder> {
    let bitrate = bitrate_kbps.clamp(64, 320) * 1000;
    match AacEncoder::new(SAMPLE_RATE, rate, CHANNELS as u32, BLOCK_FRAMES as u32, bitrate) {
        Ok(encoder) => Ok(encoder),
        #[cfg(target_os = "macos")]
        Err(status) => bail!(
            "{}",
            trf!(
                "No se pudo crear el codificador AAC (AudioToolbox {status})",
                "Could not create the AAC encoder (AudioToolbox {status})"
            )
        ),
        #[cfg(not(target_os = "macos"))]
        Err(_) => bail!(
            "{}",
            crate::i18n::tr(
                "No se pudo crear el codificador AAC: instala gstreamer1.0-libav",
                "Could not create the AAC encoder: install gstreamer1.0-libav"
            )
        ),
    }
}

// ---------- Mezclador ----------

pub type AudioSinkFn = Box<dyn Fn(MediaPacket) + Send + Sync>;

struct Encoding {
    encoder: AacEncoder,
    sink: AudioSinkFn,
    started: Instant,
    /// Frecuencia del AAC. Las posiciones de abajo van en muestras a esta frecuencia.
    rate: u32,
    next_sample: Option<i64>,
    resync_at: Option<Instant>,
    /// Bloques PCM entregados y paquetes AAC recibidos desde que el codificador
    /// empezó de cero: lo que falta por salir.
    blocks: u64,
    packets: u64,
    sent_header: bool,
    bitrate_kbps: u32,
    /// Errores seguidos del codificador.
    failures: u32,
}

impl Encoding {
    fn new(rate: u32, bitrate_kbps: u32, started: Instant, sink: AudioSinkFn) -> Result<Self> {
        Ok(Self {
            encoder: aac_encoder(rate, bitrate_kbps)?,
            sink, started, rate, next_sample: None, resync_at: None, blocks: 0, packets: 0,
            // Sólo se emite la cabecera de 48 kHz; cada destino la adapta (`flv::header_at_rate`).
            sent_header: flv::audio_track(rate) != 0,
            bitrate_kbps, failures: 0,
        })
    }

    /// El codificador empieza de cero (lo que retenía se pierde).
    fn restart(&mut self) {
        self.encoder.reset();
        self.next_sample = None;
        (self.blocks, self.packets) = (0, 0);
    }

    /// Muestras que separan el siguiente bloque PCM del siguiente paquete AAC:
    /// las que retiene AudioToolbox y la anticipación del limitador. El PTS se
    /// adelanta en esa cantidad para que el audio siga en sincronía con el vídeo.
    fn pending_samples(&self) -> i64 {
        let at_rate = |samples: u64| (samples * u64::from(self.rate) / u64::from(SAMPLE_RATE)) as i64;
        i64::from(self.encoder.leading_frames())
            + at_rate(LIMITER_LOOKAHEAD as u64 + self.blocks * BLOCK_FRAMES as u64)
            - (self.packets * BLOCK_FRAMES as u64) as i64
    }

    fn encode(&mut self, mix: &[f32], block_time: Instant, discontinuity: bool) {
        if block_time < self.started {
            return;
        }
        if discontinuity {
            // El PCM retenido por AAC pertenece al tramo anterior a la pausa.
            self.restart();
        }
        if self.resync_at.is_some_and(|at| block_time >= at) {
            // Reancla el reloj manteniendo el retardo del codificador. La grabación
            // comparte estos paquetes AAC y necesita que sigan siendo contiguos.
            self.resync_at = None;
            self.next_sample = None;
        }
        if !self.sent_header {
            (self.sink)(flv::audio_sequence_header());
            self.sent_header = true;
        }
        let next = match self.next_sample {
            Some(next) => next,
            None => {
                let elapsed = block_time.saturating_duration_since(self.started);
                let sample = (elapsed.as_nanos() * u128::from(self.rate) / 1_000_000_000) as i64;
                sample - self.pending_samples()
            }
        };
        self.next_sample = Some(next);
        self.blocks += 1;
        // AudioToolbox puede consumir varios bloques antes de devolver el primero.
        // El PTS sigue a la primera muestra del paquete, no a la llamada al codificador.
        match self.encoder.encode(mix) {
            Ok(Some(aac)) => {
                self.failures = 0;
                if next >= 0 {
                    let ts_ms = next as u64 * 1000 / u64::from(self.rate);
                    (self.sink)(flv::audio_frame_track(aac, ts_ms as u32, flv::audio_track(self.rate)));
                }
                self.packets += 1;
                self.next_sample = Some(next + BLOCK_FRAMES as i64);
            }
            Ok(None) => {}
            Err(e) => {
                self.failures += 1;
                if self.failures.is_power_of_two() {
                    log::warn!("Error del codificador AAC ({} seguidos): {e:#}", self.failures);
                }
                // Si reiniciarlo no basta, uno nuevo (si no, el directo sigue sin audio).
                if self.failures.is_multiple_of(8) {
                    match aac_encoder(self.rate, self.bitrate_kbps) {
                        Ok(fresh) => {
                            self.encoder = fresh;
                            log::info!("Codificador AAC recreado");
                        }
                        Err(e) => log::error!("No se pudo recrear el codificador AAC: {e:#}"),
                    }
                }
                self.restart();
            }
        }
    }
}

pub struct Mixer {
    pub mic: Arc<AudioInput>,
    pub system: Arc<AudioInput>,
    /// Entradas que van y vienen (audio de las fuentes de vídeo). Se sueltan
    /// solas cuando su dueño desaparece.
    media: Mutex<Vec<Weak<AudioInput>>>,
    /// A 48 kHz (la primera) y, si algún destino lo pide, a otra frecuencia.
    encodings: Mutex<Vec<Encoding>>,
    /// Limitador del máster (ver `voice::Limiter`); sólo lo usa el hilo de audio.
    limiter: Mutex<Limiter>,
    master_peak: [AtomicU32; 2],
    /// Sonoridad de la mezcla del directo (LUFS a corto plazo).
    loudness: Mutex<super::loudness::Loudness>,
    /// La mezcla de la grabación, mientras se graba.
    record: Mutex<RecordState>,
    running: AtomicBool,
}

/// Recibe el audio codificado de la grabación: la pista del MP4 (0 = la
/// mezcla; 1.. = cada canal, en el orden de `start_record_audio`) y el paquete.
pub type RecordSinkFn = Arc<dyn Fn(u8, MediaPacket) + Send + Sync>;

/// Una mezcla aparte, con su limitador y su codificación.
struct Bus {
    mix: Vec<f32>,
    limiter: Limiter,
    encoding: Encoding,
}

impl Bus {
    fn new(bitrate_kbps: u32, started: Instant, track: u8, sink: &RecordSinkFn) -> Result<Self> {
        let sink = sink.clone();
        Ok(Self {
            mix: vec![0.0; BLOCK_FRAMES * CHANNELS],
            limiter: Limiter::default(),
            encoding: Encoding::new(SAMPLE_RATE, bitrate_kbps, started, Box::new(move |pkt| sink(track, pkt)))?,
        })
    }

    /// Limitador (con la misma anticipación que el máster: el reloj de la
    /// codificación cuenta con ella), red de seguridad y codificación. Devuelve el pico.
    fn finish(&mut self, block_time: Instant, discontinuity: bool) -> [f32; 2] {
        let (frames, _) = self.mix.as_chunks_mut::<CHANNELS>();
        if discontinuity {
            self.limiter.reset();
        }
        self.limiter.process(frames);
        let mut peak = [0f32; 2];
        for frame in frames {
            for ch in 0..CHANNELS {
                let s = soft_clip(frame[ch]);
                frame[ch] = s;
                peak[ch] = peak[ch].max(s.abs());
            }
        }
        self.encoding.encode(&self.mix, block_time, discontinuity);
        peak
    }
}

#[derive(Default)]
struct RecordState {
    /// La mezcla de la grabación y una por canal (etiqueta, mezcla).
    bus: Option<(Bus, Vec<(u8, Bus)>)>,
    /// El bitrate con el que se creó `bus`.
    bitrate_kbps: u32,
    /// La contribución de una entrada en el bloque en curso.
    scratch: Vec<f32>,
    peak: [f32; 2],
}

impl Mixer {
    pub fn start() -> Arc<Self> {
        let mixer = Arc::new(Self {
            mic: Arc::new(AudioInput::microphone()),
            system: Arc::new(AudioInput::default()),
            media: Mutex::new(Vec::new()),
            encodings: Mutex::default(),
            limiter: Mutex::default(),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            loudness: Mutex::default(),
            record: Mutex::default(),
            running: AtomicBool::new(true),
        });
        let weak = Arc::downgrade(&mixer);
        std::thread::Builder::new()
            .name("midulive-audio".into())
            .spawn(move || {
                // Un bloque cada 21 ms: QoS interactiva para despertar a tiempo.
                platform::process::set_thread_qos(platform::process::ThreadQos::UserInteractive);
                let origin = Instant::now();
                let block_ns = BLOCK_FRAMES as u128 * 1_000_000_000;
                let boundary = |i: u64| {
                    origin + Duration::from_nanos((u128::from(i) * block_ns / u128::from(SAMPLE_RATE)) as u64)
                };
                let mut index = 0;
                let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
                loop {
                    let deadline = mix_due(boundary(index + 1));
                    let now = Instant::now();
                    if deadline > now {
                        std::thread::sleep(deadline - now);
                    }
                    let Some(mixer) = weak.upgrade() else { break };
                    if !mixer.running.load(Ordering::Relaxed) {
                        break;
                    }
                    let now = Instant::now();
                    let discontinuity = now.saturating_duration_since(deadline) > Duration::from_millis(250);
                    if discontinuity {
                        // Se retoma el último bloque completo, incluso tras la suspensión del Mac.
                        let elapsed = now.saturating_duration_since(origin + INPUT_LATENCY).as_nanos();
                        index = ((elapsed * u128::from(SAMPLE_RATE) / block_ns) as u64).saturating_sub(1);
                    }
                    mixer.process(&mut mix, boundary(index), discontinuity);
                    index += 1;
                }
            })
            .expect("spawn audio thread");
        mixer
    }

    fn process(&self, mix: &mut [f32], block_time: Instant, discontinuity: bool) {
        mix.fill(0.0);
        let mut record = self.record.lock();
        let record = &mut *record;
        if let Some((bus, stems)) = record.bus.as_mut() {
            bus.mix.fill(0.0);
            for (_, stem) in stems.iter_mut() {
                stem.mix.fill(0.0);
            }
        }
        record.scratch.resize(mix.len(), 0.0);
        let mut route = |input: &AudioInput| {
            let to_stream = input.to_stream.load(Ordering::Relaxed);
            let recording = record.bus.as_mut().filter(|_| input.to_record.load(Ordering::Relaxed));
            let Some((bus, stems)) = recording else {
                if to_stream {
                    input.mix_into(mix, block_time);
                } else {
                    // Se consume igual: lo que no suena hoy no debe sonar tarde mañana.
                    record.scratch.fill(0.0);
                    input.mix_into(&mut record.scratch, block_time);
                }
                return;
            };
            let scratch = &mut record.scratch;
            scratch.fill(0.0);
            if !input.mix_into(scratch, block_time) {
                return;
            }
            let tag = input.channel.load(Ordering::Relaxed);
            let stem = stems.iter_mut().find(|(t, _)| tag != 0 && *t == tag).map(|(_, b)| &mut b.mix);
            let outs = [to_stream.then_some(&mut *mix), Some(&mut bus.mix[..]), stem.map(|m| &mut m[..])];
            for out in outs.into_iter().flatten() {
                for (o, v) in out.iter_mut().zip(scratch.iter()) {
                    *o += v;
                }
            }
        };
        route(&self.mic);
        route(&self.system);
        self.media.lock().retain(|input| {
            let Some(input) = input.upgrade() else { return false };
            route(&input);
            true
        });
        if let Some((bus, stems)) = record.bus.as_mut() {
            let peak = bus.finish(block_time, discontinuity);
            for ch in 0..2 {
                record.peak[ch] = record.peak[ch].max(peak[ch]);
            }
            for (_, stem) in stems.iter_mut() {
                stem.finish(block_time, discontinuity);
            }
        }
        // También sin entradas: el limitador retrasa la señal y tiene que
        // soltar lo último que sonó.
        let (frames, _) = mix.as_chunks_mut::<CHANNELS>();
        {
            let mut limiter = self.limiter.lock();
            if discontinuity {
                limiter.reset();
            }
            limiter.process(frames);
        }
        // Tras el limitador no debería actuar nunca; queda como red (y filtra NaN).
        let mut peak = [0f32; 2];
        for frame in frames.iter_mut() {
            for ch in 0..CHANNELS {
                let s = soft_clip(frame[ch]);
                frame[ch] = s;
                peak[ch] = peak[ch].max(s.abs());
            }
        }
        {
            let mut loudness = self.loudness.lock();
            if discontinuity {
                loudness.reset();
            }
            loudness.push(frames);
        }
        for ch in 0..2 {
            if peak[ch] > load_f32(&self.master_peak[ch]) {
                store_f32(&self.master_peak[ch], peak[ch]);
            }
        }
        for encoding in self.encodings.lock().iter_mut() {
            encoding.encode(mix, block_time, discontinuity);
        }
    }

    /// Añade una entrada a la mezcla mientras siga viva.
    pub fn add_input(&self, input: &Arc<AudioInput>) {
        self.media.lock().push(Arc::downgrade(input));
    }

    /// Cuánto se oye el directo: LUFS de los últimos 3 s (`None` en silencio
    /// o hasta tenerlos).
    pub fn loudness(&self) -> Option<f32> {
        self.loudness.lock().short_term()
    }

    pub fn take_master_peak(&self) -> (f32, f32) {
        (
            f32::from_bits(self.master_peak[0].swap(0, Ordering::Relaxed)),
            f32::from_bits(self.master_peak[1].swap(0, Ordering::Relaxed)),
        )
    }

    pub fn start_encoding(&self, bitrate_kbps: u32, sink: AudioSinkFn) -> Result<Instant> {
        let mut encoding = Encoding::new(SAMPLE_RATE, bitrate_kbps, Instant::now(), sink)?;
        // Crear el codificador lleva unos ms: el reloj empieza después.
        let started = Instant::now();
        encoding.started = started;
        *self.encodings.lock() = vec![encoding];
        Ok(started)
    }

    /// Codifica el mismo audio también a `rate` Hz, con el mismo reloj, hasta
    /// `stop_encoding`. No hace nada si ya se codifica a esa frecuencia.
    pub fn add_rate(&self, rate: u32, bitrate_kbps: u32, sink: AudioSinkFn) -> Result<()> {
        let started = {
            let encodings = self.encodings.lock();
            match encodings.first() {
                Some(first) if encodings.iter().all(|e| e.rate != rate) => first.started,
                _ => return Ok(()),
            }
        };
        let encoding = Encoding::new(rate, bitrate_kbps, started, sink)?;
        let mut encodings = self.encodings.lock();
        // Puede haber cambiado mientras se creaba el codificador.
        if encodings.first().is_some_and(|e| e.started == started) && encodings.iter().all(|e| e.rate != rate) {
            encodings.push(encoding);
        }
        Ok(())
    }

    pub(super) fn resync(&self, at: Instant) {
        for enc in self.encodings.lock().iter_mut() {
            // mix_into descarta las muestras vencidas por su PTS. Las futuras
            // ya están alineadas y pueden cruzar la resincronización sin un corte.
            enc.resync_at = Some(at);
        }
        if let Some((bus, stems)) = self.record.lock().bus.as_mut() {
            for enc in std::iter::once(bus).chain(stems.iter_mut().map(|(_, b)| b)) {
                enc.encoding.resync_at = Some(at);
            }
        }
    }

    /// Empieza la mezcla de la grabación: las entradas que van a la grabación,
    /// con el reloj de la codificación del directo (el vídeo de las dos sale de
    /// él). `stems`: canales (`CHANNEL_*`) que además van solos a su pista,
    /// la 1 el primero. Sustituye a la que hubiera.
    pub fn start_record_audio(&self, bitrate_kbps: u32, stems: &[u8], sink: RecordSinkFn) -> Result<()> {
        let Some(started) = self.encodings.lock().first().map(|e| e.started) else {
            bail!("No hay codificación de audio en marcha");
        };
        // Los codificadores se crean fuera del cerrojo, sin frenar al hilo de audio.
        let keep_mix = {
            let record = self.record.lock();
            record.bus.is_some() && record.bitrate_kbps == bitrate_kbps
        };
        let bus = if keep_mix { None } else { Some(Bus::new(bitrate_kbps, started, 0, &sink)?) };
        let stems = stems
            .iter()
            .enumerate()
            .map(|(i, &tag)| Ok((tag, Bus::new(bitrate_kbps, started, i as u8 + 1, &sink)?)))
            .collect::<Result<Vec<_>>>()?;
        let mut record = self.record.lock();
        // Con el mismo bitrate, la mezcla sigue (la pista de los clips no se
        // corta) y sólo cambian las pistas separadas.
        let old = match (bus, record.bus.as_mut()) {
            (None, Some((_, current))) => Some(std::mem::replace(current, stems)).map(|old| (None, old)),
            (bus, _) => {
                let bus = bus.map_or_else(|| Bus::new(bitrate_kbps, started, 0, &sink), Ok)?;
                record.peak = [0.0; 2];
                record.bus.replace((bus, stems)).map(|(mix, old)| (Some(mix), old))
            }
        };
        record.bitrate_kbps = bitrate_kbps;
        drop(record);
        drop(old);
        Ok(())
    }

    pub fn stop_record_audio(&self) {
        // Los codificadores se sueltan fuera del cerrojo, sin frenar al hilo de audio.
        let old = self.record.lock().bus.take();
        drop(old);
    }

    /// Pico de la mezcla de la grabación desde la última llamada; None sin grabar.
    pub fn take_record_peak(&self) -> Option<(f32, f32)> {
        let mut record = self.record.lock();
        record.bus.as_ref()?;
        let [l, r] = std::mem::take(&mut record.peak);
        Some((l, r))
    }

    /// La última mezcla de una pista de la grabación (0 = la mezcla).
    #[cfg(test)]
    fn record_track_mix(&self, track: usize) -> Option<Vec<f32>> {
        let record = self.record.lock();
        let (bus, stems) = record.bus.as_ref()?;
        Some(if track == 0 { bus.mix.clone() } else { stems.get(track - 1)?.1.mix.clone() })
    }

    pub fn stop_encoding(&self) {
        self.encodings.lock().clear();
    }

    pub fn shutdown(&self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_noise(bitrate_kbps: u32) -> (usize, usize) {
        let mut enc = aac_encoder(SAMPLE_RATE, bitrate_kbps).expect("encoder");
        let (mut produced, mut bytes) = (0, 0);
        let mut seed = 0x2545_F491u32;
        for _ in 0..60 {
            let pcm: Vec<f32> = (0..BLOCK_FRAMES * CHANNELS)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    (seed as f32 / u32::MAX as f32 - 0.5) * 0.8
                })
                .collect();
            if let Some(aac) = enc.encode(&pcm).unwrap() {
                produced += 1;
                bytes += aac.len();
            }
        }
        (produced, bytes / produced.max(1))
    }

    #[test]
    fn aac_encodes_blocks_at_requested_bitrate() {
        let (produced, avg_low) = encode_noise(96);
        assert!(produced >= 58, "sólo {produced} paquetes AAC");
        let (_, avg_high) = encode_noise(256);
        // 96 kbps ≈ 256 bytes/paquete; 256 kbps ≈ 683 bytes/paquete.
        assert!((180..330).contains(&avg_low), "96 kbps → {avg_low} bytes");
        assert!((520..800).contains(&avg_high), "256 kbps → {avg_high} bytes");
    }

    #[test]
    fn aac_reanchors_to_session_time_after_repeated_mixer_stalls() {
        let mixer = Mixer {
            mic: Arc::default(), system: Arc::default(), media: Mutex::default(),
            encodings: Mutex::default(), limiter: Mutex::default(), master_peak: Default::default(), loudness: Mutex::default(), record: Mutex::default(), running: AtomicBool::new(false),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let epoch = mixer.start_encoding(160, Box::new(move |pkt| {
            if !pkt.header { tx.send(pkt.ts_ms).unwrap(); }
        })).unwrap();
        let mut mix = vec![0.; BLOCK_FRAMES * CHANNELS];
        let mut reference = None;
        for (i, start_ms) in [500u32, 8500, 60000].into_iter().enumerate() {
            for block in 0..16 {
                let time = epoch + Duration::from_millis(u64::from(start_ms))
                    + Duration::from_nanos(block * BLOCK_FRAMES as u64 * 1_000_000_000 / u64::from(SAMPLE_RATE));
                mixer.process(&mut mix, time, i != 0 && block == 0);
            }
            let pts: Vec<_> = rx.try_iter().map(|ts| i64::from(ts) - i64::from(start_ms)).collect();
            assert!(pts.len() >= 13);
            assert!(pts.windows(2).all(|w| matches!(w[1] - w[0], 21 | 22)));
            if let Some(reference) = &reference {
                assert_eq!(&pts, reference, "cada recuperación conserva el mismo desfase con el vídeo");
            } else {
                reference = Some(pts);
            }
        }
    }

    fn bare_mixer() -> Mixer {
        Mixer {
            mic: Arc::default(), system: Arc::default(), media: Mutex::default(),
            encodings: Mutex::default(), limiter: Mutex::default(), master_peak: Default::default(), loudness: Mutex::default(),
            record: Mutex::default(), running: AtomicBool::new(false),
        }
    }

    fn block_at(epoch: Instant, i: u64) -> Instant {
        epoch + Duration::from_millis(500)
            + Duration::from_nanos(i * BLOCK_FRAMES as u64 * 1_000_000_000 / u64::from(SAMPLE_RATE))
    }

    type Packets = Arc<Mutex<Vec<(u8, u32)>>>;

    fn record_sink(log: &Packets) -> RecordSinkFn {
        let log = log.clone();
        Arc::new(move |track, pkt| if !pkt.header { log.lock().push((track, pkt.ts_ms)) })
    }

    fn stream_log(mixer: &Mixer) -> (Instant, Arc<Mutex<Vec<u32>>>) {
        let log: Arc<Mutex<Vec<u32>>> = Arc::default();
        let sink = log.clone();
        let epoch = mixer.start_encoding(160, Box::new(move |pkt| if !pkt.header { sink.lock().push(pkt.ts_ms) })).unwrap();
        (epoch, log)
    }

    #[test]
    fn routes_split_stream_and_record() {
        let mixer = bare_mixer();
        let (epoch, _) = stream_log(&mixer);
        mixer.start_record_audio(160, &[], record_sink(&Packets::default())).unwrap();
        let (a, b) = (Arc::new(AudioInput::default()), Arc::new(AudioInput::default()));
        a.set_routes(true, false);
        b.set_routes(false, true);
        mixer.add_input(&a);
        mixer.add_input(&b);
        a.push_interleaved(&vec![0.25f32; BLOCK_FRAMES * 6], 2, None);
        b.push_interleaved(&vec![0.125f32; BLOCK_FRAMES * 6], 2, None);
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        mixer.process(&mut mix, block_at(epoch, 0), false);
        let at = LIMITER_LOOKAHEAD * CHANNELS;
        assert!((mix[at] - 0.25).abs() < 1e-6, "el directo sólo lleva A: {}", mix[at]);
        let record = mixer.record_track_mix(0).expect("se graba");
        assert!((record[at] - 0.125).abs() < 1e-6, "la grabación sólo lleva B: {}", record[at]);
    }

    #[test]
    fn record_mix_keeps_block_count_when_routes_change() {
        let mixer = bare_mixer();
        let (epoch, stream) = stream_log(&mixer);
        let log = Packets::default();
        mixer.start_record_audio(160, &[], record_sink(&log)).unwrap();
        let input = Arc::new(AudioInput::default());
        mixer.add_input(&input);
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        for i in 0..20 {
            input.set_routes(i % 2 == 0, i % 3 != 0);
            input.push_interleaved(&vec![0.1f32; BLOCK_FRAMES * 2], 2, None);
            mixer.process(&mut mix, block_at(epoch, i), false);
        }
        let record: Vec<u32> = log.lock().iter().map(|&(_, ts)| ts).collect();
        assert!(record.len() >= 17, "{} paquetes", record.len());
        assert_eq!(*stream.lock(), record, "las dos codificaciones avanzan a la par");
    }

    #[test]
    fn record_audio_runs_silent_when_nothing_goes_to_it() {
        let mixer = bare_mixer();
        let (epoch, stream) = stream_log(&mixer);
        let log = Packets::default();
        mixer.start_record_audio(160, &[], record_sink(&log)).unwrap();
        let input = Arc::new(AudioInput::default());
        input.set_routes(true, false);
        mixer.add_input(&input);
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        for i in 0..10 {
            input.push_interleaved(&vec![0.3f32; BLOCK_FRAMES * 2], 2, None);
            mixer.process(&mut mix, block_at(epoch, i), false);
        }
        assert!(log.lock().len() >= 7, "la pista sigue aunque no le llegue nada");
        assert_eq!(log.lock().len(), stream.lock().len());
        assert_eq!(mixer.take_record_peak(), Some((0., 0.)));
        assert!(mixer.take_master_peak().0 > 0.2, "el directo sí suena");
    }

    /// Activar o parar «Pistas separadas» en directo no corta la mezcla (la
    /// pista de los clips): sólo se añaden o quitan las demás.
    #[test]
    fn changing_stems_keeps_the_mix_track_going() {
        let mixer = bare_mixer();
        let (epoch, _) = stream_log(&mixer);
        let log = Packets::default();
        mixer.start_record_audio(160, &[], record_sink(&log)).unwrap();
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        for i in 0..30 {
            if i == 10 {
                mixer.start_record_audio(160, &[1], record_sink(&log)).unwrap();
            }
            if i == 20 {
                mixer.start_record_audio(160, &[], record_sink(&log)).unwrap();
            }
            mixer.process(&mut mix, block_at(epoch, i), false);
        }
        let pts: Vec<u32> = log.lock().iter().filter(|(t, _)| *t == 0).map(|(_, ts)| *ts).collect();
        assert!(pts.len() >= 27, "{pts:?}");
        assert!(pts.windows(2).all(|w| matches!(w[1].wrapping_sub(w[0]), 21 | 22)), "sin hueco ni repetición: {pts:?}");
        assert!(log.lock().iter().any(|(t, _)| *t == 1), "la pista separada sí salió");
    }

    #[test]
    fn stems_follow_channel_tags() {
        let mixer = bare_mixer();
        let (epoch, _) = stream_log(&mixer);
        let log = Packets::default();
        mixer.start_record_audio(160, &[3, 1], record_sink(&log)).unwrap();
        let (x, y) = (Arc::new(AudioInput::default()), Arc::new(AudioInput::default()));
        x.set_channel(1);
        y.set_channel(3);
        mixer.add_input(&x);
        mixer.add_input(&y);
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        for i in 0..6 {
            x.push_interleaved(&vec![0.25f32; BLOCK_FRAMES * 2], 2, None);
            y.push_interleaved(&vec![0.125f32; BLOCK_FRAMES * 2], 2, None);
            mixer.process(&mut mix, block_at(epoch, i), false);
        }
        let at = LIMITER_LOOKAHEAD * CHANNELS;
        assert!((mixer.record_track_mix(1).unwrap()[at] - 0.125).abs() < 1e-6, "la pista 1 es el canal 3");
        assert!((mixer.record_track_mix(2).unwrap()[at] - 0.25).abs() < 1e-6, "la pista 2 es el canal 1");
        assert!((mixer.record_track_mix(0).unwrap()[at] - 0.375).abs() < 1e-6, "la mezcla lleva los dos");
        let tracks: std::collections::BTreeSet<u8> = log.lock().iter().map(|&(t, _)| t).collect();
        assert_eq!(tracks.into_iter().collect::<Vec<_>>(), vec![0, 1, 2]);
    }

    #[test]
    fn stopping_record_audio_leaves_stream_encoding_alone() {
        let mixer = bare_mixer();
        let (epoch, stream) = stream_log(&mixer);
        mixer.start_record_audio(160, &[1], record_sink(&Packets::default())).unwrap();
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        for i in 0..20 {
            if i == 10 {
                mixer.stop_record_audio();
            }
            mixer.process(&mut mix, block_at(epoch, i), false);
        }
        let pts = stream.lock().clone();
        assert!(pts.len() >= 17);
        assert!(pts.windows(2).all(|w| matches!(w[1] - w[0], 21 | 22)), "sin hueco: {pts:?}");
        assert_eq!(mixer.take_record_peak(), None);
        assert!(mixer.start_record_audio(160, &[], record_sink(&Packets::default())).is_ok());
        assert!(bare_mixer().start_record_audio(160, &[], record_sink(&Packets::default())).is_err(), "sin directo ni sesión no hay reloj");
    }

    /// Instagram recibe el audio a 44,1 kHz: el mismo, con el mismo reloj.
    #[test]
    fn a_second_rate_keeps_the_clock_of_the_first() {
        let mixer = Mixer {
            mic: Arc::default(), system: Arc::default(), media: Mutex::default(),
            encodings: Mutex::default(), limiter: Mutex::default(), master_peak: Default::default(), loudness: Mutex::default(), record: Mutex::default(), running: AtomicBool::new(false),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let tx2 = tx.clone();
        let epoch = mixer.start_encoding(160, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
        for _ in 0..2 {
            let tx = tx2.clone();
            mixer.add_rate(44_100, 160, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
        }
        assert_eq!(mixer.encodings.lock().len(), 2, "una sola vez por frecuencia");
        let mut mix = vec![0.; BLOCK_FRAMES * CHANNELS];
        for i in 0..60 * u64::from(SAMPLE_RATE) / BLOCK_FRAMES as u64 {
            mixer.process(&mut mix, epoch + sample_duration_u64(i * BLOCK_FRAMES as u64), false);
        }
        let packets: Vec<_> = rx.try_iter().collect();
        assert_eq!(packets.iter().filter(|p| p.header).count(), 1, "la cabecera es la de 48 kHz");
        let last = [0, 1].map(|track| {
            let pts: Vec<_> = packets.iter().filter(|p| !p.header && p.track == track).map(|p| p.ts_ms).collect();
            let steps = if track == 0 { [21, 22] } else { [23, 24] };
            assert!(pts.windows(2).all(|w| steps.contains(&(w[1] - w[0]))), "sin huecos ni solapes");
            *pts.last().unwrap()
        });
        assert!(last[0].abs_diff(last[1]) < 60, "{last:?}");
    }

    #[test]
    fn manual_resync_keeps_shared_aac_continuous_for_recording() {
        let encode = |resync: bool| {
            let mixer = Mixer {
                mic: Arc::default(), system: Arc::default(), media: Mutex::default(),
                encodings: Mutex::default(), limiter: Mutex::default(), master_peak: Default::default(), loudness: Mutex::default(), record: Mutex::default(), running: AtomicBool::new(false),
            };
            let (tx, rx) = std::sync::mpsc::channel();
            let epoch = mixer.start_encoding(160, Box::new(move |pkt| {
                if !pkt.header { tx.send(pkt.ts_ms).unwrap(); }
            })).unwrap();
            let mut mix = vec![0.; BLOCK_FRAMES * CHANNELS];
            for i in 0..60 {
                let at = epoch + Duration::from_nanos(i * BLOCK_FRAMES as u64 * 1_000_000_000 / u64::from(SAMPLE_RATE));
                mixer.mic.push_interleaved(&[0.25; BLOCK_FRAMES], 1, Some(at));
                if resync && matches!(i, 15 | 30 | 31) {
                    mixer.resync(at + Duration::from_millis(1));
                }
                mixer.process(&mut mix, at, false);
                // El primer bloque empieza con la anticipación del limitador en silencio.
                let skip = if i == 0 { LIMITER_LOOKAHEAD * CHANNELS } else { 0 };
                assert!(mix[skip..].iter().all(|s| *s == 0.25));
            }
            rx.try_iter().collect::<Vec<_>>()
        };
        let reference = encode(false);
        let resynced = encode(true);
        assert!(reference.len() >= 55);
        assert_eq!(resynced.len(), reference.len());
        assert!(resynced.iter().zip(reference).all(|(ts, expected)| ts.abs_diff(expected) <= 1));
    }

    #[test]
    fn a_delayed_input_plays_its_samples_later() {
        let block = Instant::now();
        let input = AudioInput::default();
        input.set_delay(Duration::from_millis(300));
        let delay = SAMPLE_RATE as usize * 3 / 10;
        let blocks = delay / BLOCK_FRAMES + 3;
        // Una señal continua desde `block`, en paquetes de 512 como un micro real.
        let signal: Vec<f32> = (0..blocks * BLOCK_FRAMES).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect();
        let mut mix = vec![0.; blocks * BLOCK_FRAMES * CHANNELS];
        for (i, part) in mix.chunks_exact_mut(BLOCK_FRAMES * CHANNELS).enumerate() {
            for (j, chunk) in signal[i * BLOCK_FRAMES..(i + 1) * BLOCK_FRAMES].chunks_exact(512).enumerate() {
                input.push_interleaved(chunk, 1, Some(block + sample_duration(i * BLOCK_FRAMES + j * 512)));
            }
            input.mix_into(part, block + sample_duration(i * BLOCK_FRAMES));
        }
        let left: Vec<f32> = mix.iter().step_by(2).copied().collect();
        assert!(left[..delay].iter().all(|v| *v == 0.0), "nada antes del retardo");
        let heard = &left[delay..];
        let expected = &signal[..heard.len()];
        let off = heard.iter().zip(expected).filter(|(a, b)| (*a - *b).abs() > 1e-5).count();
        assert!(off < 64, "la señal sale intacta, sólo más tarde ({off} muestras distintas)");
    }

    #[test]
    fn timed_samples_absorb_callback_jitter_without_clicks_and_keep_real_gaps() {
        let block = Instant::now();
        // Simula paquetes de 512 muestras con jitter típico de ScreenCaptureKit/CoreMedia (±3 muestras):
        // la señal debe salir exactamente continua, sin ceros insertados ni muestras recortadas.
        let input = AudioInput::default();
        let total = BLOCK_FRAMES * 4;
        let signal: Vec<f32> = (0..total).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect();
        let jitters: [i64; 8] = [0, 2, -1, 3, -2, 1, -3, 2];
        for (idx, chunk) in signal.chunks_exact(512).enumerate() {
            let nominal = idx as i64 * 512 + jitters[idx % jitters.len()];
            let at = if nominal >= 0 {
                block + sample_duration(nominal as usize)
            } else {
                block - sample_duration((-nominal) as usize)
            };
            input.push_interleaved(chunk, 1, Some(at));
        }
        let mut mix = vec![0.; total * CHANNELS];
        for (i, part) in mix.chunks_exact_mut(BLOCK_FRAMES * CHANNELS).enumerate() {
            assert!(input.mix_into(part, block + sample_duration(i * BLOCK_FRAMES)));
        }
        let expected: Vec<f32> = signal.iter().flat_map(|&v| [v, v]).collect();
        assert_eq!(mix, expected, "el jitter de captura no debe insertar ceros ni recortar muestras");

        // Desfase inicial de fase, hueco real (> JITTER_TOLERANCE) con rampa suave y pausa larga.
        for shift in [0, 1, 317, 1023] {
            let input = AudioInput::default();
            let at = |sample| Some(block + sample_duration(sample));
            let real_gap = JITTER_TOLERANCE + 40;
            input.push_interleaved(&[0.5; 40], 1, at(shift));
            input.push_interleaved(&[0.4; 40], 1, at(shift + 40 + real_gap));
            let blocks = (shift + 80 + real_gap).div_ceil(BLOCK_FRAMES);
            let mut mix = vec![0.; blocks * BLOCK_FRAMES * CHANNELS];
            for (i, part) in mix.chunks_exact_mut(BLOCK_FRAMES * CHANNELS).enumerate() {
                input.mix_into(part, block + sample_duration(i * BLOCK_FRAMES));
            }
            let frame = |idx: usize| mix[idx * 2];
            assert!((frame(shift) - 0.5).abs() < 1e-6);
            // Antes del hueco real hace fade-out a 0 y al volver hace fade-in hasta 0.4.
            assert!(frame(shift + 39).abs() < 1e-6, "rampa de salida antes del hueco");
            assert!(frame(shift + 40 + real_gap).abs() < 1e-6, "rampa de entrada tras el hueco");
            assert!((frame(shift + 40 + real_gap + 39) - 0.4).abs() < 1e-6);
            input.push_interleaved(&[0.8; 128], 1, at(blocks * BLOCK_FRAMES));
            let resume = block + Duration::from_secs(4);
            input.push_interleaved(&[0.9; 64], 1, Some(resume));
            let mut resumed = [0.; 128];
            input.mix_into(&mut resumed, resume);
            assert!(resumed[0].abs() < 1e-6 && (resumed[126] - 0.9).abs() < 1e-6);
        }
    }

    #[test]
    fn clock_drift_is_absorbed_one_sample_at_a_time_without_dips() {
        // Un dispositivo que entrega muestras un 0,1 % más rápido (y otro más
        // lento) que el reloj del sistema durante 40 s: sin corrección acumularía
        // 40 ms y se cortaría con fundido; corregido, una señal continua sale intacta.
        for drift in [1.001f64, 0.999] {
            let input = AudioInput::default();
            let origin = Instant::now();
            let packet = 480usize;
            let lead = Duration::from_millis(50);
            let mut sent = 0usize;
            let mut produced = 0usize;
            let mut out = Vec::new();
            for block in 0..(40 * SAMPLE_RATE as usize / BLOCK_FRAMES) {
                let block_time = origin + sample_duration(block * BLOCK_FRAMES);
                loop {
                    // Hora del sistema del paquete `sent`: su primera muestra según el reloj del dispositivo.
                    let at = origin + Duration::from_secs_f64(produced as f64 / (SAMPLE_RATE as f64 * drift));
                    if at > block_time + lead {
                        break;
                    }
                    input.push_interleaved(&[0.5; 480], 1, Some(at));
                    sent += 1;
                    produced += packet;
                }
                let mut mix = vec![0.; BLOCK_FRAMES * CHANNELS];
                input.mix_into(&mut mix, block_time);
                out.push(mix);
            }
            assert!(sent > 3900);
            for (i, mix) in out.iter().enumerate().skip(1) {
                assert!(mix.iter().all(|&v| (v - 0.5).abs() < 1e-6), "deriva {drift}: hueco en el bloque {i}");
            }
            let buffered = input.buf.lock().samples.len();
            assert!(buffered < JITTER_TOLERANCE * 3, "deriva {drift}: {buffered} muestras en cola");
        }
    }

    /// En Linux (PipeWire) y Windows el audio de un instante llega después:
    /// en paquetes de 10 a 43 ms (el «quantum») que se entregan al terminar,
    /// con unos ms de retraso. El mezclador lee cada bloque cuando ya ha
    /// llegado todo (`mix_due`): sin margen, el final de casi cada bloque
    /// salía en silencio y se tiraba al llegar (el audio «a gorgoteo»).
    #[test]
    fn packets_that_arrive_after_their_time_mix_without_gaps() {
        for packet in [480usize, 1024, 2048] {
            let input = AudioInput::default();
            let origin = Instant::now();
            let mut produced = 0usize;
            let mut out = Vec::new();
            for block in 0..(10 * SAMPLE_RATE as usize / BLOCK_FRAMES) {
                let block_time = origin + sample_duration(block * BLOCK_FRAMES);
                let due = mix_due(block_time + sample_duration(BLOCK_FRAMES));
                loop {
                    let at = origin + sample_duration(produced);
                    // Llega al terminar el paquete y con 0 a 4 ms de retraso.
                    let jitter = Duration::from_millis((produced / packet % 5) as u64);
                    if at + sample_duration(packet) + jitter > due {
                        break;
                    }
                    input.push_interleaved(&vec![0.5; packet], 1, Some(at));
                    produced += packet;
                }
                let mut mix = vec![0.; BLOCK_FRAMES * CHANNELS];
                input.mix_into(&mut mix, block_time);
                out.push(mix);
            }
            for (i, mix) in out.iter().enumerate().skip(4) {
                let silent = mix.iter().filter(|v| (**v - 0.5).abs() > 1e-6).count();
                assert_eq!(silent, 0, "paquetes de {packet}: {silent} muestras perdidas en el bloque {i}");
            }
        }
    }

    #[test]
    fn a_mic_on_one_channel_is_heard_on_both() {
        let input = AudioInput::microphone();
        let voice = |i: usize| ((i as f32) * 0.07).sin() * 0.3;
        let origin = Instant::now();
        let at = |packet: usize| origin + sample_duration(packet * 480);
        // Un segundo y medio de voz sólo por la izquierda (la derecha, mudo).
        for packet in 0..150 {
            let left: Vec<f32> = (0..480).map(|i| voice(packet * 480 + i)).collect();
            input.push_planar(&left, &[0.0; 480], at(packet));
        }
        let buf = input.buf.lock();
        let last = buf.samples.back().unwrap();
        assert_eq!(last[0], last[1], "tras 1 s se oye por los dos canales");
        assert!(buf.samples.iter().rev().take(100).any(|s| s[1].abs() > 0.1), "la derecha lleva la voz");
        drop(buf);
        // Un micro estéreo de verdad no se toca.
        let stereo = AudioInput::microphone();
        for packet in 0..150 {
            let l: Vec<f32> = (0..480).map(|i| voice(packet * 480 + i)).collect();
            let r: Vec<f32> = l.iter().map(|v| v * 0.5).collect();
            stereo.push_planar(&l, &r, at(packet));
        }
        let buf = stereo.buf.lock();
        let last = buf.samples.back().unwrap();
        assert!((last[1] - last[0] * 0.5).abs() < 1e-6);
        // Otras entradas (audio del sistema) nunca se tocan.
        let system = AudioInput::default();
        for packet in 0..150 {
            let left: Vec<f32> = (0..480).map(|i| voice(packet * 480 + i)).collect();
            system.push_planar(&left, &[0.0; 480], at(packet));
        }
        assert!(system.buf.lock().samples.iter().all(|s| s[1] == 0.0));
    }

    #[test]
    fn soft_clip_matches_the_reference_curve() {
        let reference = |s: f32| {
            let a = s.abs();
            if a > 0.9 { s.signum() * (0.9 + 0.1 * ((a - 0.9) / (a - 0.9 + 0.1))) } else { s }
        };
        for i in -40_000..=40_000 {
            let s = i as f32 / 10_000.0;
            assert_eq!(soft_clip(s).to_bits(), reference(s).to_bits(), "{s}");
        }
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(soft_clip(bad), 0.0, "{bad} no llega al codificador");
        }
        for s in [1e3, 1e9, f32::MAX] {
            assert_eq!(soft_clip(s).to_bits(), reference(s).to_bits());
            assert!(soft_clip(s) <= 1.0 && soft_clip(-s) >= -1.0);
        }
    }

    #[test]
    fn input_mixes_and_reports_peaks() {
        let input = AudioInput::default();
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        assert!(!input.mix_into(&mut mix, Instant::now()), "sin datos no debe mezclar");
        input.push_interleaved(&vec![0.5f32; BLOCK_FRAMES * 3], 1, None);
        input.set_volume(0.5);
        assert!(input.mix_into(&mut mix, Instant::now()));
        assert!((mix[0] - 0.25).abs() < 1e-6 && (mix[1] - 0.25).abs() < 1e-6);
        let (l, r) = input.take_peak();
        assert!((l - 0.25).abs() < 1e-6 && (r - 0.25).abs() < 1e-6);
        input.set_muted(true);
        mix.fill(0.0);
        input.mix_into(&mut mix, Instant::now());
        assert_eq!(mix[0], 0.0);
    }

    #[test]
    fn media_inputs_mix_until_dropped() {
        let mixer = Mixer {
            mic: Arc::new(AudioInput::default()),
            system: Arc::new(AudioInput::default()),
            media: Mutex::new(Vec::new()),
            encodings: Mutex::default(),
            limiter: Mutex::default(),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            loudness: Mutex::default(),
            record: Mutex::default(),
            running: AtomicBool::new(false),
        };
        let input = Arc::new(AudioInput::default());
        mixer.add_input(&input);
        input.push_interleaved(&vec![0.25f32; BLOCK_FRAMES * 6], 2, None);
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        mixer.process(&mut mix, Instant::now(), false);
        // Sale con la anticipación del limitador.
        assert!((mix[LIMITER_LOOKAHEAD * CHANNELS] - 0.25).abs() < 1e-6, "el audio del vídeo debe sonar");
        drop(input);
        mixer.process(&mut mix, Instant::now(), false);
        assert!(mixer.media.lock().is_empty(), "la entrada soltada debe salir de la mezcla");
    }

    #[test]
    fn master_peak_follows_input_volume() {
        // La salida se mide después del volumen de cada entrada: es lo que se emite.
        let mixer = Mixer {
            mic: Arc::new(AudioInput::default()),
            system: Arc::new(AudioInput::default()),
            media: Mutex::new(Vec::new()),
            encodings: Mutex::default(),
            limiter: Mutex::default(),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            loudness: Mutex::default(),
            record: Mutex::default(),
            running: AtomicBool::new(false),
        };
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        mixer.mic.push_interleaved(&vec![0.4f32; BLOCK_FRAMES * 8], 1, None);
        mixer.process(&mut mix, Instant::now(), false);
        let (full, _) = mixer.take_master_peak();
        assert!((full - 0.4).abs() < 1e-6);
        // Cada cambio se nota en el bloque siguiente: el limitador retrasa la
        // salida y el primero todavía arrastra la cola del anterior.
        mixer.mic.set_volume(0.5);
        mixer.process(&mut mix, Instant::now(), false);
        mixer.take_master_peak();
        mixer.process(&mut mix, Instant::now(), false);
        let (half, _) = mixer.take_master_peak();
        assert!((half - 0.2).abs() < 1e-6, "con el micro al 50 % la salida marca {half}");
        mixer.mic.set_muted(true);
        mixer.process(&mut mix, Instant::now(), false);
        mixer.take_master_peak();
        mixer.process(&mut mix, Instant::now(), false);
        assert_eq!(mixer.take_master_peak(), (0., 0.));
    }

    /// La mezcla del directo mide su sonoridad: un tono de 1 kHz a −20 dBFS
    /// por el micro (en los dos canales) da unos −20 LUFS a los 3 s.
    #[test]
    fn the_stream_mix_reports_its_loudness() {
        let mixer = Mixer {
            mic: Arc::new(AudioInput::default()),
            system: Arc::new(AudioInput::default()),
            media: Mutex::new(Vec::new()),
            encodings: Mutex::default(),
            limiter: Mutex::default(),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            loudness: Mutex::default(),
            record: Mutex::default(),
            running: AtomicBool::new(false),
        };
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        let mut n = 0usize;
        assert_eq!(mixer.loudness(), None);
        while n < SAMPLE_RATE as usize * 7 / 2 {
            let tone: Vec<f32> = (0..BLOCK_FRAMES)
                .map(|i| 0.1 * (2.0 * std::f32::consts::PI * 997.0 * (n + i) as f32 / SAMPLE_RATE as f32).sin())
                .collect();
            n += BLOCK_FRAMES;
            mixer.mic.push_interleaved(&tone, 1, None);
            mixer.process(&mut mix, Instant::now(), false);
        }
        let lufs = mixer.loudness().expect("3 s de tono");
        assert!((lufs + 20.0).abs() < 1.0, "{lufs}");
    }

    #[test]
    fn hot_microphone_is_limited_and_reported_as_clipping() {
        // Un grito que ya llega recortado del micro, con el volumen a +3,5 dB
        // y el audio del sistema sumando encima: nada sale por encima de −1 dBFS.
        let mixer = Mixer {
            mic: Arc::new(AudioInput::microphone()),
            system: Arc::new(AudioInput::default()),
            media: Mutex::new(Vec::new()),
            encodings: Mutex::default(),
            limiter: Mutex::default(),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            loudness: Mutex::default(),
            record: Mutex::default(),
            running: AtomicBool::new(false),
        };
        mixer.mic.set_voice_processing(true);
        mixer.mic.set_volume(1.5);
        assert!(!mixer.mic.clipping());
        let shout: Vec<f32> = (0..BLOCK_FRAMES * 4)
            .map(|i| (1.6 * (std::f32::consts::TAU * 220.0 * i as f32 / SAMPLE_RATE as f32).sin()).clamp(-1.0, 1.0))
            .collect();
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        for _ in 0..3 {
            mixer.mic.push_interleaved(&shout, 1, None);
            mixer.system.push_interleaved(&vec![0.5; BLOCK_FRAMES * 8], 2, None);
            for _ in 0..4 {
                mixer.process(&mut mix, Instant::now(), false);
                let peak = mix.iter().fold(0f32, |m, s| m.max(s.abs()));
                assert!(peak <= super::super::voice::LIMITER_CEILING + 1e-5, "pico {peak}");
            }
        }
        assert!(mixer.mic.clipping(), "el recorte de la entrada se avisa");
        // El audio del sistema no se vigila: no es una entrada con ganancia que bajar.
        assert!(!mixer.system.clipping());
    }

    #[test]
    fn mixes_in_order_when_the_ring_buffer_wraps() {
        let input = AudioInput::default();
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        // Llenar y vaciar a destiempo hace que el búfer circular dé la vuelta.
        let block = |l: f32, r: f32, frames: usize| -> Vec<f32> { (0..frames).flat_map(|_| [l, r]).collect() };
        for round in 0..20 {
            input.push_interleaved(&block(0.1, 0.9, BLOCK_FRAMES + 333), 2, None);
            mix.fill(0.0);
            if input.mix_into(&mut mix, Instant::now()) {
                assert!(mix.chunks(2).all(|f| f == [0.1, 0.9]), "ronda {round}: L/R intercalados en orden");
                let (l, r) = input.take_peak();
                assert!((l - 0.1).abs() < 1e-6 && (r - 0.9).abs() < 1e-6, "picos por canal: {l} {r}");
            }
        }
    }

    #[test]
    fn resample_changes_length_and_keeps_both_channels() {
        let input = AudioInput::default();
        input.push_resampled(441, 44_100, None, |i| [i as f32 / 441., -(i as f32) / 441.]);
        let mut buf = input.buf.lock();
        let out = buf.samples.make_contiguous().as_flattened();
        assert_eq!(out.len(), 480 * CHANNELS);
        assert!(out.chunks_exact(2).all(|pair| pair[0] == -pair[1]));
        assert!(out.chunks_exact(2).map(|pair| pair[0]).is_sorted());
        assert!((out[240 * CHANNELS] - 0.5).abs() < 0.01);
    }

    #[test]
    fn resampling_is_independent_of_capture_packet_size() {
        let input = AudioInput::default();
        let whole = AudioInput::default();
        let sample = |n: usize| [(n as f32 * 0.17).sin(); 2];
        for rate in [44100, 96000] {
            whole.clear();
            input.clear();
            whole.push_resampled(2000, rate, None, sample);
            for start in (0..2000).step_by(7) {
                input.push_resampled((2000 - start).min(7), rate, None, |i| sample(start + i));
            }
            assert_eq!(input.buf.lock().samples, whole.buf.lock().samples);
            assert_eq!(input.buf.lock().samples.len(), 2000 * SAMPLE_RATE as usize / rate as usize);
        }
    }

    #[test]
    fn oversized_audio_keeps_the_same_tail_without_growing_the_ring() {
        let input = AudioInput::default();
        input.push_interleaved(&[0.25; 100], 1, None);
        let packet: Vec<_> = (0..MAX_BUFFERED * 3).map(|i| i as f32).collect();
        input.push_interleaved(&packet, 2, None);
        let mut buf = input.buf.lock();
        assert!(buf.samples.capacity() <= MAX_BUFFERED);
        assert_eq!(buf.samples.make_contiguous().as_flattened(), &packet[packet.len() - MAX_BUFFERED..]);
    }

    #[test]
    fn input_caps_latency() {
        let input = AudioInput::default();
        for _ in 0..100 {
            input.push_interleaved(&vec![0.1f32; BLOCK_FRAMES * 2], 2, None);
        }
        assert!(input.buf.lock().samples.len() <= MAX_BUFFERED);
    }

    /// Bloques de 256 muestras como los de PipeWire con un juego abierto: cada
    /// 12 bloques el hilo de captura se atasca 30 ms y los que esperaban llegan
    /// de golpe. Devuelve la mezcla tras el arranque, con el sello de `stamp`.
    fn bursty_capture_mix(mut stamp: impl FnMut(Duration, usize, Instant) -> Instant) -> Vec<f32> {
        let epoch = Instant::now();
        let input = AudioInput::default();
        let chunk = 256usize;
        let chunks = 400usize;
        let mut arrivals = Vec::with_capacity(chunks);
        let mut last = epoch;
        for k in 0..chunks {
            let natural = epoch + sample_duration((k + 1) * chunk) + Duration::from_millis(1);
            let stall = if k % 12 == 0 { Duration::from_millis(30) } else { Duration::ZERO };
            last = (natural + stall).max(last);
            arrivals.push(last);
        }
        let mut next = 0;
        let mut phase = 0f32;
        let mut out = Vec::new();
        let blocks = chunks * chunk / BLOCK_FRAMES - 4;
        for i in 0..blocks {
            let block_time = epoch + sample_duration(i * BLOCK_FRAMES);
            // El mezclador procesa el bloque `i` al terminar: con lo que ya llegó.
            let processed_at = epoch + sample_duration((i + 1) * BLOCK_FRAMES);
            while next < chunks && arrivals[next] <= processed_at {
                let samples: Vec<f32> = (0..chunk).map(|_| { phase += 0.05; phase.sin() * 0.5 + 0.6 }).collect();
                let pts = sample_duration(next * chunk);
                input.push_interleaved(&samples, 1, Some(stamp(pts, chunk, arrivals[next])));
                next += 1;
            }
            let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
            input.mix_into(&mut mix, block_time);
            if i >= 4 {
                out.extend(mix.chunks(CHANNELS).map(|f| f[0]));
            }
        }
        out
    }

    #[test]
    fn bursty_capture_stays_continuous_with_its_own_timestamps() {
        // Con la hora de llegada, cada atasco mete silencio y recorta audio: el
        // «uuu aaa» que se oía con el audio de Fortnite en directo.
        let by_arrival = bursty_capture_mix(|_, frames, arrival| arrival - sample_duration(frames));
        assert!(by_arrival.contains(&0.0), "la hora de llegada debería trocear el audio");
        let mut clock = CaptureClock::default();
        let by_pts = bursty_capture_mix(|pts, frames, arrival| clock.stamp(Some(pts), frames, arrival));
        let silent = by_pts.iter().filter(|v| **v == 0.0).count();
        assert_eq!(silent, 0, "con la marca de tiempo de cada bloque no hay huecos");
        // Cada muestra sigue a la anterior: ni recortes ni repeticiones.
        let steps = by_pts.windows(2).filter(|w| (w[1] - w[0]).abs() > 0.03).count();
        assert_eq!(steps, 0, "la señal sale continua");
    }

    #[test]
    fn capture_clock_follows_the_capture_and_resyncs_after_a_jump() {
        let now = Instant::now() + Duration::from_secs(5);
        let mut clock = CaptureClock::default();
        let block = sample_duration(256);
        // El primer bloque se ancla a su llegada (que marca su final).
        assert_eq!(clock.stamp(Some(Duration::from_secs(10)), 256, now), now - block);
        // Llega 40 ms tarde, pero su sello es el suyo.
        let late = now + block + Duration::from_millis(40);
        assert_eq!(clock.stamp(Some(Duration::from_secs(10) + block), 256, late), now);
        // Sin sello: la hora de llegada, como antes.
        assert_eq!(clock.stamp(None, 256, late), late - block);
        // La captura se reinicia (el sello vuelve atrás): nuevo ancla.
        let later = now + Duration::from_secs(1);
        assert_eq!(clock.stamp(Some(Duration::ZERO), 256, later), later - block);
        // Un sello que se aleja de la llegada más de lo razonable: nuevo ancla.
        let far = later + Duration::from_secs(3);
        assert_eq!(clock.stamp(Some(Duration::from_millis(20)), 256, far), far - block);
    }
}
