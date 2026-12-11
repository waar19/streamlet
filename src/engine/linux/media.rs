//! Fuente de vídeo en Linux: decodifica un archivo con GStreamer (NVDEC o
//! VA-API si los hay) en su propio hilo y publica cada fotograma a su hora. El
//! audio entra en el mezclador como una entrada más, al mismo reloj que la imagen.
//!
//! Es una copia de `engine/media.rs` (macOS) con el lector de `platform::av` de
//! Linux: si cambias el reloj, el bucle o la reanudación aquí, cámbialos también allí.

use super::audio::{AudioInput, BLOCK_FRAMES, SAMPLE_RATE};
use super::capture::FrameSlot;
use platform::av::{Asset, Reader};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Margen de decodificación. Ambas pistas conservan su hora de presentación.
const VIDEO_LEAD: Duration = Duration::from_millis(45);
const AUDIO_LEAD: Duration = Duration::from_millis(110);
/// Margen de audio entregado por debajo del cual se vuelve a rellenar.
const AUDIO_REFILL: Duration = Duration::from_millis(80);
/// Espera máxima entre vueltas del bucle (para atender a la cancelación).
const MAX_WAIT: Duration = Duration::from_millis(20);
/// Más que esto (unos 115 días) sólo lo declara un archivo dañado.
const MAX_DURATION_SECS: f64 = 1.0e7;
const CHANNELS: usize = 2;

/// Ajustes que cambian sin reiniciar la reproducción.
pub struct VideoControl {
    pub audio: Arc<AudioInput>,
    pub looping: AtomicBool,
}

impl Default for VideoControl {
    fn default() -> Self {
        Self { audio: Arc::new(AudioInput::default()), looping: AtomicBool::new(true) }
    }
}

/// Reproduce mientras existe; al soltarlo se detiene.
pub struct VideoPlayer {
    cancelled: Arc<AtomicBool>,
    control: Arc<VideoControl>,
}

impl VideoPlayer {
    /// `active`: si alguien usa los frames. Mientras no (ventana oculta y sin
    /// emisión ni grabación) el reloj y el audio siguen, pero no se decodifica la
    /// imagen; al volver, se retoma en el punto en que va la reproducción.
    pub fn start(path: &str, slot: Arc<FrameSlot>, control: Arc<VideoControl>, active: Arc<AtomicBool>, fps: u32) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let (path, stop, ctl) = (path.to_string(), cancelled.clone(), control.clone());
        let spawned = std::thread::Builder::new()
            .name("midulive-video".into())
            .spawn(move || {
                platform::process::set_thread_qos(platform::process::ThreadQos::UserInitiated);
                play(&path, &slot, &ctl, &stop, &active, fps)
            });
        if let Err(e) = spawned {
            log::warn!("No se pudo arrancar el hilo de vídeo: {e}");
        }
        Self { cancelled, control }
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.control.audio.clear();
    }
}

/// Una pasada por el archivo (cada vuelta del bucle crea un lector nuevo).
type Pass = Reader;

/// Cómo acabó (un tramo de) una pasada.
enum PassEnd {
    /// Llegó al final del archivo. `produced`: salió imagen o audio.
    Finished { produced: bool },
    /// Cambió si se usan los frames: la pasada sigue en `at` (posición en el
    /// archivo) con o sin imagen. `audio_at`: hasta dónde ya se entregó el audio.
    Switch { at: Duration, audio_at: Duration },
}

fn play(path: &str, slot: &FrameSlot, control: &VideoControl, cancelled: &AtomicBool, active: &AtomicBool, fps: u32) {
    if path.is_empty() {
        return;
    }
    // Un disco externo que aún no se ha montado (o iCloud descargando el
    // archivo) no deja la fuente vacía para siempre: se espera a que aparezca.
    let mut warned = false;
    while !std::path::Path::new(path).is_file() {
        if !warned {
            warned = true;
            log::warn!("Vídeo no encontrado: {path}; se esperará a que aparezca");
        }
        for _ in 0..20 {
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let asset = Asset::open(path);
    let duration = asset.duration_secs();
    // Una duración absurda (archivo dañado) desbordaría `origin + duration`: se
    // trata como desconocida.
    let known = duration.is_finite() && duration > 0.0 && duration < MAX_DURATION_SECS;
    let duration = Duration::from_secs_f64(if known { duration } else { 0.0 });
    // Con duración desconocida no se puede retomar a mitad: siempre con imagen,
    // y la pasada no se corta aunque nadie use los frames.
    let always = AtomicBool::new(true);
    let active = if duration.is_zero() { &always } else { active };
    let has_audio = asset.has_audio();
    let mut origin = super::sys::video_ticks(Instant::now(), fps).2;
    let mut failures = 0;
    // Dónde sigue la pasada en curso tras un cambio (posición y audio entregado).
    let mut resume: Option<(Duration, Duration)> = None;
    // El lector de la pasada anterior (y si traía imagen): cada vuelta lo rebobina.
    let mut reader: Option<(Pass, bool)> = None;
    while !cancelled.load(Ordering::Relaxed) {
        if let Some(ahead) = origin.checked_duration_since(Instant::now())
            && ahead > VIDEO_LEAD
        {
            std::thread::sleep((ahead - VIDEO_LEAD).min(MAX_WAIT));
            continue;
        }
        let with_video = active.load(Ordering::Relaxed);
        let (start, audio_from) = resume.take().unwrap_or_default();
        let end = if !start.is_zero() && start >= duration {
            PassEnd::Finished { produced: true }
        } else if !with_video && !has_audio {
            wait_inactive(origin, duration, active, cancelled)
        } else {
            match reuse(&mut reader, &asset, start, with_video) {
                Some(pass) => run_pass(pass, origin, audio_from, slot, control, cancelled, active, with_video),
                None => PassEnd::Finished { produced: false },
            }
        };
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        match end {
            PassEnd::Switch { at, audio_at } => {
                let now = if active.load(Ordering::Relaxed) { "se retoma" } else { "deja de decodificarse" };
                log::info!("Vídeo: la imagen {now} en {:.2} s", at.as_secs_f64());
                resume = Some((at, audio_at));
                continue;
            }
            // Retomada a mitad, puede no quedar nada que leer: no es un fallo.
            PassEnd::Finished { produced: false } if start.is_zero() => {
                // El siguiente intento abre el archivo de nuevo (pudo cambiar).
                reader = None;
                // Un archivo que no se puede leer ahora (disco externo dormido, iCloud
                // descargándolo) puede volver: se reintenta cada vez más espaciado
                // (hasta 30 s) en vez de dejar la fuente congelada para siempre.
                failures += 1;
                if failures == 3 {
                    log::warn!("No se pudo reproducir el vídeo {path}; se seguirá reintentando");
                }
                if failures >= 3 {
                    let wait = Duration::from_secs((1u64 << (failures - 3).min(5)).min(30));
                    let until = Instant::now() + wait;
                    while Instant::now() < until {
                        if cancelled.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    origin = super::sys::video_ticks(Instant::now(), fps).2;
                    continue;
                }
            }
            PassEnd::Finished { produced: true } if failures >= 3 => {
                log::info!("Vídeo {path}: reproducción recuperada");
                failures = 0;
            }
            PassEnd::Finished { .. } => failures = 0,
        }
        // Sin bucle: se queda el último fotograma hasta que se active o se quite la fuente.
        let paused = !control.looping.load(Ordering::Relaxed);
        while !control.looping.load(Ordering::Relaxed) {
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // La vuelta empieza justo donde acaba la anterior; si ya vamos tarde, desde ahora.
        let next = origin + duration;
        let now = Instant::now();
        origin = if paused || duration.is_zero() || now.saturating_duration_since(next) > Duration::from_millis(250) {
            super::sys::video_ticks(now, fps).2
        } else {
            next
        };
    }
}

/// El lector de la pasada anterior rebobinado hasta `start` si sirve (con o
/// sin imagen igual que ahora); si no, uno nuevo.
fn reuse<'a>(reader: &'a mut Option<(Pass, bool)>, asset: &Asset, start: Duration, with_video: bool) -> Option<&'a Pass> {
    let reusable = matches!(reader, Some((pass, video)) if *video == with_video && pass.rewind(start).is_ok());
    if !reusable {
        // El anterior se suelta antes: no hacen falta dos decodificadores a la vez.
        *reader = None;
        *reader = open(asset, start, with_video).map(|pass| (pass, with_video));
    }
    reader.as_ref().map(|(pass, _)| pass)
}

/// Sin imagen que decodificar ni audio: sólo corre el reloj hasta el final de
/// la pasada o hasta que vuelvan a usarse los frames.
fn wait_inactive(origin: Instant, duration: Duration, active: &AtomicBool, cancelled: &AtomicBool) -> PassEnd {
    while !cancelled.load(Ordering::Relaxed) {
        let elapsed = origin.elapsed();
        if active.load(Ordering::Relaxed) {
            return PassEnd::Switch { at: elapsed, audio_at: elapsed };
        }
        if elapsed >= duration {
            break;
        }
        std::thread::sleep(MAX_WAIT);
    }
    PassEnd::Finished { produced: true }
}

/// Lector desde `start` (posición en el archivo), con imagen sólo si `with_video`.
fn open(asset: &Asset, start: Duration, with_video: bool) -> Option<Pass> {
    // PCM float32 intercalado a 48 kHz estéreo: el formato del mezclador.
    match asset.reader(start, with_video, SAMPLE_RATE, CHANNELS as u32) {
        Ok(pass) => Some(pass),
        Err(error) => {
            log::warn!("{error}");
            None
        }
    }
}

/// Posición en el archivo de una muestra (0 si está dañada).
fn valid(pts: Duration) -> Duration {
    if pts.as_secs_f64() < MAX_DURATION_SECS { pts } else { Duration::ZERO }
}

/// Reproduce (lo que queda de) una pasada con el reloj empezando en `origin`.
/// El audio anterior a `audio_from` ya se entregó y se salta. Si cambia si se
/// usan los frames (`active` distinto de `with_video`), se para para seguir en
/// otro lector (ver `PassEnd::Switch`).
#[allow(clippy::too_many_arguments)]
fn run_pass(
    pass: &Pass,
    origin: Instant,
    audio_from: Duration,
    slot: &FrameSlot,
    control: &VideoControl,
    cancelled: &AtomicBool,
    active: &AtomicBool,
    with_video: bool,
) -> PassEnd {
    let mut next_frame = pass.next_video();
    let mut audio: Vec<f32> = Vec::new();
    let mut audio_pos = 0usize; // muestras (no fotogramas) ya entregadas de `audio`
    let mut audio_at = audio_from; // instante del primer fotograma pendiente de `audio`
    let mut audio_done = !pass.has_audio();
    let mut produced = false;
    let frame_secs = 1.0 / SAMPLE_RATE as f64;
    while !cancelled.load(Ordering::Relaxed) {
        if active.load(Ordering::Relaxed) != with_video {
            let at = origin.elapsed();
            return PassEnd::Switch { at, audio_at: audio_at.max(at) };
        }
        let Some(wake) = (|| {
            let elapsed = origin.elapsed();
            // Audio: se entrega lo que cae antes de `elapsed + AUDIO_LEAD`.
            let horizon = elapsed + AUDIO_LEAD;
            while !audio_done {
                if audio_pos >= audio.len() {
                    match pass.next_audio() {
                        Some(sample) => {
                            audio_at = valid(sample.pts);
                            let keep_from = elapsed.saturating_sub(Duration::from_secs_f64(BLOCK_FRAMES as f64 * frame_secs))
                                .max(audio_from);
                            let length = ((sample.data.len() / CHANNELS) as f64 * frame_secs).min(MAX_DURATION_SECS);
                            if audio_at.saturating_add(Duration::from_secs_f64(length)) <= keep_from {
                                continue;
                            }
                            audio = sample.data;
                            audio_pos = 0;
                            if audio_at < keep_from {
                                let frames = ((keep_from - audio_at).as_secs_f64() / frame_secs) as usize;
                                audio_pos = (frames * CHANNELS).min(audio.len()) & !1;
                                audio_at += Duration::from_secs_f64((audio_pos / CHANNELS) as f64 * frame_secs);
                            }
                            continue;
                        }
                        None => {
                            audio_done = true;
                            break;
                        }
                    }
                }
                if audio_at >= horizon {
                    break;
                }
                let frames_due = ((horizon - audio_at).as_secs_f64() / frame_secs).ceil() as usize;
                let take = (frames_due * CHANNELS).min(audio.len() - audio_pos) & !1;
                if take == 0 {
                    break;
                }
                control.audio.push_interleaved(&audio[audio_pos..audio_pos + take], CHANNELS, origin.checked_add(audio_at));
                audio_pos += take;
                audio_at = audio_at.saturating_add(Duration::from_secs_f64((take / CHANNELS) as f64 * frame_secs));
                produced = true;
            }
            // Si el lector se atasca, sirve primero el PCM y salta imágenes ya
            // sustituidas. Acota el trabajo de vídeo entre dos entregas de audio.
            let video_budget = Instant::now() + Duration::from_millis(5);
            while let Some(sample) = next_frame.take() {
                let time = valid(sample.pts);
                let elapsed = origin.elapsed();
                if time > elapsed + VIDEO_LEAD {
                    next_frame = Some(sample);
                    break;
                }
                next_frame = pass.next_video();
                if next_frame.as_ref().is_none_or(|next| valid(next.pts) > origin.elapsed())
                    && let Some(image) = sample.image
                    && let Some(when) = origin.checked_add(time)
                {
                    slot.schedule(when, image);
                    produced = true;
                }
                if Instant::now() >= video_budget {
                    break;
                }
            }
            if next_frame.is_none() && audio_done {
                return None;
            }
            // Duerme hasta lo siguiente que toque (fotograma o bloque de audio).
            let mut wake = MAX_WAIT;
            if let Some(sample) = &next_frame {
                wake = wake.min(valid(sample.pts).saturating_sub(elapsed + VIDEO_LEAD));
            }
            if !audio_done {
                // Se rellena cuando el audio entregado baja de `AUDIO_REFILL` por
                // delante (se entrega hasta `AUDIO_LEAD`): unos 30 ms de sueño en
                // vez de despertar cada 10 ms con el mismo margen de seguridad.
                wake = wake.min(audio_at.saturating_sub(origin.elapsed() + AUDIO_REFILL));
            }
            Some(wake)
        })() else {
            break;
        };
        std::thread::sleep(wake.max(Duration::from_millis(1)));
    }
    if let Some(error) = pass.finish() {
        log::warn!("Error leyendo el vídeo: {error}");
    }
    PassEnd::Finished { produced }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(name: &str, frames: u32) -> (std::path::PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("midulive-media-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("muestra.mp4").display().to_string();
        platform::av::write_test_video(&path, frames, false).unwrap();
        (dir, path)
    }

    /// Fotogramas publicados en `slot` durante `time`, presentándolos cada
    /// pocos milisegundos como hace el compositor en cada tick.
    fn frames_during(slot: &FrameSlot, time: Duration) -> u64 {
        let start = slot.generation();
        let until = Instant::now() + time;
        while Instant::now() < until {
            slot.present_through(Instant::now());
            std::thread::sleep(Duration::from_millis(3));
        }
        slot.generation() - start
    }

    /// Espera (presentando fotogramas) hasta que se cumpla `ready`, como mucho 5 s.
    /// Abrir o cerrar NVDEC cuesta unas décimas, y más de un segundo si otras
    /// pruebas usan la GPU a la vez: por eso se espera en vez de dar un plazo fijo.
    fn wait_for(slot: &FrameSlot, what: &str, ready: impl Fn() -> bool) {
        let start = Instant::now();
        while !ready() {
            assert!(start.elapsed() < Duration::from_secs(5), "{what}: no llegó en 5 s");
            frames_during(slot, Duration::from_millis(10));
        }
        eprintln!("{what}: {:?}", start.elapsed());
    }

    #[test]
    fn plays_frames_on_time_with_audio_and_loops() {
        // 1 s de vídeo: en 2,5 s tiene que haber dado la vuelta.
        let (dir, path) = sample("bucle", 30);
        let slot = Arc::new(FrameSlot::default());
        let control = Arc::new(VideoControl::default());
        let player = VideoPlayer::start(&path, slot.clone(), control.clone(), Arc::new(AtomicBool::new(true)), 30);
        wait_for(&slot, "imagen", || slot.get().is_some());
        let frame = slot.get().unwrap();
        assert_eq!((frame.width(), frame.height()), (320, 240));
        wait_for(&slot, "audio", || control.audio.is_live());
        // A su hora: unos 30 por segundo, también al dar la vuelta (sin parón).
        let (start, mut last, mut gap) = (slot.generation(), Instant::now(), Duration::ZERO);
        let until = Instant::now() + Duration::from_millis(2500);
        while Instant::now() < until {
            let seen = slot.generation();
            frames_during(&slot, Duration::from_millis(1));
            if slot.generation() != seen {
                gap = gap.max(last.elapsed());
                last = Instant::now();
            }
        }
        let shown = slot.generation() - start;
        eprintln!("{shown} fotogramas en 2,5 s; mayor hueco {gap:?}");
        assert!((65..=85).contains(&shown), "{shown} fotogramas en 2,5 s");
        assert!(gap < Duration::from_millis(120), "parón de {gap:?} al dar la vuelta");
        assert!(control.audio.is_live(), "el audio sigue tras la vuelta");

        // Sin bucle se queda en el último fotograma, sin audio.
        control.looping.store(false, Ordering::Relaxed);
        frames_during(&slot, Duration::from_millis(1300));
        assert_eq!(frames_during(&slot, Duration::from_millis(400)), 0);
        assert!(!control.audio.is_live());
        // Al reactivarlo vuelve a empezar.
        control.looping.store(true, Ordering::Relaxed);
        assert!(frames_during(&slot, Duration::from_millis(500)) > 8);
        drop(player);
        frames_during(&slot, Duration::from_millis(200));
        assert_eq!(frames_during(&slot, Duration::from_millis(300)), 0, "parado al soltarlo");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stops_decoding_images_while_nobody_looks() {
        let (dir, path) = sample("inactivo", 120);
        let slot = Arc::new(FrameSlot::default());
        let control = Arc::new(VideoControl::default());
        let active = Arc::new(AtomicBool::new(true));
        let _player = VideoPlayer::start(&path, slot.clone(), control.clone(), active.clone(), 30);
        wait_for(&slot, "imagen", || slot.get().is_some());
        // Sin nadie mirando: no salen fotogramas, pero el audio sigue.
        active.store(false, Ordering::Relaxed);
        frames_during(&slot, Duration::from_millis(300));
        assert!(frames_during(&slot, Duration::from_millis(500)) <= 1);
        wait_for(&slot, "audio sin imagen", || control.audio.is_live());
        // Al volver, se retoma la imagen donde va la reproducción.
        active.store(true, Ordering::Relaxed);
        let before = slot.generation();
        wait_for(&slot, "imagen de nuevo", || slot.generation() > before + 8);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_file_waits_without_failing() {
        let slot = Arc::new(FrameSlot::default());
        let missing = std::env::temp_dir().join("midulive-no-existe.mp4").display().to_string();
        let player = VideoPlayer::start(&missing, slot.clone(), Arc::default(), Arc::new(AtomicBool::new(true)), 30);
        std::thread::sleep(Duration::from_millis(300));
        assert!(slot.get().is_none());
        drop(player);
    }
}
