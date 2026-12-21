//! Núcleo del motor: hilo de composición, sesiones de codificación y salidas.
//!
//! Hay hasta dos lienzos: el principal y, opcionalmente, uno vertical con sus
//! propias posiciones de fuentes. Cada lienzo que se emite (o se graba) tiene
//! su codificador y su reparto a destinos; el audio se codifica una sola vez y
//! va a todos (salvo a los que lo piden a otra frecuencia).

use super::audio::{Mixer, SAMPLE_RATE};
use super::capture::{CaptureKey, FrameSlot, MaskedSlot};
use super::compositor::{Compositor, MetalResources, SourceFrame, Target};
use super::enhanced::{EnhancedState, Interleaver};
use super::flv::{self, MediaPacket, StreamInfo};
use super::gpu::{EncoderStatus, GpuSampler, GpuStats, Renderer};
use super::media::VideoControl;
use super::output::{BroadcastOptions, Broadcaster, DestState, Headers, OutputWorkers, QueueSample};
use super::recorder::Recorder;
use super::segment::Segmenter;
use super::sys::PixelBuffer;
use super::video_encoder::{FrameTick, KeyframeNeed, KeyframeRequester, VideoEncoder, VideoEncoderConfig};
use crate::config::{
    AudioSettings, Canvas, Config, CountdownState, Destination, EncoderKind, H264Profile, RateControl, Scene, Source,
    SourceKind, TransitionKind, TransitionSettings, VideoSettings,
};
use crate::i18n::tr;
use anyhow::{Result, bail};
use parking_lot::{Mutex, RwLock};
use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

mod enhanced_session;
pub mod link;

#[cfg(test)]
pub(crate) use enhanced_session::tests::fake_server;

/// Recibe los paquetes codificados de un lienzo y los reparte a directo y grabación.
#[derive(Default)]
struct Hub {
    interleaver: Option<Mutex<Interleaver>>,
    headers: Mutex<Headers>,
    broadcaster: RwLock<Option<Broadcaster>>,
    recorder: RwLock<Option<Recorder>>,
    /// El último minuto, para clips y shorts (ver `super::clip`).
    clip: Mutex<Option<super::clip::ClipBuffer>>,
}

impl Hub {
    fn push(&self, pkt: &MediaPacket) {
        if let Some(interleaver) = &self.interleaver
            && pkt.kind != flv::PacketKind::Script
        {
            // Se conserva el orden también cuando AAC y VideoToolbox llaman desde hilos distintos.
            let mut interleaver = interleaver.lock();
            let late_video = |track| {
                if let Some(output) = self.broadcaster.read().as_ref() {
                    output.late_video(track);
                }
            };
            interleaver.push_with(pkt.clone(), Instant::now(), late_video, |ready| self.forward(&ready));
        } else {
            self.forward(pkt);
        }
    }

    fn forward(&self, pkt: &MediaPacket) {
        if pkt.header {
            self.headers.lock().update(pkt);
        }
        if let Some(b) = self.broadcaster.read().as_ref() {
            b.push(pkt);
        }
        if let Some(r) = self.recorder.read().as_ref() {
            r.push(pkt);
        }
        // Al búfer de clips sólo va el vídeo: su audio es el de la grabación.
        if pkt.kind == flv::PacketKind::Video
            && let Some(clip) = self.clip.lock().as_mut()
        {
            clip.push_video(pkt);
        }
    }

    /// Audio de la mezcla de la grabación: cada pista al grabador y la mezcla
    /// (pista 0) también al búfer de clips.
    fn push_record_audio(&self, track: u8, pkt: &MediaPacket) {
        if let Some(recorder) = self.recorder.read().as_ref() {
            recorder.push_audio(track, pkt);
        }
        if track == 0
            && let Some(clip) = self.clip.lock().as_mut()
        {
            clip.push_audio(pkt);
        }
    }

    fn idle(&self) -> bool {
        self.broadcaster.read().is_none() && self.recorder.read().is_none() && self.clip.lock().is_none()
    }

    /// Tras instalar un reparto o una grabación con una copia de las cabeceras:
    /// le pasa las que llegaron entre la copia y la instalación. Sin esto, un
    /// destino o un MP4 podían quedarse sin la del vídeo para siempre.
    fn sync_headers(&self) {
        // Copia fuera del cerrojo: `add_regular_destination` toma los dos al revés.
        let headers = self.headers.lock().clone();
        if let Some(b) = self.broadcaster.read().as_ref() {
            b.adopt_headers(&headers);
        }
        if let Some(r) = self.recorder.read().as_ref() {
            // La grabación conserva la primera cabecera de cada tipo e ignora las repetidas.
            for pkt in headers.video.iter().chain(&headers.audio) {
                r.push(pkt);
            }
        }
    }
}

/// Reparte el audio (codificado una vez) a los lienzos que están en marcha.
#[derive(Default)]
struct AudioFanout {
    hubs: RwLock<Vec<Arc<Hub>>>,
    /// Cabecera AAC: la necesita cualquier lienzo que arranque más tarde.
    header: Mutex<Option<MediaPacket>>,
}

impl AudioFanout {
    fn push(&self, pkt: MediaPacket) {
        if pkt.track != 0 {
            // A otra frecuencia: sólo para los destinos que la piden, nunca para la
            // grabación ni para Enhanced Broadcasting.
            for hub in self.hubs.read().iter().filter(|h| h.interleaver.is_none()) {
                if let Some(b) = hub.broadcaster.read().as_ref() {
                    b.push(&pkt);
                }
            }
            return;
        }
        if pkt.header {
            *self.header.lock() = Some(pkt.clone());
        }
        for hub in self.hubs.read().iter() {
            hub.push(&pkt);
        }
    }

    fn add(&self, hub: &Arc<Hub>) {
        let mut hubs = self.hubs.write();
        if let Some(header) = self.header.lock().clone() {
            hub.push(&header);
        }
        hubs.push(hub.clone());
    }

    fn remove(&self, hub: &Arc<Hub>) {
        self.hubs.write().retain(|h| !Arc::ptr_eq(h, hub));
    }
}

/// Codificador y reparto de un lienzo.
struct Pipeline {
    encoder: Arc<VideoEncoder>,
    kind: EncoderKind,
    hub: Arc<Hub>,
    info: SessionInfo,
    /// Bitrate dinámico (`None` si está desactivado).
    governor: Option<Mutex<Governor>>,
    /// Tamaño al que se compone el lienzo (el codificador lo escala a `info`).
    render: (u32, u32),
    /// Se codifica uno de cada `divisor` fotogramas del lienzo.
    divisor: u32,
}

struct Session {
    /// Por lienzo: [principal, vertical].
    pipelines: [Option<Pipeline>; 2],
    /// Codificador propio para grabación local cuando no reutiliza el de emisión.
    recording: Option<Pipeline>,
    /// Twitch Enhanced Broadcasting: sus calidades y su conexión.
    enhanced: Option<enhanced_session::Enhanced>,
    audio: Arc<AudioFanout>,
    started: Instant,
}

fn ix(canvas: Canvas) -> usize {
    match canvas {
        Canvas::Main => 0,
        Canvas::Vertical => 1,
    }
}

#[derive(Clone, Copy)]
struct SessionInfo {
    width: u32,
    height: u32,
    fps: u32,
    video_kbps: u32,
    audio_kbps: u32,
    hevc: bool,
}

/// «Emisión iniciada» con lo que sale de verdad por cada lienzo (la calidad
/// automática y el codificador de reserva pueden cambiar lo elegido).
fn started_line(names: &[&str], live: &[(SessionInfo, Option<bool>)]) -> String {
    let canvases: Vec<String> = live
        .iter()
        .map(|(info, hardware)| {
            let kind = match hardware {
                Some(true) => " (hardware)",
                Some(false) => " (software)",
                None => "",
            };
            format!("{}×{}@{} a {} kbps{kind}", info.width, info.height, info.fps, info.video_kbps)
        })
        .collect();
    let audio = live.first().map_or(0, |(info, _)| info.audio_kbps);
    format!("Emisión iniciada: {} · {} · audio {audio} kbps", names.join(", "), canvases.join(" + "))
}

impl SessionInfo {
    fn stream_info(&self) -> StreamInfo {
        StreamInfo {
            width: self.width,
            height: self.height,
            fps: self.fps,
            video_kbps: self.video_kbps,
            audio_kbps: self.audio_kbps,
            hevc: self.hevc,
        }
    }
}

#[derive(Clone)]
struct CaptureSlot {
    raw: Arc<FrameSlot>,
    mask: Option<Arc<MaskedSlot>>,
}

impl CaptureSlot {
    fn generation(&self) -> (u64, u64) {
        let masked = self.mask.as_ref().map_or(0, |m| m.generation());
        if masked == 0 { (self.raw.generation(), 0) } else { (0, masked) }
    }

    fn frame(&self) -> Option<SourceFrame> {
        if let Some((frame, person)) = self.mask.as_ref().and_then(|m| m.get()) {
            return Some(SourceFrame { frame, person: Some(person) });
        }
        self.raw.get().map(|frame| SourceFrame { frame, person: None })
    }
}

type CaptureSlots = HashMap<CaptureKey, CaptureSlot>;

/// Sesión de una captura que se está reabriendo (ver `Inner::reopen_capture`).
struct Reopening;

/// En esta entrada publica la rama de vista previa de NVENC. Se conserva
/// el FrameSlot para los lectores y para el primer tick de vuelta por RAM.
#[cfg(windows)]
struct SharedWindow;

struct CaptureEntry {
    slot: Arc<FrameSlot>,
    /// Sólo en vídeos: silencio y bucle, que se ajustan sin reiniciar.
    video: Option<Arc<VideoControl>>,
    /// Sólo mientras alguna fuente visible de esta captura quita el fondo.
    segmenter: Option<Segmenter>,
    /// La necesita la escena (o la saliente): si no, está en espera (directo).
    in_scene: bool,
    /// `in_scene` y alguien usa los frames: las pantallas en espera sólo dan
    /// una imagen por segundo.
    shown: Arc<AtomicBool>,
    _session: Arc<dyn Any + Send + Sync>,
}

/// Cambio de escena en curso.
struct Transition {
    from: Arc<Scene>,
    start: Instant,
    duration: Duration,
    kind: TransitionKind,
}

#[derive(Clone, Debug, Default)]
pub struct DestStats {
    pub id: u64,
    /// Tiempo desde que el mensaje más antiguo de la escritura entró en cola.
    pub delivery_age_ms: u64,
    pub state: Option<DestState>,
    pub kbps: u32,
    pub dropped_frames: u64,
    /// Fotogramas de vídeo que llegaron a este destino (enviados + descartados).
    pub total_frames: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Levels {
    pub mic: (f32, f32),
    pub system: (f32, f32),
    pub master: (f32, f32),
    pub mic_live: bool,
    pub system_live: bool,
    /// El micrófono llega recortado del dispositivo (ver `AudioInput::clipping`).
    pub mic_clipping: bool,
    /// Los canales de aplicación, en el orden de los ajustes.
    pub apps: Vec<super::app_audio::AppLevel>,
    /// La mezcla de la grabación; None si no se graba.
    pub record: Option<(f32, f32)>,
    /// Sonoridad de la mezcla del directo (LUFS, últimos 3 s).
    pub loudness: Option<f32>,
}

/// Bitrate de vídeo de un lienzo en marcha: el configurado y el que usa ahora
/// (menor si el bitrate dinámico lo ha bajado por congestión).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanvasBitrate {
    pub canvas: Canvas,
    pub current: u32,
    pub target: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub render_fps: f32,
    /// Primera pista del lienzo principal, o del vertical si es el único.
    /// No se suman los FPS de varias calidades o destinos.
    pub encoded_fps: Option<f32>,
    /// Paquetes de audio o vídeo perdidos en la cola de la grabación.
    pub record_dropped: u64,
    pub streaming: bool,
    pub recording: bool,
    pub stream_secs: u64,
    pub record_secs: u64,
    pub frames_encoded: u64,
    pub frames_lagged: u64,
    /// Frames que el codificador no pudo procesar.
    pub frames_failed: u64,
    /// Frames que el codificador no llegó a procesar a tiempo (iba saturado).
    pub frames_dropped: u64,
    pub total_kbps: u32,
    pub dests: Vec<DestStats>,
    pub bitrates: Vec<CanvasBitrate>,
    pub record_bytes: u64,
    pub record_error: Option<String>,
    pub cpu_percent: f32,
    pub mem_mb: f32,
    pub gpu: GpuStats,
    /// Codificadores activos (uno por lienzo que emite o graba, más las
    /// calidades de Twitch Enhanced Broadcasting).
    pub encoders: Vec<EncoderStatus>,
    /// Twitch Enhanced Broadcasting en la emisión en curso.
    pub enhanced: Option<EnhancedState>,
    /// Clip (lienzo principal) y short (vertical), por índice de lienzo.
    pub clips: [ClipState; 2],
}

/// Si se puede guardar un clip de un lienzo.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ClipState {
    /// Sin directo, o el lienzo no lo emite ni está activo.
    #[default]
    Off,
    /// Abriendo su codificador o esperando el primer keyframe.
    Starting,
    Ready,
    /// No se pudo abrir su codificador (el motivo).
    Failed(String),
}

/// Búferes de clips pedidos por lienzo. `generation` cambia al quitarlos, para
/// que un arranque en segundo plano que llega tarde no los vuelva a poner.
#[derive(Default)]
struct ClipSlots {
    state: [ClipState; 2],
    generation: [u64; 2],
}

/// Estado de la imagen de una fuente antes de emitir.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameHealth {
    /// Todavía no ha llegado ningún frame (permiso denegado, dispositivo ocupado…).
    Missing,
    /// La imagen es negra.
    Black,
    Ok,
}

/// Se publica al cambiar los codificadores. El hilo de composición sólo lee
/// esta instantánea mientras se prepara otra sesión de VideoToolbox.
struct RenderSession {
    encoders: enhanced_session::CanvasEncoders,
    started: Instant,
    rate: Mutex<OutputRate>,
}

#[derive(Default)]
struct OutputRate {
    previous: Option<(Instant, u64)>,
    fps: Option<f32>,
}

impl OutputRate {
    fn sample(&mut self, now: Instant, count: u64) -> Option<f32> {
        if let Some((at, before)) = self.previous && count >= before {
            let dt = now.saturating_duration_since(at);
            // Las consultas extra de la interfaz no acortan la ventana.
            if dt < Duration::from_millis(750) {
                return self.fps;
            }
            self.fps = Some((count - before) as f32 / dt.as_secs_f32());
        } else {
            self.fps = None;
        }
        self.previous = Some((now, count));
        self.fps
    }
}

impl RenderSession {
    fn encoded_fps(&self) -> Option<f32> {
        let (encoder, _, _) = self.encoders.iter().flatten().find_map(|(tracks, _)| tracks.first())?;
        self.rate.lock().sample(Instant::now(), encoder.frames_encoded())
    }
}

#[cfg(test)]
#[test]
fn output_fps_counts_one_track_and_detects_a_stall() {
    let mut rate = OutputRate::default();
    let start = Instant::now();
    let mut at = |ms, frames| rate.sample(start + Duration::from_millis(ms), frames);
    assert_eq!(at(0, 120), None);
    assert_eq!(at(100, 121), None);
    assert_eq!(at(1000, 150), Some(30.0));
    assert_eq!(at(1001, 151), Some(30.0));
    assert_eq!(at(2000, 210), Some(60.0));
    assert_eq!(at(3000, 210), Some(0.0));
    assert_eq!(at(4000, 0), None);
}

#[cfg(windows)]
struct WindowCaptureTrace {
    at: Instant,
    streaming: bool,
    recording: bool,
    encoded: u64,
    lagged: u64,
    dropped: u64,
    windows: HashMap<u32, u64>,
}

struct Inner {
    /// Se desconecta cuando el hilo de composición termina (y ha soltado la GPU).
    #[cfg(not(target_os = "macos"))]
    compositor_done: crossbeam_channel::Receiver<()>,
    scene: Mutex<Arc<Scene>>,
    /// Modo estudio: la escena que se prepara en el preview mientras la salida
    /// sigue con `scene`. `None` (o la misma escena): el preview es la salida.
    staged: Mutex<Option<Arc<Scene>>>,
    scene_version: AtomicU64,
    video: Mutex<VideoSettings>,
    /// Tamaño del lienzo vertical (`None`: desactivado).
    vertical: Mutex<Option<(u32, u32)>>,
    transition: Mutex<TransitionSettings>,
    active_transition: Mutex<Option<Transition>>,
    /// Lienzos que muestra el preview (por índice de lienzo).
    preview_canvases: Mutex<[bool; 2]>,
    /// Alguien usa los frames (preview visible, emisión o grabación).
    consuming: Arc<AtomicBool>,
    captures: Mutex<HashMap<CaptureKey, CaptureEntry>>,
    /// Diagnóstico de capturas de ventana durante una emisión o grabación.
    #[cfg(windows)]
    capture_trace: Mutex<Option<WindowCaptureTrace>>,
    #[cfg(windows)]
    trace_audio_pending: AtomicBool,
    /// Pantallas, ventanas y cámaras visibles en las demás escenas. En directo
    /// (o grabando) siguen abiertas: al cambiar de escena ya tienen imagen.
    standby: Mutex<Vec<CaptureKey>>,
    capture_slots: Mutex<Arc<CaptureSlots>>,
    audio_sessions: Mutex<AudioSessions>,
    /// Último intento de reabrir el audio del sistema (ver `check_system_audio`).
    system_audio_retry: Mutex<Option<Instant>>,
    /// Último preview de cada lienzo.
    preview: Mutex<[Option<PixelBuffer>; 2]>,
    /// Modo estudio: lo que sale en directo, mientras el preview enseña la
    /// escena preparada. `None` fuera del modo estudio.
    program_preview: Mutex<[Option<PixelBuffer>; 2]>,
    /// Tamaño en pantalla del preview de cada lienzo.
    preview_size: Mutex<[(u32, u32); 2]>,
    /// Mensaje del chat que muestran las fuentes «Chat individual».
    chat_highlight: Mutex<Option<Arc<crate::config::ChatHighlight>>>,
    /// Alerta que muestran las fuentes «Alertas de Twitch».
    twitch_alert: Mutex<Option<Arc<crate::config::TwitchAlert>>>,
    /// Últimos mensajes, para las fuentes «Chat».
    chat_messages: Mutex<Arc<Vec<crate::config::ChatMessage>>>,
    /// Última vez (ns) que la UI pintó el preview; si deja de pintarse (ventana
    /// oculta, pantalla bloqueada) el motor deja de renderizarlo.
    preview_seen_ns: AtomicU64,
    /// Modo juego con la ventana en segundo plano: el preview va a 15 fps.
    background_preview: AtomicBool,
    preview_tx: async_channel::Sender<()>,
    native_sizes: Mutex<HashMap<u64, (f32, f32)>>,
    /// Dónde está el mensaje del chat en cada lienzo (ver `Compositor::chat_rect`).
    chat_rects: Mutex<[Option<(f32, f32, f32, f32)>; 2]>,
    mixer: Arc<Mixer>,
    /// Canales de aplicación del mezclador (ver `app_audio`).
    app_audio: super::app_audio::AppChannels,
    /// Serializa la creación y precalentamiento de codificadores fuera de `session.lock()`
    /// para que `Engine::stats()` en la UI nunca espere a VideoToolbox.
    pipeline_init: Mutex<()>,
    session: Mutex<Option<Session>>,
    render_session: Mutex<Option<Arc<RenderSession>>>,
    /// Hubs que reciben la mezcla de la grabación (grabador y búfer de clips).
    /// Aparte de `Inner`: lo guarda el sink del mezclador, que vive en `Inner`.
    record_routes: Arc<Mutex<RecordRoutes>>,
    audio_close: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Pistas separadas de la mezcla de la grabación en marcha (`None`: parada).
    record_audio: Mutex<Option<Vec<u8>>>,
    /// Su bitrate, para rehacerla al parar el directo o la grabación (sin `Config`).
    record_audio_kbps: AtomicU32,
    /// Clips y shorts. Cerrojo después del de `session` si se toman los dos.
    clips: Mutex<ClipSlots>,
    /// Se pulsó «Short» en este directo: el búfer vertical corre (ver `shorts_mode`).
    shorts_requested: AtomicBool,
    output_workers: OutputWorkers,
    stream_started: Mutex<Option<Instant>>,
    /// Lo que se aprende de la subida en el directo en curso.
    link: Mutex<link::LinkMeter>,
    record_started: Mutex<Option<Instant>>,
    last_record_path: Mutex<Option<PathBuf>>,
    last_record_error: Mutex<Arc<Mutex<Option<String>>>>,
    /// La grabación pidió HEVC y se abrió en H.264 (ver `record_kinds`).
    record_fell_back: AtomicBool,
    /// La grabación usa el vídeo del directo (ver `share_stream_encoder`).
    record_shared: AtomicBool,
    render_fps_x100: AtomicU32,
    frames_lagged: AtomicU64,
    running: AtomicBool,
    cpu: Mutex<CpuSampler>,
    gpu: Mutex<GpuSampler>,
    /// Con qué compone el compositor (lo actualiza su hilo).
    renderer: Mutex<Renderer>,
    enhanced: enhanced_session::Shared,
}

#[derive(Default)]
struct AudioSessions {
    mic: Option<(Option<String>, Arc<dyn Any + Send + Sync>)>,
    system: Option<Arc<dyn Any + Send + Sync>>,
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct RecordRoutes {
    hubs: Vec<Weak<Hub>>,
    tail: Option<super::recorder::AudioTail>,
}

/// ¿Se ve la fuente en algún lienzo activo?
/// ¿Toca refrescar el preview en este tick? Con el modo ahorro, en directo,
/// como mucho 30 veces por segundo (sin emitir, el lienzo ya va a 30).
/// Fuentes que el compositor pinta él mismo (y guarda en imágenes).
fn rasterized(kind: &SourceKind) -> bool {
    matches!(kind, SourceKind::Image { .. } | SourceKind::Text { .. }
        | SourceKind::Chat(_) | SourceKind::ChatFeed(_) | SourceKind::Countdown(_)
        | SourceKind::TwitchAlerts(_))
}

#[cfg(test)]
fn preview_due(live: bool, eco: bool, fps: u32, frame_index: u64) -> bool {
    preview_due_in(live, eco, false, fps, frame_index)
}

/// ¿Se reduce en la gráfica la salida más pequeña que el lienzo? Sí, salvo
/// con `MIDULIVE_GPU_SCALE=0`.
#[cfg(not(target_os = "macos"))]
fn gpu_scale_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("MIDULIVE_GPU_SCALE").is_none_or(|v| v != "0"))
}

/// Ritmo del preview en directo: a 30 fps en el modo ahorro y a 15 con la
/// ventana en segundo plano en modo juego (`background`).
#[cfg(test)]
fn preview_due_in(live: bool, eco: bool, background: bool, fps: u32, frame_index: u64) -> bool {
    preview_tick(live, eco, background, false, fps, frame_index)
}

#[test]
fn pressure_only_limits_background_game_preview() {
    let count = |live, background| (0..60).filter(|i| preview_tick(live, false, background, true, 60, *i)).count();
    assert_eq!(count(true, true), 5);
    assert_eq!(count(true, false), 60);
    assert_eq!(count(false, true), 60);
}

fn preview_tick(live: bool, eco: bool, background: bool, pressure: bool, fps: u32, frame_index: u64) -> bool {
    let cap = match (live, background, eco) {
        (true, true, _) if pressure => 5,
        (true, true, _) => 15,
        (true, false, true) => 30,
        _ => return true,
    };
    frame_index.is_multiple_of(u64::from(fps.div_ceil(cap).max(1)))
}

/// Sólo afecta a las descargas de la ventana compartida, no a la salida ni
/// a la edición en primer plano. La ruta común conserva su propio reloj.
#[cfg(windows)]
fn preview_saving(setting: Option<bool>, pressure: bool) -> bool {
    setting.unwrap_or(pressure)
}

#[cfg(windows)]
fn direct_preview_due(due: bool, background: bool, saving: bool, pressure: bool, fps: u32, frame_index: u64) -> bool {
    if !saving || !background {
        return due;
    }
    // Bajo presión basta el mismo pulso de respaldo que con la previa
    // oculta. Cada petición supone conversión, descarga y composición.
    let cap = if pressure { 1 } else { 5 };
    frame_index.is_multiple_of(u64::from(fps.div_ceil(cap).max(1)))
}

#[cfg(all(test, windows))]
#[test]
fn direct_preview_budget_only_affects_background_downloads() {
    assert!(!preview_saving(None, false));
    assert!(preview_saving(None, true));
    assert!(!preview_saving(Some(false), true));
    assert!(preview_saving(Some(true), false));
    for fps in [30, 60] {
        let count = |pressure| (0..u64::from(fps)).filter(|i| direct_preview_due(true, true, true, pressure, fps, *i)).count();
        assert_eq!(count(false), 5);
        assert_eq!(count(true), 1);
    }
    for due in [true, false] {
        assert_eq!(direct_preview_due(due, false, true, true, 60, 1), due);
        assert_eq!(direct_preview_due(due, true, false, true, 60, 1), due);
    }
}

#[cfg(test)]
#[test]
fn the_live_preview_is_capped_at_30_fps_in_eco_mode() {
    let shown = |live, eco, fps| (0..fps as u64).filter(|i| preview_due(live, eco, fps, *i)).count();
    assert_eq!(shown(true, true, 60), 30);
    assert_eq!(shown(true, true, 30), 30);
    assert_eq!(shown(true, false, 60), 60, "sin modo ahorro, a la par que el lienzo");
    assert_eq!(shown(false, true, 60), 60, "sin emitir lo limita el propio bucle");
}

/// Modo juego: en directo y sin mirar Streamlet (estás en el juego), la
/// vista previa baja a 15 fps y deja la gráfica al juego. Al volver a la
/// ventana, a su ritmo normal.
#[cfg(test)]
#[test]
fn the_preview_slows_down_while_you_play() {
    let shown = |live, background, fps| (0..fps as u64).filter(|i| preview_due_in(live, false, background, fps, *i)).count();
    assert_eq!(shown(true, true, 60), 15);
    assert_eq!(shown(true, true, 30), 15);
    assert_eq!(shown(true, false, 60), 60);
    assert_eq!(shown(false, true, 60), 60, "sin emitir no hace falta");
}

fn shown(source: &Source, vertical: bool) -> bool {
    source.visible || (vertical && source.layout(Canvas::Vertical).visible)
}

/// Capturas que conviene tener abiertas en directo aunque no se vean: las que
/// tardan en dar su primera imagen (abrir una pantalla o una cámara lleva de
/// 0,2 a 1 s, más que una transición). Los vídeos y las páginas no: sonarían o
/// gastarían CPU sin verse.
fn standby_captures(scenes: &[Scene], vertical: bool) -> Vec<CaptureKey> {
    let mut keys = Vec::new();
    for source in scenes.iter().flat_map(|s| &s.sources).filter(|s| shown(s, vertical)) {
        let warm = matches!(source.kind, SourceKind::Display { .. } | SourceKind::Window { .. } | SourceKind::Camera { .. });
        if let Some(key) = CaptureKey::for_source(&source.kind).filter(|k| warm && !keys.contains(k)) {
            keys.push(key);
        }
    }
    keys
}

impl Inner {
    /// Llamar con el cerrojo de sesión tomado para publicar los cambios en orden.
    fn publish_encoders(&self, session: Option<&Session>) {
        self.record_routes.lock().hubs = session
            .map(|s| s.pipelines.iter().chain(std::iter::once(&s.recording)).flatten().map(|p| Arc::downgrade(&p.hub)).collect())
            .unwrap_or_default();
        let next = session.filter(|s| !s.is_empty()).map(|s| Arc::new(RenderSession {
            encoders: s.canvas_encoders(),
            started: s.started,
            rate: Mutex::default(),
        }));
        let previous = std::mem::replace(&mut *self.render_session.lock(), next);
        // El último Arc puede drenar VideoToolbox al soltarse, fuera del cerrojo de render.
        drop(previous);
    }

    /// Vuelve a abrir la captura `key` conservando su hueco de frames: la fuente
    /// sigue mostrando la última imagen hasta que llegue la primera nueva. La
    /// anterior se cierra antes (en otro hilo: cerrarla bloquea un rato), por si
    /// el dispositivo no admite dos sesiones a la vez.
    fn reopen_capture(self: &Arc<Self>, key: &CaptureKey) {
        let old = {
            let mut captures = self.captures.lock();
            let Some(entry) = captures.get_mut(key) else { return };
            std::mem::replace(&mut entry._session, Arc::new(Reopening))
        };
        let inner = Arc::downgrade(self);
        let key = key.clone();
        platform::process::spawn_detached("midulive-reopen", move || {
            drop(old);
            let Some(inner) = inner.upgrade() else { return };
            let video = inner.video.lock().clone();
            let mut captures = inner.captures.lock();
            // Si entretanto la escena dejó de necesitarla (o se volvió a crear), nada que hacer.
            let Some(entry) = captures.get_mut(&key) else { return };
            if entry._session.downcast_ref::<Reopening>().is_none() {
                return;
            }
            entry._session = super::start_capture(&key, entry.slot.clone(), &video, entry.video.clone(), &inner.consuming, &entry.shown);
        });
    }

    /// Si alguien usa los frames (preview pintándose o en directo). Al cambiar,
    /// las capturas a la vista se despiertan o pasan a una imagen por segundo.
    fn set_consuming(&self, consuming: bool) {
        if self.consuming.swap(consuming, Ordering::Relaxed) == consuming {
            return;
        }
        for entry in self.captures.lock().values() {
            entry.shown.store(consuming && entry.in_scene, Ordering::Relaxed);
        }
    }

    #[cfg(windows)]
    fn switch_window_capture(&self, previous: Option<u32>, next: Option<u32>, video: &VideoSettings) {
        let mut captures = self.captures.lock();
        if let Some(id) = previous.filter(|id| Some(*id) != next) {
            let key = CaptureKey::Window(id);
            if let Some(entry) = captures.get_mut(&key)
                && entry._session.is::<SharedWindow>()
            {
                // En Windows start_capture abre WGC en un hilo normal.
                entry._session = super::start_capture(&key, entry.slot.clone(), video, None, &self.consuming, &entry.shown);
                log::info!("Ventana {id}: se reabre la captura común");
            }
        }
        if let Some(id) = next
            && let Some(entry) = captures.get_mut(&CaptureKey::Window(id))
            && !entry._session.is::<SharedWindow>()
        {
            let old = std::mem::replace(&mut entry._session, Arc::new(SharedWindow));
            drop(captures);
            platform::process::spawn_detached("midulive-close-capture", move || {
                drop(old);
                log::info!("Ventana {id}: captura compartida por NVENC y la vista previa");
            });
        }
    }

    /// Arranca las capturas que necesitan la escena (y la saliente, durante una
    /// transición) y suelta las demás. Lo mismo con la segmentación de personas.
    fn sync_captures(&self) {
        let scene = self.scene.lock().clone();
        let from = self.active_transition.lock().as_ref().map(|t| t.from.clone());
        let staged = self.staged.lock().clone();
        let video = self.video.lock().clone();
        let vertical = self.vertical.lock().is_some();
        let sources: Vec<&Source> = scene
            .sources
            .iter()
            .chain(from.iter().flat_map(|s| s.sources.iter()))
            .chain(staged.iter().flat_map(|s| s.sources.iter()))
            .filter(|s| shown(s, vertical))
            .collect();
        let mut needed: Vec<CaptureKey> = sources.iter().filter_map(|s| CaptureKey::for_source(&s.kind)).collect();
        let in_scene = needed.clone();
        if self.stream_started.lock().is_some() || self.record_started.lock().is_some() {
            for key in self.standby.lock().iter() {
                if !needed.contains(key) {
                    needed.push(key.clone());
                }
            }
        }
        // Captura → calidad del recorte (rápida sólo si todas sus fuentes la piden).
        let mut segmented: HashMap<CaptureKey, bool> = HashMap::new();
        for source in sources.iter().filter(|s| s.effects.remove_background && s.kind.supports_background_removal()) {
            if let Some(key) = CaptureKey::for_source(&source.kind) {
                let fast = segmented.entry(key).or_insert(true);
                *fast &= source.effects.fast_cutout;
            }
        }
        let mut captures = self.captures.lock();
        let unused: Vec<CaptureKey> = captures.keys().filter(|key| !needed.contains(key)).cloned().collect();
        let removed: Vec<CaptureEntry> = unused.iter().filter_map(|key| captures.remove(key)).collect();
        if !removed.is_empty() {
            // Cerrar una cámara o una captura puede tardar: nunca en el hilo de
            // composición (al acabar una transición) ni en el de la interfaz.
            platform::process::spawn_detached("midulive-close-capture", move || drop(removed));
        }
        for key in needed {
            if captures.contains_key(&key) {
                continue;
            }
            let slot = Arc::new(FrameSlot::default());
            let control = matches!(key, CaptureKey::Video(_)).then(|| {
                let control = Arc::new(VideoControl::default());
                self.mixer.add_input(&control.audio);
                control
            });
            let shown = Arc::new(AtomicBool::new(false));
            let session = super::start_capture(&key, slot.clone(), &video, control.clone(), &self.consuming, &shown);
            captures.insert(key, CaptureEntry { slot, video: control, segmenter: None, in_scene: false, shown, _session: session });
        }
        let consuming = self.consuming.load(Ordering::Relaxed);
        for (key, entry) in captures.iter_mut() {
            entry.in_scene = in_scene.contains(key);
            entry.shown.store(consuming && entry.in_scene, Ordering::Relaxed);
        }
        for (key, entry) in captures.iter_mut() {
            let wanted = segmented.get(key).copied();
            if entry.segmenter.as_ref().map(|s| s.fast) != wanted {
                entry.segmenter = wanted.map(|fast| Segmenter::start(entry.slot.clone(), fast, self.consuming.clone()));
            }
        }
        // Varias fuentes pueden compartir un vídeo: suena si alguna no está
        // silenciada y se repite si alguna lo pide.
        for (key, entry) in captures.iter() {
            let (CaptureKey::Video(path), Some(control)) = (key, &entry.video) else { continue };
            let (mut muted, mut looping) = (true, false);
            for source in &sources {
                if let SourceKind::Video { path: p, looping: l, muted: m } = &source.kind
                    && p == path
                {
                    muted &= *m;
                    looping |= *l;
                }
            }
            control.audio.set_muted(muted);
            control.looping.store(looping, Ordering::Relaxed);
        }
        // El render lee una instantánea inmutable, incluso mientras se abre una captura nueva.
        *self.capture_slots.lock() = Arc::new(captures.iter().map(|(key, entry)| {
            (key.clone(), CaptureSlot { raw: entry.slot.clone(), mask: entry.segmenter.as_ref().map(|s| s.output.clone()) })
        }).collect());
    }

    /// Progreso de la transición en curso. Si acaba de terminar, la quita y
    /// devuelve `ended = true`.
    fn transition_progress(&self) -> (Option<(Arc<Scene>, f32, TransitionKind)>, bool) {
        let mut active = self.active_transition.lock();
        let Some(transition) = active.as_ref() else { return (None, false) };
        let t = transition.start.elapsed().as_secs_f32() / transition.duration.as_secs_f32().max(0.001);
        if t >= 1.0 {
            *active = None;
            return (None, true);
        }
        (Some((transition.from.clone(), t, transition.kind)), false)
    }
}

impl Engine {
    /// Crea el motor y arranca el hilo de composición. Devuelve también el canal
    /// que avisa a la UI de que hay un frame de preview nuevo.
    pub fn new(config: &Config) -> (Self, async_channel::Receiver<()>) {
        // Antes de abrir ninguna captura: la primera ya sale sin los avisos.
        super::devices::set_hide_notifications(config.hide_notifications);
        let (preview_tx, preview_rx) = async_channel::bounded(1);
        let vertical = config.vertical.enabled.then_some((config.vertical.width, config.vertical.height));
        let (compositor_alive, compositor_done) = crossbeam_channel::bounded::<()>(0);
        #[cfg(target_os = "macos")]
        drop(compositor_done);
        let mixer = Mixer::start();
        let app_audio = super::app_audio::AppChannels::start(&mixer);
        let inner = Arc::new(Inner {
            #[cfg(not(target_os = "macos"))]
            compositor_done,
            scene: Mutex::new(Arc::new(config.active_scene().clone())),
            staged: Mutex::new(None),
            scene_version: AtomicU64::new(1),
            video: Mutex::new(config.video.clone()),
            vertical: Mutex::new(vertical),
            transition: Mutex::new(config.transition),
            active_transition: Mutex::new(None),
            preview_canvases: Mutex::new([true, false]),
            consuming: Arc::new(AtomicBool::new(true)),
            captures: Mutex::new(HashMap::new()),
            #[cfg(windows)]
            capture_trace: Mutex::new(None),
            #[cfg(windows)]
            trace_audio_pending: AtomicBool::new(false),
            standby: Mutex::new(standby_captures(&config.scenes, vertical.is_some())),
            capture_slots: Mutex::default(),
            audio_sessions: Mutex::new(AudioSessions::default()),
            system_audio_retry: Mutex::new(None),
            preview: Mutex::new([None, None]),
            program_preview: Mutex::new([None, None]),
            preview_size: Mutex::new([(960, 540), (540, 960)]),
            chat_highlight: Mutex::new(None),
            twitch_alert: Mutex::new(None),
            chat_messages: Mutex::default(),
            preview_seen_ns: AtomicU64::new(super::sys::now_ns()),
            background_preview: AtomicBool::new(false),
            preview_tx,
            native_sizes: Mutex::new(HashMap::new()),
            chat_rects: Mutex::default(),
            mixer,
            app_audio,
            pipeline_init: Mutex::new(()),
            session: Mutex::new(None),
            render_session: Mutex::new(None),
            record_routes: Arc::default(),
            audio_close: Mutex::default(),
            record_audio: Mutex::new(None),
            record_audio_kbps: AtomicU32::new(160),
            clips: Mutex::default(),
            shorts_requested: AtomicBool::new(false),
            output_workers: OutputWorkers::default(),
            stream_started: Mutex::new(None),
            link: Mutex::default(),
            record_started: Mutex::new(None),
            last_record_path: Mutex::new(None),
            last_record_error: Default::default(),
            record_fell_back: AtomicBool::new(false),
            record_shared: AtomicBool::new(false),
            render_fps_x100: AtomicU32::new(0),
            frames_lagged: AtomicU64::new(0),
            running: AtomicBool::new(true),
            cpu: Mutex::new(CpuSampler::default()),
            gpu: Mutex::new(GpuSampler::default()),
            renderer: Mutex::new(Renderer::Pending),
            enhanced: enhanced_session::Shared::default(),
        });
        // VideoToolbox puede tardar en aplicar un bitrate. El compositor sólo
        // avisa al hilo de control y nunca espera a que termine ese ajuste.
        let (adapt_tx, adapt_rx) = crossbeam_channel::bounded(1);
        let weak = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("midulive-bitrate".into())
            .spawn(move || {
                let mut next_revive = Instant::now();
                while adapt_rx.recv().is_ok() {
                    let Some(inner) = weak.upgrade() else { break };
                    let now = Instant::now();
                    adapt_bitrate(&inner, now);
                    if now >= next_revive {
                        next_revive = now + Duration::from_secs(1);
                        Engine { inner }.revive_enhanced();
                    }
                }
            })
            .expect("spawn bitrate thread");
        let weak = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("midulive-compositor".into())
            .spawn(move || {
                // Se suelta al final, después de los compositores (ver `Inner::drop`).
                let _alive = compositor_alive;
                compositor_loop(weak, adapt_tx)
            })
            .expect("spawn compositor thread");
        let engine = Self { inner };
        engine.inner.sync_captures();
        engine.apply_audio(&config.audio);
        (engine, preview_rx)
    }

    pub fn mixer(&self) -> &Arc<Mixer> {
        &self.inner.mixer
    }

    // ----- escena y captura -----

    /// Últimos mensajes del chat, en orden, para las fuentes «Chat».
    pub fn set_chat_messages(&self, messages: Vec<crate::config::ChatMessage>) {
        *self.inner.chat_messages.lock() = Arc::new(messages);
    }

    #[cfg(test)]
    pub fn chat_messages(&self) -> Arc<Vec<crate::config::ChatMessage>> {
        self.inner.chat_messages.lock().clone()
    }

    /// Muestra (o quita) un mensaje del chat en las fuentes «Chat individual».
    pub fn set_chat_highlight(&self, chat: Option<crate::config::ChatHighlight>) {
        *self.inner.chat_highlight.lock() = chat.map(Arc::new);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
    }

    /// Muestra (o quita) una alerta en las fuentes «Alertas de Twitch»: sólo la
    /// reciben los codificadores de Twitch (y el preview).
    pub fn set_twitch_alert(&self, alert: Option<crate::config::TwitchAlert>) {
        *self.inner.twitch_alert.lock() = alert.map(Arc::new);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
    }

    /// Cambia la escena. Si es otra escena (no una edición de la misma), el
    /// cambio se hace con la transición configurada.
    pub fn set_scene(&self, scene: &Scene) {
        let next = Arc::new(scene.clone());
        {
            let mut current = self.inner.scene.lock();
            if current.id != next.id {
                let settings = *self.inner.transition.lock();
                let duration = settings.duration();
                *self.inner.active_transition.lock() = (!duration.is_zero()).then(|| Transition {
                    from: current.clone(),
                    start: Instant::now(),
                    duration,
                    kind: settings.kind,
                });
            }
            *current = next;
        }
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        self.inner.sync_captures();
    }

    /// La escena que sale en directo (el programa).
    pub fn program_scene(&self) -> u64 {
        self.inner.scene.lock().id
    }

    /// Modo estudio: la escena que se ve en el preview (y se edita) sin salir
    /// en directo; `None` vuelve a enseñar la salida. Se pasa al programa con
    /// `set_scene`.
    pub fn set_preview_scene(&self, scene: Option<&Scene>) {
        {
            let mut staged = self.inner.staged.lock();
            if scene.is_none() && staged.is_none() {
                return;
            }
            *staged = scene.map(|s| Arc::new(s.clone()));
        }
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        self.inner.sync_captures();
    }

    /// Todas las escenas. En directo, sus pantallas, ventanas y cámaras siguen
    /// abiertas (ver `standby_captures`); se aplica en el siguiente `set_scene`.
    pub fn set_scenes(&self, scenes: &[Scene]) {
        let vertical = self.inner.vertical.lock().is_some();
        *self.inner.standby.lock() = standby_captures(scenes, vertical);
    }

    /// Un arrastre sólo cambia la geometría. Los lectores conservan su escena
    /// y varios movimientos entre dos fotogramas pueden editar la misma copia.
    pub fn set_source_geometry(&self, id: u64, canvas: Canvas, rect: crate::config::Rect, crop: crate::config::Crop) {
        // En modo estudio se edita la escena preparada.
        if let Some(staged) = self.inner.staged.lock().as_mut() {
            if let Some(source) = Arc::make_mut(staged).sources.iter_mut().find(|s| s.id == id) {
                source.set_geometry(canvas, rect, crop);
            }
            return;
        }
        let mut scene = self.inner.scene.lock();
        if let Some(source) = Arc::make_mut(&mut scene).sources.iter_mut().find(|s| s.id == id) {
            source.set_geometry(canvas, rect, crop);
        }
    }

    /// Oculta (o deja de ocultar) los avisos de macOS en las capturas de pantalla
    /// y del audio del sistema. Las que están en marcha se reabren al momento.
    pub fn set_hide_notifications(&self, on: bool) {
        super::devices::set_hide_notifications(on);
    }

    pub fn set_transition(&self, transition: TransitionSettings) {
        *self.inner.transition.lock() = transition;
    }

    /// ¿Hay una transición en curso? (Para pruebas e interfaz.)
    pub fn in_transition(&self) -> bool {
        self.inner.active_transition.lock().is_some()
    }

    /// Cambia resolución/fps. Se ignora el tamaño mientras hay una sesión activa.
    pub fn set_video(&self, video: &VideoSettings) {
        let live = self.inner.session.lock().is_some() || self.is_streaming() || self.is_recording();
        let mut current = self.inner.video.lock();
        let mut next = video.clone();
        if live {
            next.width = current.width;
            next.height = current.height;
            next.fps = current.fps;
        }
        // La cámara se reabre con otro alto (modo «equipo modesto») sólo
        // fuera de directo: en directo se vería un corte.
        let restart_captures = (current.width, current.height, current.fps) != (next.width, next.height, next.fps)
            || (!live && current.camera_height() != next.camera_height());
        *current = next;
        drop(current);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        if restart_captures {
            let old: Vec<_> = self.inner.captures.lock().drain().map(|(_, v)| v).collect();
            if !old.is_empty() {
                platform::process::spawn_detached("midulive-close-capture", move || drop(old));
            }
            self.inner.sync_captures();
        }
    }

    /// Activa (con su tamaño) o desactiva el lienzo vertical. Mientras se emite
    /// en vertical, el tamaño no cambia.
    pub fn set_vertical(&self, size: Option<(u32, u32)>) {
        let vertical_live = self.inner.session.lock().as_ref().is_some_and(|s| {
            s.pipelines[1].is_some() || s.enhanced.as_ref().is_some_and(|e| e.uses_vertical())
        });
        if vertical_live {
            return;
        }
        let mut current = self.inner.vertical.lock();
        if *current != size {
            *current = size;
            drop(current);
            self.inner.scene_version.fetch_add(1, Ordering::Release);
            self.inner.sync_captures();
        }
    }

    /// Lienzos que se ven en el preview (al menos uno; sin ninguno, el principal).
    pub fn set_preview_canvases(&self, canvases: &[Canvas]) {
        let mut wanted = [false; 2];
        for canvas in canvases {
            wanted[ix(*canvas)] = true;
        }
        if wanted == [false; 2] {
            wanted[ix(Canvas::Main)] = true;
        }
        let mut current = self.inner.preview_canvases.lock();
        *current = wanted;
    }

    /// Cierra y vuelve a abrir la captura de una fuente (recargar una página).
    pub fn restart_capture(&self, kind: &SourceKind) {
        if let Some(key) = CaptureKey::for_source(kind) {
            if let Some(removed) = self.inner.captures.lock().remove(&key) {
                platform::process::spawn_detached("midulive-close-capture", move || drop(removed));
            }
            self.inner.sync_captures();
        }
    }

    pub fn apply_audio(&self, audio: &AudioSettings) {
        let mixer = &self.inner.mixer;
        mixer.mic.set_volume(audio.mic_volume);
        mixer.mic.set_muted(audio.mic_muted);
        mixer.mic.set_voice_processing(audio.voice_processing);
        mixer.mic.set_delay(Duration::from_millis(audio.mic_delay_ms.into()));
        mixer.system.set_volume(audio.system_volume);
        mixer.system.set_muted(audio.system_muted);
        mixer.mic.set_routes(audio.mic_routes.stream, audio.mic_routes.record);
        mixer.mic.set_channel(super::audio::CHANNEL_MIC);
        mixer.system.set_routes(audio.system_routes.stream, audio.system_routes.record);
        mixer.system.set_channel(super::audio::CHANNEL_SYSTEM);
        let mut sessions = self.inner.audio_sessions.lock();
        // Micrófono
        let want_mic = audio.mic_enabled.then(|| audio.mic_device.clone());
        let have_mic = sessions.mic.as_ref().map(|(device, _)| device.clone());
        if want_mic != have_mic {
            if let Some((_, old)) = sessions.mic.take() {
                platform::process::spawn_detached("midulive-close-capture", move || drop(old));
            }
            mixer.mic.clear();
            if let Some(device) = want_mic
                && let Some(session) = super::start_mic(device.as_deref(), mixer.mic.clone())
            {
                sessions.mic = Some((device, session));
            }
        }
        // Audio del sistema: la mezcla de la salida, salvo que lo armen los
        // canales de app para no oír esas apps dos veces.
        self.inner.app_audio.apply(audio);
        let system_mix = audio.system_enabled && !super::app_audio::owns_system(audio);
        if system_mix != sessions.system.is_some() {
            if let Some(old) = sessions.system.take() {
                platform::process::spawn_detached("midulive-close-capture", move || drop(old));
            }
            mixer.system.clear();
            if system_mix {
                sessions.system = super::start_system_audio(mixer.system.clone());
            }
        }
    }

    /// Reabre el micrófono y las cámaras cuando su dispositivo deja de ser el
    /// adecuado o deja de funcionar (ver `AvCapture::needs_restart`): sigue al
    /// micro elegido cuando se enchufa, vuelve al predeterminado si se
    /// desenchufa y recupera una cámara que se desconecta, se para o se cuelga.
    /// En directo no cambia al nuevo predeterminado del sistema mientras el
    /// abierto funcione. Las consultas a CoreAudio/AVFoundation se hacen fuera
    /// de los cerrojos del motor para no frenar el compositor ni la interfaz.
    pub fn check_audio_devices(&self) {
        #[cfg(windows)]
        self.trace_window_captures();
        use super::devices::AvCapture;
        let follow_default = !(self.is_streaming() || self.is_recording());
        let mixer = &self.inner.mixer;
        let mic_snapshot = self.inner.audio_sessions.lock().mic.clone();
        if let Some((device, session)) = mic_snapshot
            && session.downcast_ref::<AvCapture>().is_some_and(|c| c.needs_restart(follow_default))
        {
            let mut sessions = self.inner.audio_sessions.lock();
            if sessions.mic.as_ref().is_some_and(|(_, cur)| Arc::ptr_eq(cur, &session)) {
                log::info!("Reabriendo el micrófono ({})", device.as_deref().unwrap_or("predeterminado del sistema"));
                let old = sessions.mic.take();
                mixer.mic.clear();
                if let Some(fresh) = super::start_mic(device.as_deref(), mixer.mic.clone()) {
                    sessions.mic = Some((device, fresh));
                }
                drop(sessions);
                if let Some((_, old)) = old {
                    platform::process::spawn_detached("midulive-close-capture", move || drop(old));
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        self.check_system_audio();
        let cameras: Vec<(CaptureKey, Arc<dyn Any + Send + Sync>)> = self
            .inner
            .captures
            .lock()
            .iter()
            .filter(|(key, _)| matches!(key, CaptureKey::Camera(_)))
            .map(|(key, entry)| (key.clone(), entry._session.clone()))
            .collect();
        for (key, session) in cameras {
            if session.downcast_ref::<AvCapture>().is_some_and(|c| c.is_camera() && c.needs_restart(follow_default)) {
                log::info!("Reabriendo la cámara ({key:?})");
                self.inner.reopen_capture(&key);
            }
        }
    }

    /// Separa una captura que no entrega imágenes de un compositor o codificador
    /// que no avanza. Una ventana quieta también puede entregar cero imágenes:
    /// esta cifra es diagnóstico, no motivo para reiniciar su captura.
    #[cfg(windows)]
    fn trace_window_captures(&self) {
        let streaming = self.is_streaming();
        let recording = self.is_recording();
        if !streaming && !recording {
            *self.inner.capture_trace.lock() = None;
            self.inner.trace_audio_pending.store(false, Ordering::Relaxed);
            return;
        }
        let now = Instant::now();
        if self.inner.capture_trace.lock().as_ref().is_some_and(|t| {
            t.streaming == streaming && t.recording == recording && now.duration_since(t.at) < Duration::from_secs(10)
        }) {
            return;
        }
        let stats = self.stats();
        let gpu: Vec<_> = stats.gpu.devices.iter()
            .map(|d| (&d.pci, d.utilization, d.encoder, d.temperature, d.clock_mhz, d.thermal, d.power_w, d.process)).collect();
        let dests: Vec<_> = stats.dests.iter().map(|d| (d.id, d.kbps, d.dropped_frames)).collect();
        let private = platform::process::private_bytes().map(|bytes| bytes / 1_048_576);
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        // Los medidores consumen sus picos. Reutilizar su próxima lectura.
        self.inner.trace_audio_pending.store(true, Ordering::Relaxed);
        log::info!(
            "Recursos Windows CPU_total={:.2}% RAM_residente={:.1}MiB privada_MiB={private:?} GPU(id,3D,ENC,°C,MHz,térmica,W_totales,Streamlet)={gpu:?} presión={} salida_fps={:?} destinos(id,kbps,descartes)={dests:?}",
            stats.cpu_percent / threads as f32, stats.mem_mb, platform::gpu_monitor::under_pressure(),
            stats.encoded_fps
        );
        let current = WindowCaptureTrace {
            at: now,
            streaming,
            recording,
            encoded: stats.frames_encoded,
            lagged: stats.frames_lagged,
            dropped: stats.frames_dropped,
            windows: self.inner.captures.lock().iter().filter_map(|(key, entry)| {
                if let CaptureKey::Window(id) = key && entry.in_scene {
                    Some((*id, entry.slot.generation()))
                } else {
                    None
                }
            }).collect(),
        };
        let mut trace = self.inner.capture_trace.lock();
        if let Some(previous) = trace.as_ref().filter(|t| {
            t.streaming == streaming && t.recording == recording
                && now.saturating_duration_since(t.at) >= Duration::from_secs(10)
                && !current.windows.is_empty()
        }) {
            let elapsed = now.duration_since(previous.at).as_secs_f32();
            let deltas = current.windows.iter().filter_map(|(id, generation)| {
                let before = previous.windows.get(id)?;
                Some(format!("{id}:{}", generation.saturating_sub(*before)))
            }).collect::<Vec<_>>().join(",");
            log::info!(
                "Diagnóstico vídeo: directo={}, grabación={}, ventana para el compositor (id:imágenes en {:.1}s) [{}], codificadas {}, retrasos de composición {}, descartes del codificador {}, compositor {:.1} fps",
                streaming, recording, elapsed, deltas, current.encoded.saturating_sub(previous.encoded),
                current.lagged.saturating_sub(previous.lagged), current.dropped.saturating_sub(previous.dropped), stats.render_fps,
            );
        }
        *trace = Some(current);
    }

    /// El audio del sistema se cortó o no llegó a abrirse: se vuelve a abrir,
    /// como mucho cada `SYSTEM_AUDIO_RETRY` (sin salida de audio fallaría siempre).
    #[cfg(not(target_os = "macos"))]
    fn check_system_audio(&self) {
        const SYSTEM_AUDIO_RETRY: Duration = Duration::from_secs(5);
        let session = self.inner.audio_sessions.lock().system.clone();
        let Some(session) = session else { return };
        let broken = session.downcast_ref::<super::devices::ScreenCapture>().is_some_and(|c| c.system_audio_failed());
        if !broken {
            return;
        }
        {
            let mut last = self.inner.system_audio_retry.lock();
            if last.is_some_and(|at| at.elapsed() < SYSTEM_AUDIO_RETRY) {
                return;
            }
            *last = Some(Instant::now());
        }
        let mixer = &self.inner.mixer;
        let mut sessions = self.inner.audio_sessions.lock();
        if !sessions.system.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &session)) {
            return;
        }
        log::info!("Reabriendo el audio del sistema");
        let old = sessions.system.take();
        mixer.system.clear();
        sessions.system = super::start_system_audio(mixer.system.clone());
        drop(sessions);
        if let Some(old) = old {
            platform::process::spawn_detached("midulive-close-capture", move || drop(old));
        }
    }

    /// Cómo está la imagen de cada fuente con captura de `scene` que se ve
    /// (para avisar antes de emitir).
    pub fn frame_health(&self, scene: &Scene) -> Vec<(u64, FrameHealth)> {
        let vertical = self.inner.vertical.lock().is_some();
        let captures = self.inner.captures.lock();
        scene
            .sources
            .iter()
            .filter(|s| shown(s, vertical))
            .filter_map(|source| {
                let key = CaptureKey::for_source(&source.kind)?;
                let health = match captures.get(&key).and_then(|entry| entry.slot.get()) {
                    None => FrameHealth::Missing,
                    // Una página puede ser transparente a propósito.
                    Some(_) if matches!(source.kind, SourceKind::Browser(_)) => FrameHealth::Ok,
                    Some(frame) if super::sys::is_black(&frame) => FrameHealth::Black,
                    Some(_) => FrameHealth::Ok,
                };
                Some((source.id, health))
            })
            .collect()
    }

    // ----- preview -----

    pub fn preview_frame(&self, canvas: Canvas) -> Option<PixelBuffer> {
        self.inner.preview.lock()[ix(canvas)].clone()
    }

    /// Modo estudio: lo que sale en directo en `canvas` (el preview enseña la
    /// escena preparada). `None` fuera del modo estudio.
    pub fn program_frame(&self, canvas: Canvas) -> Option<PixelBuffer> {
        self.inner.program_preview.lock()[ix(canvas)].clone()
    }

    pub fn set_preview_size(&self, canvas: Canvas, width: u32, height: u32) {
        let size = (width.clamp(64, 3840), height.clamp(64, 3840));
        let mut current = self.inner.preview_size.lock();
        current[ix(canvas)] = size;
    }

    /// Modo juego: con la ventana de Streamlet en segundo plano, el preview
    /// en directo baja a 15 fps (el directo no cambia).
    pub fn set_background_preview(&self, on: bool) {
        self.inner.background_preview.store(on, Ordering::Relaxed);
    }

    /// La UI lo llama cada vez que dibuja el preview.
    pub fn preview_seen(&self) {
        self.inner.preview_seen_ns.store(super::sys::now_ns(), Ordering::Relaxed);
    }

    /// ¿Se está pintando el preview (ventana visible)?
    pub fn preview_visible(&self) -> bool {
        super::sys::now_ns().saturating_sub(self.inner.preview_seen_ns.load(Ordering::Relaxed)) < PREVIEW_STALE_NS
    }

    #[cfg(windows)]
    pub(crate) fn window_sample(&self, id: u32) -> Option<(bool, u64)> {
        let captures = self.inner.captures.lock();
        let entry = captures.get(&CaptureKey::Window(id))?;
        Some((entry._session.is::<SharedWindow>(), entry.slot.generation()))
    }

    /// Dónde está el mensaje del chat en un lienzo (x, y, ancho, alto), si se ve.
    pub fn chat_rect(&self, canvas: Canvas) -> Option<(f32, f32, f32, f32)> {
        self.inner.chat_rects.lock()[ix(canvas)]
    }

    pub fn native_size(&self, source_id: u64) -> Option<(f32, f32)> {
        self.inner.native_sizes.lock().get(&source_id).copied()
    }

    // ----- sesión -----

    /// La sesión de codificación (audio incluido), creándola si hace falta.
    fn ensure_session<'a>(&self, guard: &'a mut Option<Session>, config: &Config) -> Result<&'a mut Session> {
        if guard.is_none() {
            // Un reloj nuevo no debe reutilizar el AAC de la sesión anterior.
            self.wait_audio_close();
            let audio = Arc::new(AudioFanout::default());
            let sink = audio.clone();
            let started = self.inner.mixer.start_encoding(config.output.audio_bitrate_kbps, Box::new(move |pkt| sink.push(pkt)))?;
            *guard = Some(Session { pipelines: [None, None], recording: None, enhanced: None, audio, started });
        }
        Ok(guard.as_mut().expect("sesión creada"))
    }

    /// Codifica el audio también a la frecuencia que pide cada destino (ver
    /// `Platform::audio_rate`). Necesita la sesión ya creada.
    fn ensure_audio_rates(&self, destinations: &[Destination], config: &Config) -> Result<()> {
        for rate in destinations.iter().map(|d| d.platform.audio_rate()).filter(|r| *r != SAMPLE_RATE) {
            let Some(audio) = self.inner.session.lock().as_ref().map(|s| s.audio.clone()) else { return Ok(()) };
            self.inner.mixer.add_rate(rate, config.output.audio_bitrate_kbps, Box::new(move |pkt| audio.push(pkt)))?;
        }
        Ok(())
    }

    /// Codificador y reparto del lienzo `canvas`, creándolos si hace falta.
    /// El codificador se abre y precalienta fuera de `session.lock()` para no
    /// bloquear las consultas de estadísticas desde la interfaz.
    fn ensure_pipeline(&self, canvas: Canvas, config: &Config) -> Result<Arc<Hub>> {
        let _init = self.inner.pipeline_init.lock();
        {
            let guard = self.inner.session.lock();
            if let Some(session) = guard.as_ref()
                && let Some(pipeline) = &session.pipelines[ix(canvas)]
            {
                return Ok(pipeline.hub.clone());
            }
        }
        let video = self.inner.video.lock().clone();
        let out = &config.output;
        let mut vertical_changed = false;
        let (width, height) = match canvas {
            Canvas::Main => (video.width, video.height),
            Canvas::Vertical => {
                let size = (config.vertical.width, config.vertical.height);
                let mut v = self.inner.vertical.lock();
                if *v != Some(size) {
                    *v = Some(size);
                    vertical_changed = true;
                }
                size
            }
        };
        if vertical_changed {
            self.inner.sync_captures();
        }
        // Las plataformas verticales no aceptan HEVC: el vertical va siempre en H.264.
        let kind = match canvas {
            Canvas::Vertical if out.encoder.is_hevc() => EncoderKind::H264Hardware,
            _ => out.encoder,
        };
        let render = (width, height);
        let (width, height, fps, video_kbps) = match canvas {
            Canvas::Main => {
                let plan = config.stream_plan();
                if plan.lowered {
                    log::info!(
                        "Calidad automática: {}×{}@{} a {} kbps (presupuesto de subida: {} kbps)",
                        plan.width, plan.height, plan.fps, plan.video_kbps,
                        config.saved_upload().unwrap_or(0),
                    );
                }
                (plan.width, plan.height, plan.fps, plan.video_kbps)
            }
            Canvas::Vertical => (width, height, video.fps, config.stream_bitrate(canvas)),
        };
        if video_kbps < config.canvas_bitrate(canvas) {
            log::info!("{width}×{height}: {video_kbps} kbps, el máximo que admiten todos sus destinos y la subida");
        }
        let divisor = (video.fps / fps.max(1)).max(1);
        let info = SessionInfo {
            width,
            height,
            fps,
            video_kbps,
            audio_kbps: out.audio_bitrate_kbps,
            hevc: kind.is_hevc(),
        };
        let hub = Arc::new(Hub::default());
        hub.push(&flv::metadata_packet(&info.stream_info()));
        let encoder_cfg = VideoEncoderConfig {
            width,
            height,
            fps,
            bitrate_kbps: video_kbps,
            keyframe_sec: out.keyframe_interval_sec,
            kind,
            profile: out.profile,
            rate_control: out.rate_control,
            real_time: true,
            quality: None,
        };
        let sink_hub = hub.clone();
        let encoder = Arc::new(VideoEncoder::new(&encoder_cfg, Box::new(move |pkt| sink_hub.push(&pkt)))?);
        let mut guard = self.inner.session.lock();
        let session = self.ensure_session(&mut guard, config)?;
        session.audio.add(&hub);
        let governor = out.dynamic_bitrate.then(|| Mutex::new(Governor::new(video_kbps, 1)));
        session.pipelines[ix(canvas)] = Some(Pipeline { encoder, kind, hub: hub.clone(), info, governor, render, divisor });
        self.inner.publish_encoders(Some(session));
        drop(guard);
        // Fuerza recomposición a resolución completa en el siguiente tick.
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        Ok(hub)
    }

    /// Suelta los lienzos que ya no emiten ni graban (y la sesión si no queda ninguno).
    fn end_idle_pipelines(&self) {
        let mut guard = self.inner.session.lock();
        let Some(session) = guard.as_mut() else { return };
        for slot in session.pipelines.iter_mut().chain(std::iter::once(&mut session.recording)) {
            if slot.as_ref().is_some_and(|p| p.hub.idle())
                && let Some(pipeline) = slot.take()
            {
                session.audio.remove(&pipeline.hub);
            }
        }
        if session.is_empty() {
            self.inner.mixer.stop_encoding();
            *guard = None;
        }
        self.inner.publish_encoders(guard.as_ref());
        self.inner.scene_version.fetch_add(1, Ordering::Release);
    }

    /// Codificador propio de grabación (calidad independiente del directo).
    fn ensure_recording_pipeline(&self, config: &Config) -> Result<(Arc<Hub>, StreamInfo, KeyframeRequester)> {
        let video = self.inner.video.lock().clone();
        let Some(video_kbps) = config.output.record_quality.bitrate_kbps(video.width, video.height, video.fps) else {
            let hub = self.ensure_pipeline(Canvas::Main, config)?;
            let info = self.inner.session.lock().as_ref()
                .and_then(|s| s.pipelines[0].as_ref())
                .map(|p| p.info.stream_info());
            let Some(info) = info else { bail!(tr("No hay sesión de codificación", "No encoding session")) };
            return Ok((hub, info, self.keyframe_requester(Canvas::Main)));
        };
        let _init = self.inner.pipeline_init.lock();
        {
            let guard = self.inner.session.lock();
            if let Some(session) = guard.as_ref()
                && let Some(pipeline) = &session.recording
            {
                return Ok((pipeline.hub.clone(), pipeline.info.stream_info(), requester_for(&pipeline.encoder)));
            }
        }
        let out = &config.output;
        let hub = Arc::new(Hub::default());
        // HEVC necesita la GPU: sin ella (o sin su códec) se graba en H.264.
        let mut opened = None;
        let mut last_error = None;
        for kind in record_kinds(out.record_codec) {
            let encoder_cfg = VideoEncoderConfig {
                width: video.width,
                height: video.height,
                fps: video.fps,
                bitrate_kbps: video_kbps,
                keyframe_sec: out.keyframe_interval_sec,
                kind,
                profile: H264Profile::High,
                rate_control: RateControl::Abr,
                real_time: false,
                quality: out.record_quality.vt_quality(),
            };
            let sink_hub = hub.clone();
            match VideoEncoder::new(&encoder_cfg, Box::new(move |pkt| sink_hub.push(&pkt))) {
                Ok(encoder) => {
                    opened = Some((Arc::new(encoder), kind));
                    break;
                }
                Err(e) => {
                    log::warn!("No se pudo abrir el codificador de grabación {kind:?}: {e:#}");
                    last_error = Some(e);
                }
            }
        }
        let Some((encoder, kind)) = opened else {
            return Err(last_error.unwrap_or_else(|| anyhow::anyhow!("sin codificador")));
        };
        let streaming = self.inner.session.lock().as_ref().is_some_and(|s| s.pipelines[0].is_some());
        if share_stream_encoder(encoder.hardware(), streaming, video.light_mode) {
            // Un segundo x264 a calidad alta duplicaría el uso del procesador y
            // cortaría el directo: se graba lo mismo que se emite.
            drop(encoder);
            drop(_init);
            log::info!("Sin codificador por hardware o en modo equipo modesto: la grabación usa la calidad del directo");
            self.inner.record_shared.store(true, Ordering::Relaxed);
            let hub = self.ensure_pipeline(Canvas::Main, config)?;
            let info = self.inner.session.lock().as_ref()
                .and_then(|s| s.pipelines[0].as_ref())
                .map(|p| p.info.stream_info());
            let Some(info) = info else { bail!(tr("No hay sesión de codificación", "No encoding session")) };
            return Ok((hub, info, self.keyframe_requester(Canvas::Main)));
        }
        self.inner.record_fell_back.store(kind != out.record_codec.encoder_kind(), Ordering::Relaxed);
        let info = SessionInfo {
            width: video.width,
            height: video.height,
            fps: video.fps,
            video_kbps,
            audio_kbps: out.audio_bitrate_kbps,
            hevc: kind.is_hevc(),
        };
        // Sólo cabeceras hasta que haya grabador: el orden con el vídeo no importa.
        hub.push(&flv::metadata_packet(&info.stream_info()));
        let mut guard = self.inner.session.lock();
        let session = self.ensure_session(&mut guard, config)?;
        session.audio.add(&hub);
        let requester = requester_for(&encoder);
        let stream_info = info.stream_info();
        session.recording = Some(Pipeline {
            encoder,
            kind,
            hub: hub.clone(),
            info,
            governor: None,
            render: (video.width, video.height),
            divisor: 1,
        });
        self.inner.publish_encoders(Some(session));
        drop(guard);
        self.inner.scene_version.fetch_add(1, Ordering::Release);
        Ok((hub, stream_info, requester))
    }

    fn keyframe_requester(&self, canvas: Canvas) -> KeyframeRequester {
        let encoder = self.inner.session.lock().as_ref()
            .and_then(|s| s.pipelines[ix(canvas)].as_ref())
            .map(|p| Arc::downgrade(&p.encoder));
        Arc::new(move |_, need| {
            if let Some(encoder) = encoder.as_ref().and_then(Weak::upgrade) {
                encoder.request(need);
            }
        })
    }

    fn hub(&self, canvas: Canvas) -> Option<Arc<Hub>> {
        self.inner.session.lock().as_ref().and_then(|s| s.pipelines[ix(canvas)].as_ref()).map(|p| p.hub.clone())
    }

    pub fn is_streaming(&self) -> bool {
        self.inner.stream_started.lock().is_some()
    }

    pub fn is_recording(&self) -> bool {
        self.inner.record_started.lock().is_some()
    }

    pub fn start_stream(&self, config: &Config) -> Result<()> {
        if !self.inner.running.load(Ordering::Relaxed) {
            bail!(tr(concat!(app_name!(), " se está cerrando"), concat!(app_name!(), " is closing")));
        }
        if self.is_streaming() {
            return Ok(());
        }
        // Cada directo empieza sin búfer vertical hasta que se pida.
        self.inner.shorts_requested.store(false, Ordering::Relaxed);
        let destinations: Vec<_> =
            config.destinations.iter().filter(|d| d.enabled && d.is_configured()).map(Destination::for_stream).collect();
        if destinations.is_empty() {
            bail!(tr(
                "No hay destinos activos con servidor y clave. Configúralos en Ajustes → Emisión.",
                "No active destinations with a server and stream key. Set them up in Settings → Stream.",
            ));
        }
        // Twitch con Enhanced Broadcasting va por su cuenta (su servidor lo da Twitch).
        let enhanced_ok = !destinations.iter().any(|d| d.uses_enhanced(config)) || super::enhanced_supported();
        if !enhanced_ok {
            log::warn!("Enhanced Broadcasting sin codificador por hardware: Twitch recibe la emisión normal");
        }
        let (enhanced, destinations): (Vec<_>, Vec<_>) =
            destinations.into_iter().partition(|d| d.uses_enhanced(config) && enhanced_ok);
        // Una URL mal escrita deja fuera sólo a su destino (la revisión previa ya avisó).
        let mut bad_urls = Vec::new();
        let destinations: Vec<_> = destinations
            .into_iter()
            .filter(|dest| match super::rtmp::parse_url(&dest.server) {
                Ok(_) => true,
                Err(e) => {
                    log::warn!("[{}] no se emite: {e}", dest.name);
                    bad_urls.push(format!("{}: {e}", dest.name));
                    false
                }
            })
            .collect();
        if destinations.is_empty() && enhanced.is_empty() {
            bail!("{}", bad_urls.join("\n"));
        }
        let groups: Vec<(Canvas, Vec<_>)> = Canvas::ALL
            .into_iter()
            .map(|canvas| (canvas, destinations.iter().filter(|d| config.dest_canvas(d) == canvas).cloned().collect::<Vec<_>>()))
            .filter(|(_, dests)| !dests.is_empty())
            .collect();
        let mut hubs = Vec::with_capacity(groups.len());
        for (canvas, _) in &groups {
            match self.ensure_pipeline(*canvas, config) {
                Ok(hub) => hubs.push(hub),
                Err(e) => {
                    self.end_idle_pipelines();
                    return Err(e);
                }
            }
        }
        if let Err(e) = self.ensure_audio_rates(&destinations, config) {
            self.end_idle_pipelines();
            return Err(e);
        }
        for ((canvas, dests), hub) in groups.iter().zip(hubs) {
            let headers = hub.headers.lock().clone();
            let broadcaster = Broadcaster::start(
                self.inner.output_workers.clone(),
                dests,
                self.broadcast_options(*canvas, config),
                headers,
                self.keyframe_requester(*canvas),
            );
            *hub.broadcaster.write() = Some(broadcaster);
            hub.sync_headers();
        }
        *self.inner.stream_started.lock() = Some(Instant::now());
        *self.inner.link.lock() = link::LinkMeter::default();
        self.inner.sync_captures();
        let names: Vec<&str> = destinations.iter().chain(&enhanced).map(|d| d.name.as_str()).collect();
        let live: Vec<_> = self.inner.session.lock().as_ref().map_or_else(Vec::new, |session| {
            groups
                .iter()
                .filter_map(|(canvas, _)| session.pipelines[ix(*canvas)].as_ref())
                .map(|p| (p.info, p.encoder.hardware()))
                .collect()
        });
        log::info!("{}", started_line(&names, &live));
        if let Some(dest) = enhanced.first() {
            self.start_enhanced(dest, config);
        }
        self.sync_record_audio(Some(config));
        self.sync_clip_buffers(config);
        Ok(())
    }

    /// Pone o quita los búferes de clips según el directo: el principal si
    /// algún destino activo lo emite, el vertical si está activado. Abre en
    /// segundo plano los codificadores que falten (sin directo ni alertas de
    /// Twitch: el codificador normal del lienzo). Se puede llamar cuando sea.
    pub fn sync_clip_buffers(&self, config: &Config) {
        self.sync_clip_buffers_inner(config);
    }

    /// El botón «Short» está esperando a que se pida el búfer vertical.
    pub fn shorts_on_demand(&self) -> bool {
        self.inner.clips.lock().state[ix(Canvas::Vertical)] == shorts_on_demand_state()
    }

    /// Arranca el búfer vertical de este directo (pulsar «Short» la primera vez).
    pub fn request_shorts(&self, config: &Config) {
        self.inner.shorts_requested.store(true, Ordering::Relaxed);
        self.sync_clip_buffers_inner(config);
    }

    fn sync_clip_buffers_inner(&self, config: &Config) {
        let streaming = self.is_streaming();
        let mut removed = false;
        let live_on = |canvas| {
            config.destinations.iter().any(|d| d.enabled && d.is_configured() && config.dest_canvas(d) == canvas)
        };
        let main_hardware = self.inner.session.lock().as_ref().and_then(|s| s.pipelines[0].as_ref().map(|p| p.encoder.hardware())).flatten();
        let vertical_mode = shorts_mode(
            config.vertical.enabled,
            live_on(Canvas::Vertical),
            main_hardware,
            config.video.light_mode,
            self.inner.shorts_requested.load(Ordering::Relaxed),
        );
        for canvas in Canvas::ALL {
            let i = ix(canvas);
            let wanted = streaming
                && match canvas {
                    Canvas::Main => live_on(Canvas::Main),
                    Canvas::Vertical => vertical_mode == ShortsMode::Running,
                };
            // Shorts sin búfer: el botón dice por qué (o que basta pulsarlo).
            let idle = match (streaming && canvas == Canvas::Vertical, vertical_mode) {
                (true, ShortsMode::Skipped) => shorts_skipped_state(),
                (true, ShortsMode::OnDemand) => shorts_on_demand_state(),
                _ => ClipState::Off,
            };
            let mut slots = self.inner.clips.lock();
            if !wanted {
                if slots.state[i] != idle {
                    slots.state[i] = idle;
                    slots.generation[i] += 1;
                    drop(slots);
                    if let Some(hub) = self.hub(canvas) {
                        hub.clip.lock().take();
                    }
                    removed = true;
                }
                continue;
            }
            // Uno que falló no se reintenta hasta el siguiente directo.
            // Arranca desde apagado o desde «esperando» (no tras un fallo real).
            let idle_now = slots.state[i] == ClipState::Off
                || slots.state[i] == shorts_on_demand_state()
                || slots.state[i] == shorts_skipped_state();
            if !idle_now {
                continue;
            }
            slots.state[i] = ClipState::Starting;
            let generation = slots.generation[i];
            drop(slots);
            let (engine, config) = (self.clone(), config.clone());
            let spawned = std::thread::Builder::new()
                .name("midulive-clips".into())
                .spawn(move || engine.start_clip_buffer(canvas, generation, &config));
            if let Err(e) = spawned {
                self.inner.clips.lock().state[i] = ClipState::Failed(e.to_string());
            }
        }
        if removed {
            self.end_idle_pipelines();
        }
    }

    fn start_clip_buffer(&self, canvas: Canvas, generation: u64, config: &Config) {
        let i = ix(canvas);
        // El codificador puede soltarse entre `ensure_pipeline` y la
        // instalación (otro lienzo que para): se reintenta un par de veces.
        for _ in 0..3 {
            let hub = match self.ensure_pipeline(canvas, config) {
                Ok(hub) => hub,
                Err(e) => {
                    log::warn!("Sin {} por ahora: {e:#}", if canvas == Canvas::Main { "clips" } else { "shorts" });
                    let mut slots = self.inner.clips.lock();
                    if slots.generation[i] == generation {
                        slots.state[i] = ClipState::Failed(format!("{e:#}"));
                    }
                    return;
                }
            };
            let guard = self.inner.session.lock();
            let mut slots = self.inner.clips.lock();
            if slots.generation[i] != generation || !self.is_streaming() {
                drop((slots, guard));
                self.end_idle_pipelines();
                return;
            }
            let pipeline = guard.as_ref().and_then(|s| s.pipelines[i].as_ref()).filter(|p| Arc::ptr_eq(&p.hub, &hub));
            if let Some(pipeline) = pipeline {
                let mut clip = hub.clip.lock();
                let buffer = clip.insert(super::clip::ClipBuffer::new(
                    pipeline.info.stream_info(),
                    config.output.keyframe_interval_sec,
                ));
                // El codificador puede llevar rato en marcha: su cabecera ya pasó.
                // (`forward` no toma `clip` con `headers` tomado: este orden no se cruza.)
                let headers = hub.headers.lock().video.clone();
                for header in &headers {
                    buffer.push_video(header);
                }
                drop(clip);
                slots.state[i] = ClipState::Ready;
                drop((slots, guard));
                self.sync_record_audio(Some(config));
                return;
            }
        }
        let mut slots = self.inner.clips.lock();
        if slots.generation[i] == generation {
            slots.state[i] = ClipState::Failed(tr("No se pudo preparar", "Couldn't get it ready").to_string());
        }
    }

    /// El último minuto del lienzo de `kind` (copia barata; se escribe aparte
    /// con `recorder::write_clip`).
    pub fn take_clip(&self, kind: super::clip::ClipKind) -> Result<super::clip::Clip> {
        if !self.is_streaming() {
            bail!(tr("Los clips se guardan durante el directo", "Clips are saved while live"));
        }
        let clip = self.hub(kind.canvas()).and_then(|hub| hub.clip.lock().as_ref().and_then(|c| c.snapshot()));
        clip.ok_or_else(|| anyhow::anyhow!(tr("Aún no está listo: prueba en unos segundos", "Not ready yet: try again in a few seconds")))
    }

    /// Empieza un clip a mano en el lienzo de `kind` (ver `ClipBuffer::start_take`).
    pub fn start_take(&self, kind: super::clip::ClipKind) -> Result<()> {
        if !self.is_streaming() {
            bail!(tr("Los clips se guardan durante el directo", "Clips are saved while live"));
        }
        let started = self.hub(kind.canvas()).is_some_and(|hub| hub.clip.lock().as_mut().is_some_and(|c| c.start_take()));
        if !started {
            bail!(tr("Aún no está listo: prueba en unos segundos", "Not ready yet: try again in a few seconds"));
        }
        Ok(())
    }

    /// Termina el clip a mano de `kind`: desde que empezó hasta ahora.
    pub fn finish_take(&self, kind: super::clip::ClipKind) -> Result<super::clip::Clip> {
        let clip = self.hub(kind.canvas()).and_then(|hub| hub.clip.lock().as_mut().and_then(|c| c.finish_take()));
        clip.ok_or_else(|| {
            anyhow::anyhow!(tr("El clip se perdió (cambió el vídeo o paró el directo)", "The clip was lost (the video changed or the stream stopped)"))
        })
    }

    /// Escribe un clip en su propio hilo. Cerrar la app espera a que termine
    /// (`wait_for_outputs`): un clip a medias no queda cortado.
    pub fn save_clip(
        &self,
        dir: std::path::PathBuf,
        name: String,
        clip: super::clip::Clip,
    ) -> async_channel::Receiver<Result<std::path::PathBuf>> {
        let (tx, rx) = async_channel::bounded(1);
        let spawned = std::thread::Builder::new().name("clip-write".into()).spawn(move || {
            let _ = tx.try_send(super::recorder::write_clip(&dir, &name, &clip));
        });
        match spawned {
            Ok(worker) => self.inner.output_workers.track(worker),
            Err(e) => log::error!("No se pudo empezar a guardar el clip: {e}"),
        }
        rx
    }

    fn broadcast_options(&self, canvas: Canvas, config: &Config) -> BroadcastOptions {
        let hevc = self
            .inner
            .session
            .lock()
            .as_ref()
            .and_then(|s| s.pipelines[ix(canvas)].as_ref())
            .is_some_and(|p| p.info.hevc);
        BroadcastOptions {
            auto_route: config.output.auto_quality,
            hevc,
            auto_reconnect: config.output.auto_reconnect,
            // Un directo no se da por perdido: si la red o el servidor vuelven
            // dentro de una hora, el destino vuelve como mucho 10 s después.
            max_reconnect_attempts: None,
            video_tracks: 1,
        }
    }

    /// Suma un destino a la emisión en curso. Si es el primero de su lienzo,
    /// arranca el codificador de ese lienzo.
    pub fn add_destination(&self, dest: &Destination, config: &Config) -> Result<()> {
        if !self.is_streaming() {
            return Ok(());
        }
        if !dest.is_configured() {
            bail!("{}", trf!("{}: falta el servidor o la clave", "{}: missing server or stream key", dest.name));
        }
        let dest = &dest.for_stream();
        if dest.uses_enhanced(config) && super::enhanced_supported() {
            self.start_enhanced(dest, config);
            return Ok(());
        }
        self.add_regular_destination(dest, config)
    }

    /// Como [`Self::add_destination`], sin Enhanced Broadcasting.
    fn add_regular_destination(&self, dest: &Destination, config: &Config) -> Result<()> {
        if !self.is_streaming() {
            return Ok(());
        }
        super::rtmp::parse_url(&dest.server).map_err(|e| anyhow::anyhow!("{}: {e}", dest.name))?;
        let canvas = config.dest_canvas(dest);
        let hub = self.ensure_pipeline(canvas, config)?;
        if let Err(e) = self.ensure_audio_rates(std::slice::from_ref(dest), config) {
            self.end_idle_pipelines();
            return Err(e);
        }
        self.limit_bitrate(canvas, dest.platform.max_bitrate_kbps());
        let options = self.broadcast_options(canvas, config);
        let requester = self.keyframe_requester(canvas);
        let mut broadcaster = hub.broadcaster.write();
        match broadcaster.as_mut() {
            Some(b) => b.add(dest),
            None => {
                let headers = hub.headers.lock().clone();
                *broadcaster = Some(Broadcaster::start(
                    self.inner.output_workers.clone(), std::slice::from_ref(dest), options, headers, requester,
                ));
            }
        }
        Ok(())
    }

    /// Baja el bitrate de un lienzo que ya emite si supera `max` (el de un
    /// destino que se suma en pleno directo).
    fn limit_bitrate(&self, canvas: Canvas, max: u32) {
        let guard = self.inner.session.lock();
        let Some(pipeline) = guard.as_ref().and_then(|s| s.pipelines[ix(canvas)].as_ref()) else { return };
        if let Some(governor) = &pipeline.governor {
            governor.lock().limit(max);
        }
        let current = pipeline.encoder.bitrate_kbps();
        if current > max && pipeline.encoder.set_bitrate(max) {
            log::info!("Bitrate limitado por un destino nuevo: {current} → {max} kbps");
        }
    }

    /// Vuelve a publicar un destino (Kick dio el directo por terminado
    /// aunque seguía aceptando el vídeo). Cierra su publicación, espera a que
    /// cierre (con la misma clave abierta, el servidor se queda con la vieja)
    /// y la abre de nuevo. Bloquea unos segundos: fuera del hilo de la ventana.
    /// Si es el único destino de su lienzo, el codificador se para y vuelve.
    pub fn restart_destination(&self, dest: &Destination, config: &Config) -> Result<()> {
        if !self.is_streaming() {
            return Ok(());
        }
        log::info!("Se reconecta {}", dest.name);
        self.remove_destination(dest.id);
        if !self.wait_stream_closed() {
            log::warn!("{}: la publicación anterior no terminó de cerrar a tiempo; se reconecta igualmente", dest.name);
        }
        self.add_destination(dest, config)
    }

    /// Quita un destino de la emisión en curso. Si su lienzo se queda sin
    /// destinos (y no se graba), se para su codificador.
    pub fn remove_destination(&self, id: u64) {
        if self.remove_enhanced(id) {
            self.end_idle_pipelines();
            return;
        }
        let mut emptied = false;
        for canvas in Canvas::ALL {
            let Some(hub) = self.hub(canvas) else { continue };
            let mut slot = hub.broadcaster.write();
            if let Some(b) = slot.as_mut()
                && b.remove(id)
                && b.is_empty()
            {
                slot.take();
                emptied = true;
            }
        }
        if emptied {
            self.end_idle_pipelines();
        }
    }

    /// Recupera un punto común de audio y vídeo en las publicaciones conectadas.
    pub fn resync_stream(&self) -> bool {
        let guard = self.inner.session.lock();
        let Some(session) = guard.as_ref() else { return false };
        let now = Instant::now();
        let cutoff = now.saturating_duration_since(session.started).as_millis() as u32;
        let hubs = session.pipelines.iter().flatten().map(|p| &p.hub)
            .chain(session.enhanced.iter().map(|e| &e.hub));
        let mut requested = false;
        for hub in hubs {
            if let Some(b) = hub.broadcaster.read().as_ref() {
                requested |= b.resync(cutoff);
            }
        }
        if requested { self.inner.mixer.resync(now); }
        requested
    }

    pub fn stop_stream(&self) {
        {
            let mut slots = self.inner.clips.lock();
            slots.state = Default::default();
            for generation in &mut slots.generation {
                *generation += 1;
            }
        }
        for canvas in Canvas::ALL {
            if let Some(hub) = self.hub(canvas) {
                hub.clip.lock().take();
            }
        }
        let _install = self.inner.enhanced.installing.lock();
        self.inner.enhanced.reset();
        if let Some(session) = self.inner.session.lock().as_mut() {
            session.stop_enhanced();
        }
        for canvas in Canvas::ALL {
            if let Some(hub) = self.hub(canvas)
                && let Some(b) = hub.broadcaster.write().take()
            {
                b.stop();
            }
        }
        if let Some(started) = self.inner.stream_started.lock().take() {
            log::info!("Emisión detenida tras {} s", started.elapsed().as_secs());
        }
        self.sync_record_audio(None);
        self.end_idle_pipelines();
        self.inner.sync_captures();
    }

    /// Espera a que cierren las conexiones del directo recién detenido (como
    /// mucho unos segundos; no espera a las grabaciones). Para reconectar con
    /// otra calidad: si no, la plataforma se queda con la publicación vieja.
    pub fn wait_stream_closed(&self) -> bool {
        self.inner.output_workers.wait_network(Duration::from_secs(4))
    }

    /// Graba el lienzo principal.
    /// ¿La última grabación que se empezó tuvo que pasar de HEVC a H.264? Se lee una vez.
    pub fn take_record_fallback(&self) -> bool {
        self.inner.record_fell_back.swap(false, Ordering::Relaxed)
    }

    /// La grabación en curso usa el codificador del directo (sin GPU o en
    /// modo equipo modesto): reconectar el directo con otra calidad no lo
    /// rehace, así que cambiarla pide parar antes la grabación.
    pub fn recording_shares_stream(&self) -> bool {
        self.inner.session.lock().as_ref().is_some_and(|s| {
            s.recording.is_none() && s.pipelines[0].as_ref().is_some_and(|p| p.hub.recorder.read().is_some())
        })
    }

    /// La última grabación usa el vídeo del directo por falta de GPU (una vez).
    pub fn take_record_shared(&self) -> bool {
        self.inner.record_shared.swap(false, Ordering::Relaxed)
    }

    pub fn start_record(&self, config: &Config) -> Result<PathBuf> {
        if !self.inner.running.load(Ordering::Relaxed) {
            bail!(tr(concat!(app_name!(), " se está cerrando"), concat!(app_name!(), " is closing")));
        }
        if let Some(path) = self.inner.last_record_path.lock().clone().filter(|_| self.is_recording()) {
            return Ok(path);
        }
        self.wait_audio_close();
        let (hub, info, requester) = self.ensure_recording_pipeline(config)?;
        let headers = hub.headers.lock().clone();
        let (names, _) = self.record_tracks(config);
        let result = Recorder::start(
            &config.output.record_dir, info, headers, requester.clone(), &self.inner.output_workers, &names,
            config.output.record_format,
        );
        match result {
            Ok(recorder) => {
                let path = recorder.path.clone();
                *self.inner.last_record_error.lock() = recorder.error.clone();
                *hub.recorder.write() = Some(recorder);
                hub.sync_headers();
                requester(None, KeyframeNeed::Now);
                *self.inner.record_started.lock() = Some(Instant::now());
                *self.inner.last_record_path.lock() = Some(path.clone());
                // El audio de la grabación sale de su propia mezcla (ver `sync_record_audio`).
                self.sync_record_audio(Some(config));
                self.inner.sync_captures();
                Ok(path)
            }
            Err(e) => {
                self.end_idle_pipelines();
                Err(e)
            }
        }
    }

    /// Pistas de audio de la grabación: la mezcla y, con `record_tracks`, cada
    /// canal que va a la grabación (nombres y etiquetas de canal, sin la mezcla).
    fn record_tracks(&self, config: &Config) -> (Vec<String>, Vec<u8>) {
        use super::audio::{CHANNEL_MIC, CHANNEL_SYSTEM};
        let mut names = vec![tr("Mezcla", "Mix").to_string()];
        let mut stems = Vec::new();
        if config.output.record_tracks {
            let audio = &config.audio;
            let mut add = |name: String, tag: u8| {
                names.push(name);
                stems.push(tag);
            };
            if audio.mic_enabled && audio.mic_routes.record {
                add(tr("Micrófono", "Microphone").to_string(), CHANNEL_MIC);
            }
            if audio.system_enabled && audio.system_routes.record {
                add(tr("Audio del sistema", "System audio").to_string(), CHANNEL_SYSTEM);
            }
            if super::app_audio::SUPPORTED {
                for app in audio.apps.iter().filter(|a| a.routes.record) {
                    let tag = self.inner.app_audio.channel_tag(app.id);
                    if tag != 0 {
                        add(app.name.clone(), tag);
                    }
                }
            }
        }
        (names, stems)
    }

    pub fn stop_record(&self) -> Option<PathBuf> {
        let mut path = None;
        let hubs: Vec<Arc<Hub>> = {
            let guard = self.inner.session.lock();
            guard.as_ref().map(|s| {
                s.recording.iter().chain(s.pipelines[0].iter()).map(|p| p.hub.clone()).collect()
            }).unwrap_or_default()
        };
        let mut pending = None;
        {
            // El cambio de destino es atómico respecto al hilo de mezcla.
            // El vídeo deja de entrar ahora, aunque el AAC salga más tarde.
            let mut routes = self.inner.record_routes.lock();
            for hub in hubs {
                if let Some(r) = hub.recorder.write().take() {
                    path = Some(r.path.clone());
                    if let Some((tail, rx)) = r.into_audio_tail() {
                        routes.tail = Some(tail);
                        pending = Some(rx);
                    }
                    break;
                }
            }
        }
        *self.inner.record_started.lock() = None;
        if let Some(rx) = pending {
            let engine = self.clone();
            let worker = std::thread::Builder::new().name("midulive-record-tail".into()).spawn(move || {
                // El mezclador y AAC suelen tardar unos 120 ms. Una pista
                // averiada o ausente nunca debe impedir finalizar el archivo.
                if rx.recv_timeout(Duration::from_millis(350)).is_err() {
                    log::warn!("Se agotó la espera del audio final de la grabación");
                }
                engine.finish_record_audio();
            });
            match worker {
                Ok(worker) => *self.inner.audio_close.lock() = Some(worker),
                Err(e) => {
                    log::warn!("No se pudo esperar el audio final: {e}");
                    self.finish_record_audio();
                }
            }
        } else {
            self.sync_record_audio(None);
        }
        self.end_idle_pipelines();
        self.inner.sync_captures();
        path
    }

    fn finish_record_audio(&self) {
        // Soltar el último emisor deja que el escritor vacíe la cola e indexe el MP4.
        self.inner.record_routes.lock().tail.take();
        self.sync_record_audio(None);
    }

    fn wait_audio_close(&self) {
        if let Some(worker) = self.inner.audio_close.lock().take()
            && worker.join().is_err()
        {
            log::warn!("Falló el cierre del audio de grabación");
            self.finish_record_audio();
        }
    }

    /// La mezcla de la grabación funciona mientras haya directo (para los
    /// clips) o grabación, con las pistas separadas sólo al grabar. Si las
    /// pistas cambian, se rehace; sin directo ni grabación, se para. Sin
    /// `config` (al parar algo), una grabación conserva sus pistas.
    fn sync_record_audio(&self, config: Option<&Config>) {
        let mut current = self.inner.record_audio.lock();
        if self.inner.record_routes.lock().tail.is_some() {
            return;
        }
        let recording = self.is_recording();
        if !self.is_streaming() && !recording {
            if current.take().is_some() {
                self.inner.mixer.stop_record_audio();
            }
            return;
        }
        let stems = match config {
            _ if !recording => Vec::new(),
            Some(config) => self.record_tracks(config).1,
            None => current.clone().unwrap_or_default(),
        };
        if current.as_ref() == Some(&stems) {
            return;
        }
        if let Some(config) = config {
            self.inner.record_audio_kbps.store(config.output.audio_bitrate_kbps, Ordering::Relaxed);
        }
        let routes = self.inner.record_routes.clone();
        let sink: super::audio::RecordSinkFn = Arc::new(move |track, pkt| {
            let mut routes = routes.lock();
            for hub in routes.hubs.iter().filter_map(Weak::upgrade) {
                hub.push_record_audio(track, &pkt);
            }
            if let Some(tail) = routes.tail.as_mut() {
                tail.push(track, &pkt);
            }
        });
        match self.inner.mixer.start_record_audio(self.inner.record_audio_kbps.load(Ordering::Relaxed), &stems, sink) {
            Ok(()) => *current = Some(stems),
            Err(e) => {
                log::warn!("Sin mezcla de grabación por ahora: {e:#}");
                *current = None;
            }
        }
    }

    /// Picos de audio desde la última lectura (para los vúmetros).
    pub fn levels(&self) -> Levels {
        let mixer = &self.inner.mixer;
        let (apps, app_system) = self.inner.app_audio.levels();
        // Con canales de app, «Audio del sistema» lo arman ellos (ver `app_audio`).
        let (system, system_live) = app_system.unwrap_or_else(|| (mixer.system.take_peak(), mixer.system.is_live()));
        let levels = Levels {
            mic: mixer.mic.take_peak(),
            system,
            master: mixer.take_master_peak(),
            mic_live: mixer.mic.is_live(),
            system_live,
            mic_clipping: mixer.mic.clipping(),
            apps,
            record: mixer.take_record_peak(),
            loudness: mixer.loudness(),
        };
        #[cfg(windows)]
        if self.inner.trace_audio_pending.swap(false, Ordering::Relaxed) {
            let apps: Vec<_> = levels.apps.iter().map(|a| (a.id, a.live, a.peak)).collect();
            log::info!("Niveles Windows mezcla={:?} sistema={:?} mic={:?} apps(id,activa,pico)={apps:?}",
                levels.master, levels.system, levels.mic);
        }
        levels
    }

    pub fn stats(&self) -> Stats {
        let inner = &self.inner;
        // Cada lock en su propia sentencia: los temporales de un literal de struct
        // viven hasta el final de la expresión y se bloquearían entre sí.
        let stream_started = *inner.stream_started.lock();
        let record_started = *inner.record_started.lock();
        let mut stats = Stats {
            render_fps: inner.render_fps_x100.load(Ordering::Relaxed) as f32 / 100.0,
            frames_lagged: inner.frames_lagged.load(Ordering::Relaxed),
            stream_secs: stream_started.map(|t| t.elapsed().as_secs()).unwrap_or(0),
            record_secs: record_started.map(|t| t.elapsed().as_secs()).unwrap_or(0),
            streaming: stream_started.is_some(),
            recording: record_started.is_some(),
            ..Stats::default()
        };
        let session = inner.session.lock();
        let mut ready = [false; 2];
        self.enhanced_stats(session.as_ref(), &mut stats);
        if let Some(session) = session.as_ref() {
            stats.encoded_fps = inner.render_session.lock().as_ref().and_then(|s| s.encoded_fps());
            for (canvas, pipeline) in Canvas::ALL.into_iter().zip(&session.pipelines) {
                let Some(pipeline) = pipeline else { continue };
                if pipeline.hub.clip.lock().as_ref().is_some_and(|c| c.ready()) {
                    ready[ix(canvas)] = true;
                }
                stats.frames_encoded += pipeline.encoder.frames_encoded();
                stats.frames_failed += pipeline.encoder.frames_failed();
                stats.frames_dropped += pipeline.encoder.frames_dropped();
                stats.encoders.push(EncoderStatus {
                    canvas,
                    kind: pipeline.kind,
                    hardware: pipeline.encoder.hardware(),
                    detail: None,
                });
                stats.bitrates.push(CanvasBitrate {
                    canvas,
                    current: pipeline.encoder.bitrate_kbps(),
                    target: pipeline.info.video_kbps,
                });
                if let Some(b) = pipeline.hub.broadcaster.read().as_ref() {
                    for status in b.statuses() {
                        let kbps = status.kbps.load(Ordering::Relaxed);
                        stats.total_kbps += kbps;
                        stats.dests.push(DestStats {
                            id: status.id,
                            delivery_age_ms: status.delivery_age_ms(),
                            state: Some(status.state()),
                            kbps,
                            dropped_frames: status.dropped_frames.load(Ordering::Relaxed),
                            total_frames: status.total_frames.load(Ordering::Relaxed),
                        });
                    }
                }
                if let Some(r) = pipeline.hub.recorder.read().as_ref() {
                    stats.record_bytes = r.bytes.load(Ordering::Relaxed);
                    stats.record_dropped = r.dropped.load(Ordering::Relaxed);
                }
            }
            if let Some(recording) = &session.recording {
                if session.pipelines[0].is_none() {
                    stats.frames_encoded += recording.encoder.frames_encoded();
                }
                stats.frames_failed += recording.encoder.frames_failed();
                stats.frames_dropped += recording.encoder.frames_dropped();
                stats.encoders.push(EncoderStatus {
                    canvas: Canvas::Main,
                    kind: recording.kind,
                    hardware: recording.encoder.hardware(),
                    detail: Some(tr("Grabación", "Recording").into()),
                });
                if let Some(r) = recording.hub.recorder.read().as_ref() {
                    stats.record_bytes = r.bytes.load(Ordering::Relaxed);
                    stats.record_dropped = r.dropped.load(Ordering::Relaxed);
                }
            }
        }
        drop(session);
        let slots = inner.clips.lock().state.clone();
        stats.clips = std::array::from_fn(|i| match &slots[i] {
            ClipState::Ready if !ready[i] => ClipState::Starting,
            state => state.clone(),
        });
        stats.record_error = inner.last_record_error.lock().lock().clone();
        let (cpu, mem) = inner.cpu.lock().sample();
        stats.cpu_percent = cpu;
        stats.mem_mb = mem;
        let renderer = inner.renderer.lock().clone();
        stats.gpu = inner.gpu.lock().sample(&renderer);
        stats
    }

    /// Tamaño y fps con los que se codifica un lienzo para el directo.
    pub fn stream_size(&self, canvas: Canvas) -> Option<(u32, u32, u32)> {
        let guard = self.inner.session.lock();
        let pipeline = guard.as_ref()?.pipelines[ix(canvas)].as_ref()?;
        Some((pipeline.info.width, pipeline.info.height, pipeline.info.fps))
    }

    /// No extrapola el tráfico parcial de una reconexión al resto de destinos.
    pub fn link_for(&self, ids: &[u64]) -> Option<link::LinkEstimate> {
        let link = self.inner.link.lock();
        if link.destinations() != ids { return None; }
        link.estimate()
    }

    pub fn wait_for_outputs(&self) {
        self.wait_audio_close();
        self.inner.output_workers.wait();
    }

    pub fn shutdown(&self) {
        self.stop_stream();
        self.stop_record();
        self.wait_audio_close();
        self.inner.running.store(false, Ordering::Relaxed);
        self.inner.mixer.shutdown();
        self.inner.captures.lock().clear();
        *self.inner.capture_slots.lock() = Arc::default();
        *self.inner.audio_sessions.lock() = AudioSessions::default();
    }
}

// =====================================================================
// Bitrate dinámico
// =====================================================================

const ADAPT_INTERVAL: Duration = Duration::from_millis(250);

struct Governor {
    target: u32,
    minimum: u32,
    last_sample: Option<Instant>,
    last_change: Option<Instant>,
    calm_since: Option<Instant>,
    previous: HashMap<u64, QueueSample>,
    /// Memoria del enlace: el bitrate que no aguantó la última vez. Se sube
    /// hasta el 90 % y se espera ahí antes de volver a probarlo.
    failed_at: Option<u32>,
    /// Una pérdida real impide adelantar el sondeo del último 10 %.
    lost_since_cut: bool,
    /// Inicio y bytes de vídeo del tramo estable en el 90 % del objetivo.
    probe_start: Option<(Instant, u64)>,
    /// Fallos tras subir de nuevo. Cada recaída exige más evidencia antes de sondear.
    repeats: u32,
    raised_since_cut: bool,
    last_cut: Option<Instant>,
    /// Primera muestra: hasta el primer cambio, el bitrate lleva desde aquí.
    started: Option<Instant>,
    /// El corte llegó tras un rato estable (un atasco puntual, no un enlace
    /// que no da más): con calma se vuelve de un salto cerca de donde iba.
    quick_return: bool,
    /// Se bajó en el arranque sin perder nada: TCP aún cogía ritmo, no es un
    /// fallo del enlace. En cuanto se vacía la cola se vuelve al objetivo.
    slow_start: bool,
    /// Un destino vació su cola enviando cerca del último bitrate que falló.
    /// Eso permite sondear hacia arriba con pasos más cortos entre sí.
    fast_recovery: bool,
    /// Vídeo enviado y ocupación de cola por destino en los últimos `MEASURE`.
    history: HashMap<u64, VecDeque<(Instant, QueueSample)>>,
    /// Última vez que la app estuvo parada (ver `FREEZE`).
    frozen: Option<Instant>,
    /// Lo que se vio en la última muestra, para explicar una bajada.
    seen: Seen,
}

/// La cola y lo que salía por la red (ver `MEASURE`).
#[derive(Clone, Copy, Default)]
struct Seen {
    fill: f32,
    age_ms: u64,
    tcp_pressure: bool,
    /// Vídeo que salió, en kbps. Sin muestra anterior no se sabe.
    sent_kbps: Option<u32>,
    lost: bool,
}

impl Seen {
    fn why(&self) -> String {
        let sent = self.sent_kbps.map_or("sin medida".to_string(), |kbps| format!("salían {kbps} kbps"));
        let mut reason = format!("cola {:.0} %, {sent}{}", self.fill * 100.0, if self.lost { ", con descartes" } else { "" });
        if self.age_ms > 0 { reason.push_str(&format!(", demora {} ms", self.age_ms)); }
        if self.tcp_pressure { reason.push_str(", presión TCP"); }
        reason
    }
}

/// Rato en el que se mide lo que da la subida. El vídeo sale a golpes: entre
/// dos muestras puede no salir nada, o la mitad de lo que da la conexión.
const MEASURE: Duration = Duration::from_secs(2);
/// Las muestras llegan cada ~270 ms. Si tardan más que esto, el PC ha estado
/// parado: al volver salen de golpe las imágenes atrasadas y llenan la cola, y
/// lo que no salió mientras tanto no dice nada de la subida.
const FREEZE: Duration = Duration::from_millis(600);
/// Al conectar, TCP aún no va a su ritmo: lo que sale no mide la subida.
const WARMUP: Duration = Duration::from_secs(10);
/// Calma antes de subir.
const CLIMB_CALM: Duration = Duration::from_secs(10);
/// Calma antes de volver al objetivo tras un arranque lento (ver `slow_start`).
const SLOW_START_CALM: Duration = Duration::from_secs(2);
/// Medir el vaciado en varias muestras para no tomar una ráfaga por capacidad.
const DRAIN_MEASURE: Duration = Duration::from_millis(500);
/// Dejar que se observe el efecto de cada subida antes del siguiente sondeo.
const RECOVERY_CALM: Duration = Duration::from_secs(2);
/// Sin un vaciado medible, exigir más calma y sondear con incrementos menores.
const RECOVERY_PROBE_CALM: Duration = Duration::from_secs(3);
/// Lo que se espera justo por debajo del nivel que falló antes de probarlo.
const HOLD_BELOW_FAILURE: Duration = Duration::from_secs(60);
/// Primer episodio sin descartes: sondear la mitad del margen tras 15 s
/// estables, sólo si el destino está recibiendo vídeo al ritmo previsto.
const PROBE_CALM: Duration = Duration::from_secs(15);
/// Sin cortes durante este tiempo, el enlace se da por sano otra vez.
const FORGET_FAILURES: Duration = Duration::from_secs(300);
/// Un bitrate que aguantó esto sin cortes era sostenible: si cae por un
/// atasco puntual, se vuelve de un salto en vez de subir poco a poco.
const STEADY_BEFORE_JAM: Duration = Duration::from_secs(60);

impl Governor {
    fn new(target: u32, tracks: usize) -> Self {
        let minimum = (tracks as u32 * 100).max(300).min(target);
        Self {
            target,
            minimum,
            last_sample: None,
            last_change: None,
            calm_since: None,
            previous: HashMap::new(),
            failed_at: None,
            lost_since_cut: false,
            probe_start: None,
            repeats: 0,
            raised_since_cut: false,
            last_cut: None,
            started: None,
            quick_return: false,
            slow_start: false,
            fast_recovery: false,
            history: HashMap::new(),
            frozen: None,
            seen: Seen::default(),
        }
    }

    /// No volver a subir por encima de `max`.
    fn limit(&mut self, max: u32) {
        self.target = self.target.min(max);
        self.minimum = self.minimum.min(self.target);
    }

    /// Todas las salidas ya sostienen al menos el 90 % del bitrate actual.
    /// Tras una recaída, exigir además que el primer escalón gradual haya
    /// funcionado y que el vídeo avance en cada muestra de los últimos MEASURE.
    /// Una ráfaga al vaciar el búfer TCP puede dar la media sin sostener el envío.
    fn can_probe_recovery(&self, current: u32, now: Instant, calm_for: Duration, since_change: Duration) -> bool {
        if self.repeats == 0 {
            return self.last_cut.is_some_and(|at| now.saturating_duration_since(at) < HOLD_BELOW_FAILURE)
                && current >= self.target / 2 && calm_for >= RECOVERY_PROBE_CALM && since_change >= RECOVERY_CALM;
        }
        if !self.raised_since_cut { return false; }
        // Si ya fallaron varios intentos, observar medio minuto antes de
        // cruzar el margen de seguridad. Con pérdidas se mantiene el minuto.
        let wait = if self.repeats == 1 { RECOVERY_PROBE_CALM } else { HOLD_BELOW_FAILURE / 2 };
        calm_for >= CLIMB_CALM.max(wait) && since_change >= wait
            && self.history.values().all(|history| {
                history.iter().map(|(_, s)| s.video_bytes).is_sorted_by(|a, b| a < b)
            })
    }

    /// Con varios destinos manda el más sano: si la subida no da abasto se
    /// saturan todos y se baja; si sólo uno va lento (su servidor, su ruta),
    /// él descarta frames sin rebajar la calidad de los demás.
    fn step(&mut self, samples: &[QueueSample], current: u32, now: Instant) -> Option<u32> {
        let interval = self.last_sample.replace(now).map(|t| now.saturating_duration_since(t));
        let since_change = self.last_change.map_or(Duration::MAX, |t| now.saturating_duration_since(t));
        let held = now.saturating_duration_since(self.last_change.or(self.started).unwrap_or(now));
        let warming = now.saturating_duration_since(*self.started.get_or_insert(now)) < WARMUP;
        let mut next: Option<u32> = None;
        // Bajar sólo con presión compartida, subir sólo cuando TODOS puedan
        // seguir el ritmo. Una cola vacía sin vídeo tampoco prueba capacidad.
        let mut calm = !samples.is_empty();
        let mut all_delivering = !samples.is_empty();
        let mut all_active = !samples.is_empty();
        let mut can_probe = false;
        let mut lost = false;
        if samples.len() != self.previous.len() || samples.iter().any(|s| !self.previous.contains_key(&s.id)) {
            self.calm_since = None;
            self.probe_start = None;
            self.fast_recovery = false;
        }
        self.previous.retain(|id, _| samples.iter().any(|s| s.id == *id));
        self.history.retain(|id, _| samples.iter().any(|s| s.id == *id));
        if interval.is_some_and(|dt| dt > FREEZE) {
            self.frozen = Some(now);
            self.history.clear();
            self.calm_since = None;
            self.probe_start = None;
            self.fast_recovery = false;
        }
        // Hasta poder medir otra vez, sólo se baja si se pierden imágenes.
        let unmeasured = self.frozen.is_some_and(|t| now.saturating_duration_since(t) < MEASURE);
        for &sample in samples {
            let previous = self.previous.insert(sample.id, sample);
            let full = previous.map_or(sample.overflows > 0, |p| sample.overflows > p.overflows);
            lost |= full;
            calm &= !full && sample.calm();
            let draining = previous.is_some_and(|p| sample.fill + 0.02 < p.fill);
            let rate = |bytes: u64, dt: Duration| (bytes as f64 * 8.0 * 0.90 / (1000.0 * dt.as_secs_f64())) as u32;
            // Lo último que salió: sirve para ver un parón, no para medir la subida.
            let instant = previous.zip(interval).filter(|(_, dt)| !dt.is_zero())
                .map(|(p, dt)| rate(sample.video_bytes.saturating_sub(p.video_bytes), dt));
            let history = self.history.entry(sample.id).or_default();
            history.retain(|(t, _)| now.saturating_duration_since(*t) <= MEASURE);
            // Un pico pequeño aislado puede ser un GOP grande. Pedir una
            // tercera muestra reciente sólo si la cola aún tiene margen.
            let delayed = sample.fill >= 0.05 && previous.is_some_and(|p| p.age_ms >= 125 && sample.age_ms >= p.age_ms)
                && (sample.age_ms >= 350 || (sample.tcp_pressure && sample.age_ms >= 200));
            let sustained = sample.fill >= 0.16 && previous.is_some_and(|p| p.fill >= 0.10)
                && (sample.fill >= 0.25 || history.iter().rev().skip(1).any(|(_, s)| s.fill >= 0.10));
            let throughput = history.front().filter(|(t, _)| *t < now)
                .map(|(t, old)| rate(sample.video_bytes.saturating_sub(old.video_bytes), now.saturating_duration_since(*t)))
                .or(instant);
            if samples.len() == 1 && !warming && !unmeasured && !full && draining && sample.calm()
                && let Some(failed) = self.failed_at
                && let Some((at, old)) = history.iter().rev().find(|(at, _)| now.saturating_duration_since(*at) >= DRAIN_MEASURE)
                && old.fill >= 0.10 && old.overflows == sample.overflows
            {
                let delivered = rate(sample.video_bytes.saturating_sub(old.video_bytes), now.saturating_duration_since(*at));
                self.fast_recovery |= delivered >= (failed * 85 / 100).max(current * 3 / 2);
            }
            history.push_back((now, sample));
            // `throughput` ya lleva el 10 % de margen: aquí, lo que salió de verdad.
            let seen = Seen {
                fill: sample.fill, age_ms: sample.age_ms, tcp_pressure: sample.tcp_pressure,
                sent_kbps: throughput.map(|kbps| kbps.saturating_mul(10) / 9), lost: full,
            };
            all_delivering &= seen.sent_kbps.is_some_and(|sent| sent >= current * 90 / 100);
            all_active &= seen.sent_kbps.is_some_and(|sent| sent > 0);
            // Conservar la espera normal con varios destinos, sin caudal o
            // durante una pausa de la aplicación.
            if samples.len() == 1 && !unmeasured && !full && sample.calm()
                && self.failed_at == Some(self.target) && current >= self.target * 9 / 10
                && self.repeats == 0 && !self.lost_since_cut
                && seen.sent_kbps.is_some_and(|sent| sent > 0)
                && previous.is_some_and(|p| sample.video_bytes >= p.video_bytes)
            {
                let (since, bytes) = *self.probe_start.get_or_insert((now, sample.video_bytes));
                let elapsed = now.saturating_duration_since(since);
                // rate() ya reserva el 10 %. Exigir al menos el 90 % del
                // bitrate actual de media, sin contar segundos sin señal.
                can_probe = elapsed >= PROBE_CALM
                    && rate(sample.video_bytes.saturating_sub(bytes), elapsed) >= current * 81 / 100
                    && previous.is_some_and(|p| sample.video_bytes > p.video_bytes);
            } else {
                self.probe_start = None;
            }
            // Con varios destinos manda el más sano.
            if sample.id == samples[0].id || seen.fill < self.seen.fill {
                self.seen = seen;
            }
            let surge = previous.is_some_and(|p| sample.fill - p.fill > 0.10)
                && instant.is_some_and(|kbps| kbps < current / 3);
            let urgent = full || surge || delayed || sample.fill >= 0.55;
            let proposal = 'proposal: {
                if !full && (unmeasured || draining || !(sustained || urgent)) {
                    break 'proposal current;
                }
                let cooldown = if urgent { Duration::from_millis(500) } else { Duration::from_secs(1) };
                if since_change < cooldown {
                    break 'proposal current;
                }
                // Sólo una cola con trabajo pendiente permite estimar la capacidad de
                // subida, y no al conectar: TCP aún no va a su ritmo (ver `WARMUP`).
                let measured = throughput.filter(|_| !warming && (surge || previous.is_some_and(|p| p.fill >= 0.10)));
                // Tras una bajada pueden quedar fotogramas grandes en la cola. Si ya sale
                // vídeo al ritmo necesario, deja que se vacíe antes de recortar más calidad.
                // Comparar en las mismas unidades: rate ya descontó el 10 %.
                if !full && measured.is_some_and(|kbps| kbps >= current * 90 / 100) {
                    break 'proposal current;
                }
                let ceiling = current * 3 / 4;
                let (bitrate, floor) = match measured {
                    Some(0) => (current / 2, self.target / 4),
                    Some(kbps) => (kbps, self.minimum),
                    None => (ceiling, self.target / 4),
                };
                // En el arranque, sin descartes, como mucho a la mitad.
                let floor = if warming && !full { floor.max(self.target / 2) } else { floor };
                bitrate.min(if full { ceiling } else { current }).max(floor).max(self.minimum).min(current)
            };
            next = Some(next.map_or(proposal, |n| n.max(proposal)));
        }
        let mut next = next.unwrap_or(current);
        self.lost_since_cut |= lost;
        self.fast_recovery &= !lost;
        if !calm || (samples.len() > 1 && (!all_active || unmeasured)) {
            self.calm_since = None;
        } else {
            let since = *self.calm_since.get_or_insert(now);
            if self.slow_start && samples.len() > 1 && !all_delivering && now.saturating_duration_since(since) >= CLIMB_CALM {
                // Una escena casi estática puede no producir todo el bitrate
                // pedido. Salir del arranque lento y volver de forma gradual.
                self.slow_start = false;
            }
            if self.slow_start {
                if now.saturating_duration_since(since) >= SLOW_START_CALM && (samples.len() == 1 || all_delivering) {
                    self.slow_start = false;
                    self.last_change = Some(now);
                    return (current < self.target).then_some(self.target);
                }
            } else if self.fast_recovery && current < self.target && next == current
                && now.saturating_duration_since(since) >= RECOVERY_CALM && since_change >= RECOVERY_CALM
                && self.seen.sent_kbps.is_some_and(|sent| sent >= current * 80 / 100)
            {
                next = (current + (self.target / 5).max(100)).min(self.target);
            } else if !warming && !unmeasured && !self.lost_since_cut && current < self.target
                && next == current && all_delivering
                && self.can_probe_recovery(current, now, now.saturating_duration_since(since), since_change)
            {
                next = (current + (self.target / 10).max(100)).min(self.target);
            } else if current < self.target && now.saturating_duration_since(since) >= CLIMB_CALM
                && since_change >= Duration::from_secs(5) {
                let ceiling = match self.failed_at {
                    Some(failed) if current < failed * 9 / 10 => failed * 9 / 10,
                    Some(failed) if can_probe && since_change < HOLD_BELOW_FAILURE => failed * 95 / 100,
                    Some(_) if since_change < HOLD_BELOW_FAILURE => current,
                    _ => self.target,
                };
                let gradual = (self.target / 10).max(100);
                let step = if std::mem::take(&mut self.quick_return) {
                    ceiling
                } else if self.failed_at.is_some() && self.repeats == 0 {
                    // Se sabe dónde falló: cada subida recorre la mitad de lo que
                    // falta hasta el 90 % de ese nivel (búsqueda binaria). Si ya
                    // volvió a fallar tras subir, el enlace va a rachas: poco a poco.
                    (ceiling.saturating_sub(current) / 2).max(gradual)
                } else {
                    gradual
                };
                next = (current + step).min(ceiling).min(self.target).max(current);
            }
        }
        if next == current {
            return None;
        }
        if next < current && warming && !lost && self.failed_at.is_none() {
            self.slow_start = true;
        } else if next < current {
            self.slow_start = false;
            self.fast_recovery = false;
            self.remember_cut(current, held >= STEADY_BEFORE_JAM, now);
        } else {
            self.fast_recovery &= next < self.target;
            if self.failed_at.is_some_and(|failed| next > failed * 9 / 10) {
                self.failed_at = None;
                self.lost_since_cut = false;
            }
            self.raised_since_cut = true;
        }
        self.last_change = Some(now);
        Some(next)
    }

    /// Un corte: el primero de un episodio recuerda el nivel que falló; si
    /// ya se había vuelto a subir, cuenta como fallo repetido.
    /// `steady`: `from` llevaba un rato sin cortes (ver `quick_return`).
    fn remember_cut(&mut self, from: u32, steady: bool, now: Instant) {
        if self.last_cut.is_some_and(|t| now.saturating_duration_since(t) >= FORGET_FAILURES) {
            self.repeats = 0;
        }
        if self.raised_since_cut || self.failed_at.is_none() {
            if self.raised_since_cut {
                self.repeats += 1;
            }
            self.failed_at = Some(from);
            self.quick_return = steady && self.repeats == 0;
        }
        self.raised_since_cut = false;
        self.last_cut = Some(now);
    }
}

fn adapt_bitrate(inner: &Inner, now: Instant) {
    let Some(session) = inner.session.try_lock() else { return };
    let Some(session) = session.as_ref() else { return };
    enhanced_session::adapt_enhanced(session, now);
    // Los dos lienzos comparten la subida: se miden juntos.
    let mut all = Vec::new();
    let mut audio_kbps = 0;
    for pipeline in session.pipelines.iter().flatten() {
        if let Some(b) = pipeline.hub.broadcaster.read().as_ref() {
            let samples = b.queue_samples();
            if super::rtmp::tracing() {
                let statuses = b.statuses();
                for s in &samples {
                    let (write_age_ms, last_write_us) = statuses.iter().find(|status| status.id == s.id)
                        .map_or((0, 0), |status| status.write_trace());
                    log::info!(
                        "COLA {:.3} {} {} id={} escritura_en_curso_ms={} ultima_escritura_us={} demora_ms={} presion_tcp={}",
                        s.fill, s.overflows, s.video_bytes, s.id, write_age_ms, last_write_us, s.age_ms, s.tcp_pressure,
                    );
                }
            }
            all.extend(samples);
            audio_kbps = pipeline.info.audio_kbps;
        }
    }
    inner.link.lock().observe(&all, audio_kbps, now);
    for pipeline in session.pipelines.iter().flatten() {
        let Some(governor) = &pipeline.governor else { continue };
        let broadcaster = pipeline.hub.broadcaster.read();
        let Some(broadcaster) = broadcaster.as_ref() else { continue };
        let samples = broadcaster.queue_samples();
        let current = pipeline.encoder.bitrate_kbps();
        let mut governor = governor.lock();
        if let Some(kbps) = governor.step(&samples, current, now)
            && pipeline.encoder.set_bitrate(kbps)
        {
            let why = if kbps < current { format!(": {}", governor.seen.why()) } else { String::new() };
            log::info!("Bitrate dinámico: {current} → {kbps} kbps ({}×{}){why}", pipeline.info.width, pipeline.info.height);
        }
    }
}

// =====================================================================
// Hilo de composición
// =====================================================================

const PREVIEW_STALE_NS: u64 = 1_500_000_000;
const PREVIEW_POKE_NS: u64 = 700_000_000;

/// Suavizado de las transiciones (entra y sale despacio).
pub(super) fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

struct RenderInput {
    slot: CaptureSlot,
    generation: (u64, u64),
    size_only: bool,
    last_size: Option<(usize, usize)>,
}

impl RenderInput {
    fn changed(&mut self) -> bool {
        let generation = self.slot.generation();
        if std::mem::replace(&mut self.generation, generation) == generation {
            return false;
        }
        if !self.size_only {
            return true;
        }
        // Aunque no aporte píxeles, el editor necesita el tamaño nativo para el recorte.
        let size = self.slot.frame().map(|s| (s.frame.width(), s.frame.height()));
        std::mem::replace(&mut self.last_size, size) != size
    }
}

/// Entradas resueltas para una escena y un lienzo. Sólo las fuentes que se ven
/// invalidan el frame. Una fuente con máscara sigue la generación del par
/// (imagen, máscara) en cuanto Vision entrega su primer resultado.
struct RenderScene {
    original: Arc<Scene>,
    layout: Arc<Scene>,
    size: (u32, u32),
    frames: HashMap<usize, RenderInput>,
    /// Final (ms UNIX) y segundos visibles en la última comprobación.
    clocks: Vec<(u64, u64)>,
}

impl RenderScene {
    fn resolve(original: &Arc<Scene>, canvas: Canvas, size: (u32, u32), slots: &CaptureSlots) -> Self {
        let layout = match canvas {
            Canvas::Main => original.clone(),
            Canvas::Vertical => Arc::new(original.for_canvas(canvas)),
        };
        let (w, h) = (size.0 as f32, size.1 as f32);
        let background = layout.sources.iter().rposition(|s| {
            s.visible && matches!(s.kind, SourceKind::Color { .. }) && s.opacity >= 1.0
                && s.x <= 0.0 && s.y <= 0.0 && s.x + s.w >= w && s.y + s.h >= h
        });
        let mut frames = HashMap::new();
        let mut clocks = Vec::new();
        for (i, source) in layout.sources.iter().enumerate() {
            if !source.visible || source.w < 1.0 || source.h < 1.0 || source.opacity <= 0.001 {
                continue;
            }
            if let Some(key) = CaptureKey::for_source(&source.kind)
                && let Some(mut slot) = slots.get(&key).cloned()
            {
                if !source.effects.remove_background {
                    slot.mask = None;
                }
                let outside = source.x >= w || source.y >= h || source.x + source.w <= 0.0 || source.y + source.h <= 0.0;
                let size_only = background.is_some_and(|bg| i < bg) || (outside && !source.effects.shadow);
                frames.insert(i, RenderInput { slot, generation: (0, 0), size_only, last_size: None });
            }
            if let SourceKind::Countdown(c) = &source.kind
                && let CountdownState::Running { ends_at_ms } = c.state
            {
                clocks.push((ends_at_ms, u64::MAX));
            }
        }
        Self { original: original.clone(), layout, size, frames, clocks }
    }

    fn changed(&mut self, now_ms: u64) -> bool {
        let mut changed = false;
        for input in self.frames.values_mut() {
            changed |= input.changed();
        }
        if !self.clocks.is_empty() {
            for (end, previous) in &mut self.clocks {
                let seconds = end.saturating_sub(now_ms).div_ceil(1000);
                changed |= std::mem::replace(previous, seconds) != seconds;
            }
        }
        changed
    }

    fn layers(&self, comp: &mut Compositor, now_ms: u64) -> Vec<super::compositor::Layer> {
        comp.compose_at(&self.layout, now_ms, |i| self.frames.get(&i)?.slot.frame())
    }
}

/// D3D11 ajusta la ventana a la salida. Sólo admite el mismo aspecto
/// que el lienzo, con el redondeo al par más próximo del plan automático.
#[cfg(windows)]
fn direct_size((cw, ch): (u32, u32), (w, h): (u32, u32), scale: bool) -> bool {
    w >= 2 && h >= 2 && w <= cw && h <= ch && w % 2 == 0 && h % 2 == 0
        && ((cw, ch) == (w, h) || (scale && (u64::from(w) * u64::from(ch))
            .abs_diff(u64::from(h) * u64::from(cw)) <= u64::from(cw.min(ch))))
}

#[cfg(all(test, windows))]
#[test]
fn direct_size_preserves_canvas_geometry() {
    let canvas = (1920, 1080);
    assert!(direct_size(canvas, canvas, false));
    assert!(direct_size(canvas, (854, 480), true));
    assert!(direct_size(canvas, (1280, 720), true));
    assert!(!direct_size(canvas, (854, 480), false));
    assert!(!direct_size(canvas, (640, 480), true));
    assert!(!direct_size(canvas, (853, 480), true));
    assert!(!direct_size(canvas, (3840, 2160), true));
}

/// La salida directa necesita una única ventana que llene el lienzo. El
/// compositor común conserva los recortes, capas, efectos y transiciones.
#[cfg(windows)]
fn direct_window(scene: &Scene, (width, height): (u32, u32)) -> Option<u32> {
    let mut visible = scene.sources.iter().filter(|source| source.visible);
    let source = visible.next()?;
    let SourceKind::Window { window_id, .. } = source.kind else { return None };
    (visible.next().is_none()
        && window_id != 0
        && source.x == 0.0 && source.y == 0.0
        && source.w == width as f32 && source.h == height as f32
        && source.opacity == 1.0 && source.crop.is_empty()
        && source.effects.is_default()).then_some(window_id)
}

#[cfg(all(test, windows))]
#[test]
fn direct_capture_returns_the_same_slot_to_the_common_path() {
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    let scene = &mut cfg.scenes[0];
    let size = (1920, 1080);
    scene.sources = vec![Source::new("Juego", SourceKind::Window { window_id: 7, title: String::new() }, size)];
    assert_eq!(direct_window(scene, size), Some(7));
    scene.sources.push(Source::new("Capa", SourceKind::Color { rgb: 0 }, size));
    assert_eq!(direct_window(scene, size), None);
    scene.sources.pop();
    cfg.active_scene = scene.id;
    let (engine, _preview) = Engine::new(&cfg);
    let slot = || engine.inner.captures.lock()[&CaptureKey::Window(7)].slot.clone();
    let original = slot();
    engine.inner.switch_window_capture(None, Some(7), &cfg.video);
    engine.inner.sync_captures();
    assert_eq!(engine.window_sample(7), Some((true, 0)));
    engine.inner.switch_window_capture(Some(7), None, &cfg.video);
    assert_eq!(engine.window_sample(7), Some((false, 0)));
    assert!(Arc::ptr_eq(&original, &slot()));
    engine.shutdown();
}

/// Encola todos los pases del lienzo en Metal (`commit`) sin bloquear la CPU aún.
fn submit_scene(
    comp: &mut Compositor,
    scene: &RenderScene,
    from: Option<(&RenderScene, f32, TransitionKind)>,
    now_ms: u64,
    target: Target,
    preview_size: Option<(u32, u32)>,
) -> Option<(super::compositor::PendingRender, Option<Vec<super::compositor::Layer>>)> {
    // Las de un `compose` anterior ya no valen.
    comp.take_twitch_layers();
    let Some((from, t, kind)) = from else {
        let mut layers = scene.layers(comp, now_ms);
        on_top_in_preview(comp, target, &mut layers);
        let pending = comp
            .submit_frame(&layers, target, preview_size)
            .or_else(|| preview_size.and_then(|_| comp.submit_frame(&layers, target, None)))?;
        return Some((pending, Some(layers)));
    };
    let (mut first, mut second, opacity) = match kind {
        TransitionKind::FadeToBlack => {
            let (shown, opacity) = if t < 0.5 { (from, 1.0 - ease(t * 2.0)) } else { (scene, ease(t * 2.0 - 1.0)) };
            (shown.layers(comp, now_ms), None, opacity)
        }
        TransitionKind::Fade | TransitionKind::Cut => {
            (from.layers(comp, now_ms), Some(scene.layers(comp, now_ms)), ease(t))
        }
    };
    on_top_in_preview(comp, target, second.as_mut().unwrap_or(&mut first));
    let mut submit = |preview| comp.submit_transition(&first, second.as_deref(), opacity, target, preview);
    let pending = submit(preview_size).or_else(|| preview_size.and_then(|_| submit(None)))?;
    Some((pending, None))
}

/// En el preview sin emisión, lo que sólo va a Twitch se pinta encima de todo,
/// como en la copia para Twitch. En la salida de programa se queda en `comp`.
fn on_top_in_preview(comp: &mut Compositor, target: Target, layers: &mut Vec<super::compositor::Layer>) {
    if matches!(target, Target::Preview(..))
        && let Some(twitch) = comp.take_twitch_layers()
    {
        layers.extend(twitch.layers);
    }
}

/// La salida que se ve en el preview: la que lleva lo de Twitch, si la hay.
fn shown_output<'a>(twitch: &'a Option<(PixelBuffer, bool)>, out: &'a Option<PixelBuffer>) -> Option<&'a PixelBuffer> {
    twitch.as_ref().map(|(frame, _)| frame).or(out.as_ref())
}

/// Peticiones de keyframe a un codificador de una sola pista (sin retenerlo).
/// Codificadores que se prueban para grabar, en orden: HEVC cae a H.264.
fn record_kinds(codec: crate::config::RecordCodec) -> Vec<EncoderKind> {
    match codec {
        crate::config::RecordCodec::Hevc => vec![EncoderKind::HevcHardware, EncoderKind::H264Hardware],
        crate::config::RecordCodec::H264 => vec![EncoderKind::H264Hardware],
    }
}

fn requester_for(encoder: &Arc<VideoEncoder>) -> KeyframeRequester {
    let weak = Arc::downgrade(encoder);
    Arc::new(move |_, need| {
        if let Some(encoder) = weak.upgrade() {
            encoder.request(need);
        }
    })
}

/// Diferencia entre límites de cuadro. A 60 fps, sesenta duraciones
/// suman 1000 ms y no 960. El divisor también cubre las pistas reducidas.
fn frame_duration_ms(index: u64, fps: u32, divisor: u64) -> u64 {
    let fps = u64::from(fps.max(1));
    let phase = index % fps;
    (phase + divisor) * 1000 / fps - phase * 1000 / fps
}

#[cfg(test)]
#[test]
fn track_durations_cover_the_whole_second() {
    for (fps, divisor) in [(60, 1), (60, 2), (30, 1), (24, 1), (120, 4)] {
        let durations = (0..u64::from(fps)).step_by(divisor as usize)
            .map(|i| frame_duration_ms(i, fps, divisor));
        assert_eq!(durations.sum::<u64>(), 1000);
    }
    assert_eq!(frame_duration_ms(0, 60, 1), 16);
    assert_eq!(frame_duration_ms(1, 60, 1), 17);
}

fn lcm(a: u64, b: u64) -> u64 {
    fn gcd(a: u64, b: u64) -> u64 { if b == 0 { a } else { gcd(b, a % b) } }
    (a / gcd(a, b).max(1)).saturating_mul(b)
}

fn time_stage<T>(enabled: bool, elapsed: &mut Duration, work: impl FnOnce() -> T) -> T {
    let Some(start) = enabled.then(Instant::now) else { return work() };
    let result = work();
    *elapsed += start.elapsed();
    result
}

/// Indica a macOS que la sesión tiene plazos de audio/vídeo también cuando
/// la ventana pasa al fondo. Impide el reposo por inactividad mientras haya
/// codificación; la pantalla puede apagarse y el token se libera al parar.
/// Con una pantalla o ventana capturada en directo, impide también que se
/// apague la pantalla: apagada, la captura se queda en negro o congelada (y
/// muchos monitores externos se desconectan y paran la captura).
struct LiveActivity {
    _activity: platform::process::Activity,
    keeps_display: bool,
}

impl LiveActivity {
    #[cfg(not(target_os = "macos"))]
    fn start(keep_display: bool) -> Self {
        let activity = platform::process::Activity::begin(keep_display, "Grabación o transmisión en curso");
        Self { _activity: activity, keeps_display: keep_display }
    }

    #[cfg(target_os = "macos")]
    fn start(keep_display: bool) -> Self {
        use objc2_foundation::{NSActivityOptions, ns_string};
        let mut options = NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical;
        if keep_display {
            options |= NSActivityOptions::IdleDisplaySleepDisabled;
        }
        let activity = platform::process::Activity::begin(options, ns_string!("Grabación o transmisión en curso"));
        Self { _activity: activity, keeps_display: keep_display }
    }
}

/// En Linux, soltar el motor espera a que el hilo de composición suelte la GPU:
/// si el proceso termina con el hilo aún liberando texturas, el controlador
/// (NVIDIA) se desmonta debajo y el proceso se cae al salir.
#[cfg(not(target_os = "macos"))]
impl Drop for Inner {
    fn drop(&mut self) {
        // Si el último que lo suelta es el propio hilo de composición, no esperarse a sí mismo.
        if std::thread::current().name() == Some("midulive-compositor") {
            return;
        }
        let _ = self.compositor_done.recv_timeout(Duration::from_secs(2));
    }
}

fn compositor_loop(weak: Weak<Inner>, adapt_tx: crossbeam_channel::Sender<()>) {
    // Cada frame tiene plazo: sin QoS interactiva el `sleep` hasta el siguiente
    // tick despierta ~2 ms tarde por la holgura de temporizadores de macOS.
    platform::process::set_thread_qos(platform::process::ThreadQos::UserInteractive);
    // Prepara los pipelines una vez, antes de poner en marcha el reloj.
    // El vertical comparte Metal y sólo reserva sus buffers cuando se usa.
    let metal = loop {
        let Some(inner) = weak.upgrade() else { return };
        if !inner.running.load(Ordering::Relaxed) {
            return;
        }
        if let Some(metal) = platform::autoreleasepool(MetalResources::prepare) {
            break metal;
        }
        *inner.renderer.lock() = Renderer::Failed;
        drop(inner);
        std::thread::sleep(Duration::from_millis(500));
    };
    let mut comps = [Compositor::new(metal.clone()), Compositor::new(metal.clone())];
    // Modo estudio, por lienzo: el preview de la escena preparada (con su
    // propio compositor, que se crea al usarlo) y la última imagen del programa.
    let mut studio: [Option<Compositor>; 2] = [None, None];
    let mut studio_scene: [Option<RenderScene>; 2] = [None, None];
    let mut studio_dirty = [false; 2];
    let mut was_studio = [false; 2];
    let [main_comp, vertical_comp] = &mut comps;
    vertical_comp.share_images(main_comp);
    if let Some(inner) = weak.upgrade() {
        *inner.renderer.lock() = comps[0].renderer();
    }
    let mut outputs: [Option<PixelBuffer>; 2] = [None, None];
    // La salida con las capas que sólo van a Twitch encima, y si es sólo para el
    // preview (una prueba). Sin alerta a la vista, `None`.
    let mut twitch_outputs: [Option<(PixelBuffer, bool)>; 2] = [None, None];
    let mut next = Instant::now();
    let mut last_started = None;
    let mut live_activity = None;
    let mut previous_tick = None;
    let mut frame_index = 0u64;
    let mut last_version = 0u64;
    let mut last_slots = Arc::<CaptureSlots>::default();
    #[cfg(windows)]
    let mut shared_window = None;
    #[cfg(windows)]
    let mut next_hidden_sample = Instant::now();
    #[cfg(windows)]
    let reuse_window_preview = !std::env::var_os("STREAMLET_DIRECT_PREVIEW").is_some_and(|v| v == "0");
    #[cfg(windows)]
    let mut reusing_preview = false;
    let mut scenes: [Option<RenderScene>; 2] = [None, None];
    let mut outgoing: [Option<RenderScene>; 2] = [None, None];
    let mut was_live = [false; 2];
    let mut was_direct = [false; 2];
    let mut was_preview = [false; 2];
    let mut last_preview_size = [(0, 0); 2];
    let mut last_poke_ns = 0u64;
    let mut fps_window = Instant::now();
    let mut fps_frames = 0u32;
    let mut next_adapt = Instant::now();
    let mut render_failures = 0u64;
    let profile = super::frame_timings_enabled();

    loop {
        let Some(inner) = weak.upgrade() else { break };
        // Cada vuelta usa la GPU dentro del cerrojo de salida: con el proceso
        // terminando, el hilo se para sin tocarla (el controlador se desmonta).
        #[cfg(not(target_os = "macos"))]
        let Some(_gpu) = super::compositor::gpu_section() else {
            loop {
                std::thread::park();
            }
        };
        if !inner.running.load(Ordering::Relaxed) {
            break;
        }
        let begin = profile.then(Instant::now);
        let video = inner.video.lock().clone();
        let vertical = *inner.vertical.lock();
        let session = inner.render_session.lock().clone();
        let live = session.as_ref().map_or(&[None, None], |s| &s.encoders);
        let started = session.as_ref().map(|s| s.started);
        let any_live = live.iter().any(Option::is_some);
        let keep_display = any_live
            && last_slots.iter().any(|(key, _)| matches!(key, CaptureKey::Display { .. } | CaptureKey::Window(_)));
        if any_live != live_activity.is_some()
            || live_activity.as_ref().is_some_and(|a: &LiveActivity| a.keeps_display != keep_display)
        {
            // La nueva antes de soltar la anterior: el sistema no ve un hueco.
            let next = platform::autoreleasepool(|| any_live.then(|| LiveActivity::start(keep_display)));
            live_activity = next;
        }
        let now_ns = super::sys::now_ns();
        let preview_enabled =
            now_ns.saturating_sub(inner.preview_seen_ns.load(Ordering::Relaxed)) < PREVIEW_STALE_NS;
        if !preview_enabled && now_ns.saturating_sub(last_poke_ns) >= PREVIEW_POKE_NS {
            // Nadie está pintando el preview. Se avisa de vez en cuando: si la ventana
            // vuelve a ser visible, pintará, marcará `preview_seen` y se reanuda.
            last_poke_ns = now_ns;
            let _ = inner.preview_tx.try_send(());
        }
        #[cfg(not(windows))]
        inner.set_consuming(any_live || preview_enabled);

        if !any_live && !preview_enabled {
            #[cfg(windows)]
            {
                inner.set_consuming(false);
                if let Some(id) = shared_window.take() {
                    inner.switch_window_capture(Some(id), None, &video);
                }
            }
            // Nada que renderizar: ventana oculta y sin emisión. Un cambio de
            // escena termina igual, para cerrar las capturas de la anterior.
            if inner.transition_progress().1 {
                inner.sync_captures();
            }
            if was_live.contains(&true) || was_preview.contains(&true) {
                outputs = [None, None];
                twitch_outputs = [None, None];
                *inner.preview.lock() = [None, None];
                *inner.program_preview.lock() = [None, None];
                studio = [None, None];
                studio_scene = [None, None];
                was_studio = [false; 2];
                comps[0].clear_images();
                scenes = [None, None];
                outgoing = [None, None];
                last_slots = Arc::default();
                for comp in &mut comps {
                    comp.release_unused_pools(false, false);
                }
            }
            was_preview = [false; 2];
            was_live = [false; 2];
            was_direct = [false; 2];
            drop(inner);
            std::thread::sleep(Duration::from_millis(100));
            next = Instant::now();
            previous_tick = None;
            continue;
        }

        let fps = if any_live || !video.eco() { video.fps } else { video.fps.min(30) }.max(1);
        let interval = Duration::from_nanos(1_000_000_000 / fps as u64);
        let now = Instant::now();
        if started.is_some() && started != last_started {
            next = now;
            previous_tick = None;
            frame_index = 0;
            fps_window = now;
            fps_frames = 0;
        }
        last_started = started;
        if next > now {
            drop(inner);
            std::thread::sleep(next - now);
            continue;
        }
        let (index, tick, following) = super::sys::video_ticks(now, fps);
        next = following;
        if started.is_some_and(|start| tick < start) {
            continue;
        }
        let skipped = match previous_tick.replace((fps, index)) {
            Some((old_fps, last)) if old_fps == fps => index.saturating_sub(last + 1),
            _ => 0,
        };
        if skipped > 0 {
            inner.frames_lagged.fetch_add(skipped, Ordering::Relaxed);
        }
        frame_index += skipped;

        let (transition, transition_ended) = inner.transition_progress();
        if transition_ended {
            // Ya no hacen falta las capturas de la escena saliente.
            inner.sync_captures();
        }
        let version = inner.scene_version.load(Ordering::Acquire);
        let scene = inner.scene.lock().clone();
        let slots = inner.capture_slots.lock().clone();
        let slots_changed = !Arc::ptr_eq(&last_slots, &slots);
        last_slots = slots;
        let background_preview = inner.background_preview.load(Ordering::Relaxed);
        #[cfg(windows)]
        let pressure = platform::gpu_monitor::under_pressure();
        #[cfg(not(windows))]
        let pressure = false;
        #[cfg(windows)]
        let saving = {
            static SAVING: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
            let setting = *SAVING.get_or_init(|| match std::env::var("STREAMLET_GPU_ECO").as_deref() {
                Ok("1") => Some(true),
                Ok("0") => Some(false),
                _ => None,
            });
            preview_saving(setting, pressure)
        };
        for (key, slot) in last_slots.iter() {
            #[cfg(windows)]
            if matches!(key, CaptureKey::Window(_) | CaptureKey::Display { .. }) {
                slot.raw.background_only.store(saving && !any_live && background_preview, Ordering::Relaxed);
            }
            if !matches!(key, CaptureKey::Browser(_)) {
                slot.raw.present_through(tick + interval / 2);
            }
        }
        // El vertical sólo se puede ver si existe; si no queda ninguno, el principal.
        let mut preview_target = *inner.preview_canvases.lock();
        preview_target[ix(Canvas::Vertical)] &= vertical.is_some() || live[1].is_some();
        if preview_target == [false; 2] {
            preview_target[ix(Canvas::Main)] = true;
        }
        let preview_target = preview_target.map(|wanted| wanted && preview_enabled);
        let preview_due_now = preview_tick(any_live, video.eco(), background_preview, pressure, fps, frame_index);
        // Modo estudio: cada preview enseña la escena preparada y el del
        // programa va aparte (si es la misma escena, no hay modo estudio).
        let staged = inner.staged.lock().clone().filter(|s| s.id != scene.id);
        let in_studio = preview_target.map(|shown| shown && staged.is_some());
        let is_live = live.each_ref().map(Option::is_some);
        #[cfg(not(windows))]
        let direct_targets = [false; 2];
        #[cfg(windows)]
        let direct_targets = {
            let mut next_shared = None;
            // Una muestra por segundo al ocultarse mantiene una imagen
            // reciente para el respaldo. El programa sigue a su propia tasa.
            let due = if preview_target.contains(&true) {
                direct_preview_due(preview_due_now, background_preview, saving, pressure, fps, frame_index)
            } else if now >= next_hidden_sample {
                next_hidden_sample = now + Duration::from_secs(1);
                true
            } else {
                false
            };
            let direct: [bool; 2] = std::array::from_fn(|i| {
                let (Some((encoders, size)), Some(started)) = (&live[i], started) else { return false };
                let window = match encoders.as_slice() {
                    // WGC usa los fps del codificador. El divisor del compositor
                    // sólo se aplica al volver a la ruta común.
                    [(track, _, false)] if i == ix(Canvas::Main) && live[1].is_none()
                        && transition.is_none() && staged.is_none()
                        && direct_size(*size, track.output_size(), gpu_scale_enabled()) =>
                    {
                        direct_window(&scene, *size)
                    }
                    _ => None,
                };
                let mut direct = false;
                let handoff = shared_window.filter(|&id| {
                    window != Some(id) && scene.sources.iter().any(|s| s.visible &&
                        matches!(s.kind, SourceKind::Window { window_id, .. } if window_id == id))
                }).and_then(|id| last_slots.get(&CaptureKey::Window(id)).map(|slot| (id, &*slot.raw)));
                for (track, _, _) in encoders {
                    if track.drive_direct(window, started, handoff) {
                        direct = true;
                        if let Some(id) = window
                            && let Some(slot) = last_slots.get(&CaptureKey::Window(id))
                            && track.share_preview(&slot.raw, due)
                        {
                            next_shared = Some(id);
                        }
                    }
                }
                direct
            });
            inner.set_consuming(preview_enabled || (any_live && !direct[0]));
            // Una recarga puede sustituir la sesión sin cambiar el HWND.
            if shared_window != next_shared || (slots_changed && next_shared.is_some()) {
                inner.switch_window_capture(shared_window, next_shared, &video);
                shared_window = next_shared;
            }
            direct
        };
        let settings_changed = version != last_version;
        last_version = version;
        comps.iter_mut().for_each(|comp| comp.set_clock(tick));
        if settings_changed || transition_ended || was_live != is_live || was_preview != preview_target {
            let mut keep = HashMap::new();
            let sources = scene.sources.iter().chain(transition.iter().flat_map(|(from, _, _)| from.sources.iter()));
            for source in sources {
                let rasterized = rasterized(&source.kind);
                let visible = ((is_live[0] || preview_target[0]) && source.visible)
                    || ((is_live[1] || preview_target[1]) && source.layout(Canvas::Vertical).visible);
                *keep.entry(source.id).or_default() |= rasterized && visible;
            }
            let chat = inner.chat_highlight.lock().clone();
            let alert = inner.twitch_alert.lock().clone();
            for comp in &mut comps {
                comp.retain_sources(&keep, chat.clone());
                comp.set_twitch_alert(alert.clone());
            }
        }
        let chat_messages = inner.chat_messages.lock().clone();
        let feeds_changed = comps.each_mut().map(|comp| comp.update_feeds(&chat_messages, any_live));
        let preview_size = inner.preview_size.lock().map(|size| video.preview_size(size, any_live));
        let mut new_preview: [Option<PixelBuffer>; 2] = [None, None];

        let mut program = Duration::ZERO;
        let mut preview = Duration::ZERO;
        let mut submit = Duration::ZERO;

        // Sin este pool, los objetos autoliberados de CoreImage (y con ellos los
        // frames que referencian) se acumularían para siempre en este hilo.
        platform::autoreleasepool(|| {
            let wall_ms = crate::config::now_ms();
            enum Submitted {
                None,
                Program {
                    pending: super::compositor::PendingRender,
                    fallback_layers: Option<Vec<super::compositor::Layer>>,
                    wants_preview: bool,
                },
                ProgramFailed { wants_preview: bool },
                PreviewOnly(super::compositor::PendingRender),
            }
            let mut submitted: [Submitted; 2] = [Submitted::None, Submitted::None];

            // Fase 1: preparar y enviar (`commit`) ambos lienzos a Metal sin esperar,
            // de modo que la GPU encadene el vertical detrás del principal sin huecos.
            for canvas in Canvas::ALL {
                let i = ix(canvas);
                let encoder = &live[i];
                let shows_preview = preview_target[i];
                let direct = direct_targets[i];
                if was_live[i] != is_live[i] || was_preview[i] != shows_preview || was_direct[i] != direct {
                    comps[i].release_unused_pools(is_live[i] && !direct, shows_preview);
                }
                if (encoder.is_none() || direct) && !shows_preview {
                    outputs[i] = None;
                    twitch_outputs[i] = None;
                    scenes[i] = None;
                    outgoing[i] = None;
                    continue;
                }
                let size = match (encoder, canvas) {
                    (Some((_, size)), _) => *size,
                    (None, Canvas::Main) => (video.width, video.height),
                    (None, Canvas::Vertical) => match vertical {
                        Some(size) => size,
                        None => continue,
                    },
                };
                if direct {
                    outputs[i] = None;
                    twitch_outputs[i] = None;
                }
                let comp = &mut comps[i];
                comp.set_canvas(size.0, size.1);
                // Un codificador más pequeño que el lienzo (calidad rebajada)
                // recibe su copia ya reducida en la GPU.
                #[cfg(not(target_os = "macos"))]
                // MIDULIVE_GPU_SCALE=0 reduce en el procesador, como antes (para
                // comparar en el banco o si un controlador de la gráfica falla).
                comp.set_rendition(encoder.as_ref().filter(|_| !direct && gpu_scale_enabled()).and_then(|(encoders, _)| {
                    encoders.iter().map(|(e, _, _)| e.output_size()).find(|s| *s != (size.0 & !1, size.1 & !1))
                }));
                let refresh = slots_changed || scenes[i].as_ref().is_none_or(|s| s.size != size || !Arc::ptr_eq(&s.original, &scene));
                if refresh {
                    scenes[i] = Some(RenderScene::resolve(&scene, canvas, size, &last_slots));
                }
                let shown = scenes[i].as_mut().unwrap();
                let inputs_changed = shown.changed(wall_ms);
                let from = transition.as_ref().map(|(from, t, kind)| {
                    if slots_changed || outgoing[i].as_ref().is_none_or(|s| s.size != size || !Arc::ptr_eq(&s.original, from)) {
                        outgoing[i] = Some(RenderScene::resolve(from, canvas, size, &last_slots));
                    }
                    (outgoing[i].as_ref().unwrap(), *t, *kind)
                });
                let rerender = inputs_changed || refresh || settings_changed || transition_ended || from.is_some()
                    || was_live[i] != is_live[i] || (encoder.is_some() && !direct && outputs[i].is_none())
                    || comp.waiting_for_images() || comp.has_fresh_images()
                    || comp.animating() || comp.needs_chat_settle() || feeds_changed[i];
                let preview_changed = shows_preview && (!was_preview[i] || preview_size[i] != last_preview_size[i]);
                // En directo, con el modo ahorro, el preview se refresca a 30 fps
                // aunque el lienzo vaya a 60: la emisión no cambia.
                let wants_preview = shows_preview && (preview_changed || preview_due_now);
                // La descarga compartida ya se pidió al ritmo de la vista
                // previa. Al llegar se pinta sin esperar otro turno de 15 Hz.
                #[cfg(windows)]
                let wants_preview = if direct && shared_window.is_some() {
                    shows_preview && (preview_changed || rerender)
                } else {
                    wants_preview
                };
                if rerender || preview_changed {
                    // La rama D3D11 ya redujo la ventana y descargó BGRA para
                    // la interfaz. Evitar subirlo a wgpu y leerlo de vuelta.
                    // Resolver las capas conserva los tamaños del editor.
                    #[cfg(windows)]
                    if direct && shared_window.is_some() && wants_preview && reuse_window_preview {
                        let target = Target::Preview(preview_size[i].0, preview_size[i].1);
                        comp.take_twitch_layers();
                        let mut layers = shown.layers(comp, wall_ms);
                        on_top_in_preview(comp, target, &mut layers);
                        if let Some(frame) = super::compositor::Layer::window_preview(&layers, size) {
                            if !reusing_preview {
                                comp.release_unused_pools(false, false);
                                log::info!("Previa D3D11 compartida sin recomposición: {}×{}", frame.width(), frame.height());
                            }
                            reusing_preview = true;
                            new_preview[i] = Some(frame);
                        } else {
                            reusing_preview = false;
                            if let Some(pending) = comp.submit_frame(&layers, target, None) {
                                submitted[i] = Submitted::PreviewOnly(pending);
                            }
                        }
                        continue;
                    }
                    if encoder.is_some() && !direct {
                        if rerender {
                            // VT retiene los frames en vuelo. Suelta nuestra referencia antes de
                            // pedir otro IOSurface para que el pool pueda volver a usarlo.
                            outputs[i] = None;
                            twitch_outputs[i] = None;
                            // Con una alerta de Twitch, el preview sale de la copia que la lleva.
                            let scaled = (wants_preview && !comp.shows_twitch_alert()).then_some(preview_size[i]);
                            let enqueued = time_stage(profile, &mut program, || {
                                submit_scene(comp, shown, from, wall_ms, Target::Program, scaled)
                            });
                            submitted[i] = match enqueued {
                                Some((pending, fallback_layers)) => {
                                    Submitted::Program { pending, fallback_layers, wants_preview }
                                }
                                None => Submitted::ProgramFailed { wants_preview },
                            };
                        } else if wants_preview && let Some(out) = shown_output(&twitch_outputs[i], &outputs[i]) {
                            let (w, h) = preview_size[i];
                            let layer = comp.full_layer(out.clone(), 1.0);
                            if let Some(pending) = time_stage(profile, &mut preview, || {
                                comp.submit_frame(&[layer], Target::Preview(w, h), None)
                            }) {
                                submitted[i] = Submitted::PreviewOnly(pending);
                            }
                        }
                    } else if !direct || wants_preview {
                        outputs[i] = None;
                        twitch_outputs[i] = None;
                        let target = Target::Preview(preview_size[i].0, preview_size[i].1);
                        if let Some((pending, _)) = time_stage(profile, &mut preview, || {
                            submit_scene(comp, shown, from, wall_ms, target, None)
                        }) {
                            submitted[i] = Submitted::PreviewOnly(pending);
                        }
                    }
                }
            }

            // Los GOP empiezan en ticks que reciben todos los codificadores de
            // ambos lienzos (mcm de sus divisores): las calidades de Twitch
            // pueden repartirse entre los dos.
            let align = live.iter().flatten().flat_map(|(encoders, _)| encoders)
                .fold(1u64, |acc, (_, d, _)| lcm(acc, u64::from((*d).max(1))));
            // Fase 2: esperar la finalización en GPU y enviar las salidas a VideoToolbox.
            for (canvas, sub) in Canvas::ALL.into_iter().zip(submitted) {
                let i = ix(canvas);
                let encoder = &live[i];
                let comp = &mut comps[i];
                match sub {
                    Submitted::None => {}
                    Submitted::Program { pending, fallback_layers, wants_preview } => {
                        let completed = time_stage(profile, &mut program, || comp.complete_render(pending))
                            .or_else(|| {
                                fallback_layers.and_then(|layers| {
                                    time_stage(profile, &mut program, || {
                                        comp.render(&layers, Target::Program).map(|f| (f, None))
                                    })
                                })
                            });
                        if let Some((output, scaled)) = completed {
                            outputs[i] = Some(output);
                            new_preview[i] = scaled;
                        } else {
                            render_failures += 1;
                            if render_failures.is_power_of_two() {
                                log::warn!("La composición del lienzo {canvas:?} falló ({render_failures} veces)");
                            }
                        }
                        // Lo que sólo va a Twitch, encima de la salida común y en otro
                        // buffer: los demás destinos y la grabación no lo reciben.
                        let twitch = comp.take_twitch_layers();
                        let for_twitch = encoder.as_ref().is_some_and(|(encoders, _)| encoders.iter().any(|e| e.2));
                        if let (Some(twitch), Some(out)) = (twitch, &outputs[i])
                            && (wants_preview || (for_twitch && !twitch.preview_only))
                        {
                            let mut layers = Vec::with_capacity(twitch.layers.len() + 1);
                            layers.push(comp.full_layer(out.clone(), 1.0));
                            layers.extend(twitch.layers);
                            let scaled = wants_preview.then_some(preview_size[i]);
                            let variant = time_stage(profile, &mut program, || {
                                comp.render_frame(&layers, Target::Program, scaled)
                            });
                            if let Some((variant, scaled)) = variant {
                                twitch_outputs[i] = Some((variant, twitch.preview_only));
                                new_preview[i] = scaled.or(new_preview[i].take());
                            }
                        }
                        if wants_preview && new_preview[i].is_none() && let Some(out) = shown_output(&twitch_outputs[i], &outputs[i]) {
                            let (w, h) = preview_size[i];
                            new_preview[i] = time_stage(profile, &mut preview, || comp.render_preview_from_output(out, w, h));
                        }
                    }
                    Submitted::ProgramFailed { wants_preview } => {
                        render_failures += 1;
                        if render_failures.is_power_of_two() {
                            log::warn!("La composición del lienzo {canvas:?} falló ({render_failures} veces)");
                        }
                        comp.take_twitch_layers();
                        if wants_preview && let Some(out) = shown_output(&twitch_outputs[i], &outputs[i]) {
                            let (w, h) = preview_size[i];
                            new_preview[i] = time_stage(profile, &mut preview, || comp.render_preview_from_output(out, w, h));
                        }
                    }
                    Submitted::PreviewOnly(pending) => {
                        new_preview[i] = time_stage(profile, &mut preview, || {
                            comp.complete_render(pending).map(|(frame, _)| frame)
                        });
                    }
                }
                if let (Some((encoders, _)), Some(out), Some(started)) = (encoder, &outputs[i], started) {
                    let pts = tick.saturating_duration_since(started).as_millis() as u64;
                    let tick = FrameTick { index: frame_index, fps, align };
                    let twitch = match &twitch_outputs[i] {
                        Some((variant, false)) => variant,
                        _ => out,
                    };
                    time_stage(profile, &mut submit, || {
                        for (encoder, divisor, for_twitch) in encoders {
                            let divisor = (*divisor).max(1) as u64;
                            if frame_index.is_multiple_of(divisor) {
                                let frame = if *for_twitch { twitch } else { out };
                                encoder.encode_at(frame, pts, frame_duration_ms(frame_index, fps, divisor), tick);
                            }
                        }
                    });
                }
            }
        });

        #[cfg(windows)]
        if !direct_targets[0] || shared_window.is_none() || !preview_target[0] {
            reusing_preview = false;
        }
        if transition_ended {
            for comp in &comps {
                comp.finish_transition();
            }
        }
        // Modo estudio: lo que pintó el programa va a su sitio y el preview
        // enseña la escena preparada.
        let mut new_program: [Option<PixelBuffer>; 2] = [None, None];
        for canvas in Canvas::ALL {
            let i = ix(canvas);
            let Some(staged) = staged.as_ref().filter(|_| in_studio[i]) else {
                if was_studio[i] {
                    // Al salir, el preview vuelve a ser el programa (aunque no
                    // cambie y no se vuelva a pintar) y se suelta lo demás.
                    let program = inner.program_preview.lock()[i].take();
                    new_preview[i] = new_preview[i].take().or(program);
                    studio[i] = None;
                    studio_scene[i] = None;
                }
                continue;
            };
            let entered = !was_studio[i];
            new_program[i] = new_preview[i].take();
            if entered && new_program[i].is_none() {
                // El programa puede no volver a pintarse: su último preview.
                new_program[i] = inner.preview.lock()[i].clone();
            }
            let size = match (canvas, &live[i]) {
                (_, Some((_, size))) => *size,
                (Canvas::Main, None) => (video.width, video.height),
                (Canvas::Vertical, None) => match vertical {
                    Some(size) => size,
                    None => continue,
                },
            };
            let comp = studio[i].get_or_insert_with(|| Compositor::new(metal.clone()));
            comp.set_clock(tick);
            comp.set_canvas(size.0, size.1);
            if entered || settings_changed {
                let keep = staged
                    .sources
                    .iter()
                    .map(|source| (source.id, rasterized(&source.kind) && source.layout(canvas).visible))
                    .collect::<HashMap<_, _>>();
                comp.retain_sources(&keep, inner.chat_highlight.lock().clone());
                comp.set_twitch_alert(inner.twitch_alert.lock().clone());
            }
            let refresh = slots_changed
                || studio_scene[i].as_ref().is_none_or(|s| s.size != size || !Arc::ptr_eq(&s.original, staged));
            if refresh {
                studio_scene[i] = Some(RenderScene::resolve(staged, canvas, size, &last_slots));
            }
            let shown = studio_scene[i].as_mut().unwrap();
            let wall_ms = crate::config::now_ms();
            let feeds = comp.update_feeds(&chat_messages, any_live);
            studio_dirty[i] |= shown.changed(wall_ms) || refresh || settings_changed || entered
                || comp.waiting_for_images() || comp.has_fresh_images() || comp.animating()
                || comp.needs_chat_settle() || feeds;
            let resized = preview_size[i] != last_preview_size[i];
            if (studio_dirty[i] && preview_due_now) || resized {
                studio_dirty[i] = false;
                let (w, h) = preview_size[i];
                new_preview[i] = platform::autoreleasepool(|| {
                    let (pending, _) = submit_scene(comp, shown, None, wall_ms, Target::Preview(w, h), None)?;
                    comp.complete_render(pending).map(|(frame, _)| frame)
                });
            }
        }
        // También hay que avisar a la interfaz si sólo cambió lo del programa.
        let program_updated = new_program.iter().any(Option::is_some) || in_studio != was_studio;
        {
            let mut program = inner.program_preview.lock();
            for i in 0..2 {
                if !in_studio[i] {
                    program[i] = None;
                } else if let Some(frame) = new_program[i].take() {
                    program[i] = Some(frame);
                }
            }
        }
        was_studio = in_studio;
        let preview_removed = [0, 1].map(|i| was_preview[i] && !preview_target[i]);
        last_preview_size = preview_size;
        was_preview = preview_target;
        was_live = is_live;
        was_direct = direct_targets;
        if transition.is_none() {
            outgoing = [None, None];
        }
        *inner.chat_rects.lock() = comps.each_ref().map(|comp| comp.chat_rect);
        let mut sizes_changed = comps.each_mut().map(Compositor::take_sizes_changed).contains(&true);
        sizes_changed |= studio.iter_mut().flatten().any(Compositor::take_sizes_changed);
        if sizes_changed {
            let mut merged: HashMap<u64, (f32, f32)> = HashMap::new();
            // Las del programa mandan sobre las de la escena preparada.
            for comp in studio.iter().flatten().chain(comps.iter().rev()) {
                merged.extend(comp.native_sizes.iter().map(|(k, v)| (*k, *v)));
            }
            let mut sizes = inner.native_sizes.lock();
            if *sizes != merged {
                *sizes = merged;
            }
        }
        if program_updated && !preview_removed.contains(&true) && new_preview.iter().all(Option::is_none) {
            let _ = inner.preview_tx.try_send(());
        }
        if preview_removed.contains(&true) || new_preview.iter().any(Option::is_some) {
            let mut stored = inner.preview.lock();
            for ((slot, preview), removed) in stored.iter_mut().zip(new_preview).zip(preview_removed) {
                if removed || preview.is_some() {
                    *slot = preview;
                }
            }
            drop(stored);
            let _ = inner.preview_tx.try_send(());
        }

        frame_index += 1;
        fps_frames += 1;
        let elapsed = fps_window.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let fps_now = fps_frames as f32 / elapsed.as_secs_f32();
            inner.render_fps_x100.store((fps_now * 100.0) as u32, Ordering::Relaxed);
            fps_window = Instant::now();
            fps_frames = 0;
        }
        let now = Instant::now();
        if any_live && now >= next_adapt {
            next_adapt = now + ADAPT_INTERVAL;
            let _ = adapt_tx.try_send(());
        }
        if let Some(begin) = begin {
            let end = Instant::now();
            let total = end.saturating_duration_since(begin);
            let other = total.saturating_sub(program).saturating_sub(preview).saturating_sub(submit);
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            super::perf::record(super::perf::FrameSample {
                total_ms: ms(total) as f32,
                program_ms: ms(program) as f32,
                late: end.saturating_duration_since(tick) > interval,
            });
            if super::perf::log_each_frame() {
                log::info!(
                    "frame live={is_live:?} saltados={skipped} programa={:.2} preview={:.2} envío_vt={:.2} otros={:.2} total={:.2} margen={:.2} ms",
                    ms(program),
                    ms(preview),
                    ms(submit),
                    ms(other),
                    ms(total),
                    ms(interval) - ms(end.saturating_duration_since(tick)),
                );
            }
        }
    }
    // Suelta la GPU con el cerrojo de salida (ver `compositor::gpu_section`):
    // si el proceso ya está terminando, no se toca y el hilo se queda parado.
    #[cfg(not(target_os = "macos"))]
    match super::compositor::gpu_section() {
        Some(_gpu) => drop((outgoing, scenes, comps)),
        None => {
            std::mem::forget((outgoing, scenes, comps));
            loop {
                std::thread::park();
            }
        }
    }
}

#[cfg(test)]
#[test]
fn recording_quality_uses_dedicated_high_bitrate_encoder_and_releases_cleanly() {
    use crate::config::{RecordCodec, RecordQuality};
    let files = tempfile::tempdir().unwrap();
    for (codec, expected_kind) in [
        (RecordCodec::Hevc, EncoderKind::HevcHardware),
        (RecordCodec::H264, EncoderKind::H264Hardware),
    ] {
        let mut cfg = Config::default();
        cfg.audio.mic_enabled = false;
        cfg.audio.system_enabled = false;
        cfg.video.width = 1280;
        cfg.video.height = 720;
        cfg.video.fps = 30;
        cfg.output.video_bitrate_kbps = 2500;
        cfg.output.record_dir = files.path().to_str().unwrap().to_owned();
        cfg.output.record_quality = RecordQuality::High;
        cfg.output.record_codec = codec;

        let (engine, _preview) = Engine::new(&cfg);
        let path = engine.start_record(&cfg).unwrap();
        {
            let guard = engine.inner.session.lock();
            let session = guard.as_ref().unwrap();
            assert!(session.pipelines[0].is_none(), "no crea pipeline de emisión sólo por grabar");
            let rec = session.recording.as_ref().expect("codificador dedicado de grabación");
            assert_eq!(rec.kind, expected_kind);
            assert_eq!(rec.info.hevc, codec == RecordCodec::Hevc);
            assert_eq!(rec.info.video_kbps, RecordQuality::High.bitrate_kbps(1280, 720, 30).unwrap());
            assert!(rec.info.video_kbps > cfg.output.video_bitrate_kbps);
            assert!(rec.governor.is_none(), "el bitrate dinámico de red no debe degradar la grabación");
        }
        let stats = engine.stats();
        assert!(stats.encoders.iter().any(|e| e.detail.as_deref() == Some("Grabación") && e.kind == expected_kind));
        std::thread::sleep(Duration::from_millis(200));
        engine.stop_record();
        engine.wait_for_outputs();
        assert!(engine.inner.session.lock().is_none(), "al parar la grabación se suelta la sesión");
        assert!(engine.stats().record_error.is_none());
        assert!(path.metadata().unwrap().len() > 0);
        engine.shutdown();
    }
}

#[cfg(test)]
#[test]
#[ignore = "50 ciclos con codificación de hardware, MP4 y RTMP local"]
fn repeated_publications_release_native_sessions() {
    use crate::config::Platform;
    let files = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    cfg.output.record_dir = files.path().to_str().unwrap().to_owned();
    let mut destination = Destination::new(Platform::Custom);
    destination.key = "selftest".into();
    destination.enabled = true;
    cfg.destinations = vec![destination];
    let (engine, _preview) = Engine::new(&cfg);
    for _ in 0..50 {
        let (port, received) = fake_server();
        cfg.destinations[0].server = format!("rtmp://127.0.0.1:{port}/live");
        let recording = engine.start_record(&cfg).unwrap();
        engine.start_stream(&cfg).unwrap();
        let (encoder, hub) = {
            let guard = engine.inner.session.lock();
            let pipeline = guard.as_ref().unwrap().pipelines[0].as_ref().unwrap();
            (Arc::downgrade(&pipeline.encoder), Arc::downgrade(&pipeline.hub))
        };
        let mut media = [false; 2];
        let deadline = Instant::now() + Duration::from_secs(5);
        while !media.iter().all(|seen| *seen) {
            let m = received.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
            if m.payload.get(1) == Some(&1) {
                media[0] |= m.type_id == 9;
                media[1] |= m.type_id == 8;
            }
        }
        engine.stop_stream();
        engine.stop_record();
        engine.wait_for_outputs();
        assert!(engine.stats().record_error.is_none());
        assert!(recording.metadata().unwrap().len() > 0);
        // El compositor puede conservar el último snapshot hasta su siguiente tick.
        let deadline = Instant::now() + Duration::from_secs(2);
        while encoder.strong_count() != 0 || hub.strong_count() != 0 {
            assert!(Instant::now() < deadline, "la sesión detenida aún retiene el codificador o sus salidas");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    engine.shutdown();
}

#[cfg(test)]
#[test]
fn only_visible_inputs_and_completed_masks_invalidate_each_canvas() {
    use super::sys::{BufferPool, ColorMatrix};
    #[cfg(target_os = "macos")]
    use objc2_core_video::kCVPixelFormatType_32BGRA;
    #[cfg(not(target_os = "macos"))]
    use platform::cv::format::BGRA as kCVPixelFormatType_32BGRA;

    let size = (1280, 720);
    let mut scene = Scene::new("Captura compartida");
    let mut raw = Source::new("Original", SourceKind::Window { window_id: 1, title: String::new() }, size);
    let mut masked = Source::new("Recortada", raw.kind.clone(), size);
    let mut hidden = raw.layout(Canvas::Main);
    hidden.visible = false;
    raw.set_layout(Canvas::Vertical, hidden);
    masked.effects.remove_background = true;
    masked.set_layout(Canvas::Vertical, masked.layout(Canvas::Main));
    masked.visible = false;
    scene.sources.extend([raw, masked]);
    let scene = Arc::new(scene);
    let raw = Arc::<FrameSlot>::default();
    let mask = Arc::<MaskedSlot>::default();
    let slots = HashMap::from([(CaptureKey::Window(1), CaptureSlot { raw: raw.clone(), mask: Some(mask.clone()) })]);
    let mut main = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    let mut vertical = RenderScene::resolve(&scene, Canvas::Vertical, size, &slots);
    let frame = BufferPool::new(16, 16, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709).unwrap().next().unwrap();
    raw.publish(frame.clone());
    assert!(main.changed(0) && vertical.changed(0), "hasta la primera máscara ambos usan el original");
    assert!(!main.changed(0) && !vertical.changed(0));
    mask.publish(frame.clone(), frame.clone());
    assert!(!main.changed(0) && vertical.changed(0));
    raw.publish(frame.clone());
    assert!(main.changed(0) && !vertical.changed(0));
    mask.publish(frame.clone(), frame);
    assert!(!main.changed(0) && vertical.changed(0));
}

#[cfg(test)]
#[test]
fn covered_capture_only_invalidates_on_resize_and_resumes_on_reveal() {
    use super::sys::{BufferPool, ColorMatrix};
    #[cfg(target_os = "macos")]
    use objc2_core_video::kCVPixelFormatType_32BGRA;
    #[cfg(not(target_os = "macos"))]
    use platform::cv::format::BGRA as kCVPixelFormatType_32BGRA;

    let size = (128, 72);
    let mut scene = Scene::new("Cartela sobre vídeo");
    scene.sources.push(Source::new("Vídeo", SourceKind::Window { window_id: 1, title: String::new() }, size));
    scene.sources.push(Source::new("Cartela", SourceKind::Color { rgb: 0 }, size));
    let raw = Arc::<FrameSlot>::default();
    let slots = HashMap::from([(CaptureKey::Window(1), CaptureSlot { raw: raw.clone(), mask: None })]);
    let mut scene = Arc::new(scene);
    let mut render = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    let frame = |w| BufferPool::new(w, 16, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709).unwrap().next().unwrap();
    raw.publish(frame(16));
    assert!(render.changed(0));
    raw.publish(frame(16));
    assert!(!render.changed(0));
    raw.publish(frame(24));
    assert!(render.changed(0), "el editor recibe los cambios de tamaño");
    Arc::make_mut(&mut scene).sources[1].opacity = 0.99;
    let mut render = RenderScene::resolve(&scene, Canvas::Main, size, &slots);
    assert!(render.changed(0));
    raw.publish(frame(24));
    assert!(render.changed(0), "la transparencia vuelve a mostrar la captura");
}

#[cfg(test)]
#[test]
fn frame_grid_recovers_after_a_stall_without_losing_phase() {
    for fps in [24, 30, 60] {
        let (_, _, start) = super::sys::video_ticks(Instant::now(), fps);
        let (idx, current, next) = super::sys::video_ticks(start, fps);
        assert_eq!(current, start);
        assert_eq!(super::sys::video_ticks(next - Duration::from_nanos(1), fps).0, idx);
        let hour = Duration::from_secs(3600);
        assert_eq!(super::sys::video_ticks(start + hour, fps), (idx + 3600 * u64::from(fps), start + hour, next + hour));
    }
}

#[cfg(test)]
mod governor_tests {
    use super::{ADAPT_INTERVAL, Governor, QueueSample, WARMUP};
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    fn sample(fill: f32, overflows: u64, video_bytes: u64) -> QueueSample {
        QueueSample { id: 1, fill, overflows, video_bytes, ..Default::default() }
    }

    #[test]
    fn delayed_writes_only_cut_with_a_growing_queue_on_both_destinations() {
        let start = Instant::now();
        let at = |tick| start + ADAPT_INTERVAL * tick;
        let slow = |id, age_ms, fill| QueueSample { id, age_ms, fill, tcp_pressure: true, ..Default::default() };
        let mut g = Governor::new(4500, 1);
        assert_eq!(g.step(&[slow(1, 150, 0.0), slow(2, 150, 0.0)], 4500, start), None);
        assert_eq!(g.step(&[slow(1, 500, 0.0), slow(2, 500, 0.0)], 4500, at(1)), None);
        assert_eq!(g.step(&[slow(1, 150, 0.06), QueueSample { id: 2, ..sample(0.0, 0, 50_000) }], 4500, at(2)), None);
        assert_eq!(g.step(&[slow(1, 225, 0.08), slow(2, 150, 0.06)], 4500, at(3)), None);
        let next = g.step(&[slow(1, 260, 0.09), slow(2, 225, 0.08)], 4500, at(4));
        assert!(next.is_some_and(|value| value < 4500));
        assert!(g.seen.why().contains("presión TCP"));
    }

    #[test]
    fn multi_stream_probes_only_when_both_destinations_can_keep_up() {
        let start = Instant::now();
        let mut g = Governor::new(5000, 1);
        g.started = Some(start);
        g.last_cut = Some(start + WARMUP);
        g.last_change = g.last_cut;
        g.failed_at = Some(5000);
        let mut up = None;
        for i in 0..=52u32 {
            let bytes = u64::from(i) * 100_000;
            let first = sample(0.0, 0, bytes);
            let other = QueueSample { id: 2, video_bytes: if i < 16 { 0 } else { bytes - 1_500_000 },
                fill: if (16..24).contains(&i) { 0.1 } else { 0.0 }, ..Default::default() };
            if let Some(next) = g.step(&[first, other], 3000, start + WARMUP + ADAPT_INTERVAL * i) {
                up = Some((i, next));
                break;
            }
        }
        assert_eq!(up, Some((36, 3500)));
    }

    // En la prueba de Fortnite, el primer intento de recuperar calidad llegó
    // a 3487 kbps antes de otro atasco. La última bajada dejó el vídeo en 1530.
    fn after_failed_probe(start: Instant) -> Governor {
        let mut g = Governor::new(4500, 1);
        g.started = Some(start - WARMUP);
        g.raised_since_cut = true;
        g.remember_cut(3487, false, start);
        g.last_change = Some(start);
        g
    }

    #[test]
    fn sustained_delivery_after_a_failed_probe_restores_quality_in_small_steps() {
        for destinations in 1..=2 {
            let start = Instant::now() + WARMUP;
            let mut g = after_failed_probe(start);
            let mut current = 1530u32;
            let mut bytes = 0;
            let mut last_raise = None;
            for tick in 0..=140 {
                bytes += u64::from(current) * 250 / 8;
                let both = [sample(0.0, 0, bytes), QueueSample { id: 2, ..sample(0.0, 0, bytes) }];
                if let Some(next) = g.step(&both[..destinations], current, start + ADAPT_INTERVAL * tick) {
                    assert!(tick >= 40, "respeta la calma inicial tras el segundo atasco");
                    assert!(last_raise.is_none_or(|last: u32| tick - last >= 12));
                    assert!(next > current && next <= current + 450);
                    last_raise = Some(tick);
                    current = next;
                }
            }
            assert_eq!(current, 4500, "tras 35 s con {destinations} destino(s) al día");
        }
    }

    #[test]
    fn repeated_setbacks_require_a_longer_stable_interval_before_another_probe() {
        // Una sola salida a 1900 kbps volvió a atascarse a 1710. No conviene
        // repetir el sondeo enseguida ni quedarse un minuto entero a 1539.
        let start = Instant::now() + WARMUP;
        let mut g = Governor::new(1900, 1);
        g.started = Some(start - WARMUP);
        g.repeats = 3;
        g.raised_since_cut = true;
        g.remember_cut(1710, false, start);
        g.last_change = Some(start);
        let mut current = 1282u32;
        let mut bytes = 0;
        let mut plateau = None;
        for tick in 0..=220 {
            bytes += u64::from(current) * 250 / 8;
            if let Some(next) = g.step(&[sample(0.0, 0, bytes)], current, start + ADAPT_INTERVAL * tick) {
                if next == 1539 { plateau = Some(tick); }
                if next > 1539 {
                    assert!(tick - plateau.expect("primero vuelve al margen seguro") >= 120);
                }
                current = next;
            }
        }
        assert_eq!(current, 1900, "recupera la calidad tras un tramo estable");
    }

    #[test]
    fn retry_keeps_the_safety_hold_without_continuous_delivery_to_every_destination() {
        for case in ["slow", "bursts", "tcp", "loss", "reconnect"] {
            let start = Instant::now() + WARMUP;
            let mut g = after_failed_probe(start);
            g.lost_since_cut = case == "loss";
            let mut current = 2688u32;
            let (mut bytes, mut other) = (0, 0);
            for tick in 0..=160 {
                let step = u64::from(current) * 250 / 8;
                bytes += step;
                let mut second = QueueSample { id: 2, ..Default::default() };
                other += match case {
                    "slow" if current == 3138 => step / 2,
                    "bursts" if current == 3138 => if tick % 4 == 0 { 4 * step } else { 0 },
                    "tcp" if current == 3138 => { second.tcp_pressure = tick % 12 == 0; step }
                    "reconnect" if tick >= 44 => { second.id += u64::from(tick / 24); step }
                    _ => step,
                };
                second.video_bytes = other;
                let pair = [sample(0.0, 0, bytes), second];
                if let Some(next) = g.step(&pair, current, start + ADAPT_INTERVAL * tick) {
                    current = next;
                }
                assert!(current <= 3138, "{case} superó el margen tras {tick} muestras");
            }
            assert_eq!(current, 3138, "{case} llegó al 90 % del nivel que falló");
        }
    }

    /// El registro dice por qué bajó: sin eso no se sabe si hacía falta.
    #[test]
    fn probes_the_last_ten_percent_only_with_recent_delivery_and_a_clear_queue() {
        let start = Instant::now();
        let mut g = Governor::new(2800, 1);
        g.failed_at = Some(2800);
        g.raised_since_cut = true;
        g.last_change = Some(start);
        let mut bytes = 0;
        let mut current = 2520;
        let mut changes = vec![];
        for i in 0..=160 {
            // Quince segundos de cola vacía sin enviar nada, otro atasco
            // pequeño y al final un periodo estable con caudal suficiente.
            if i > 60 { bytes += 78_750; }
            let fill = if i == 72 { 0.08 } else { 0.0 };
            if let Some(next) = g.step(&[sample(fill, 0, bytes)], current, start + ADAPT_INTERVAL * i) {
                changes.push((i, next));
                current = next;
            }
        }
        assert_eq!(changes, [(133, 2660), (153, 2800)]);
    }

    #[test]
    fn a_repeated_cut_keeps_the_full_safety_hold() {
        let start = Instant::now();
        let mut g = Governor::new(2800, 1);
        g.failed_at = Some(2800);
        g.repeats = 1;
        g.last_change = Some(start);
        for i in 0..240 {
            let s = sample(0.0, 0, u64::from(i) * 78_750);
            assert_eq!(g.step(&[s], 2520, start + ADAPT_INTERVAL * i), None);
        }
    }

    #[test]
    fn the_early_probe_waits_after_a_loss_or_a_destination_change() {
        for loss in [false, true] {
            let start = Instant::now();
            let mut g = Governor::new(2800, 1);
            g.failed_at = Some(2800);
            g.last_change = Some(start);
            let ticks = if loss { 110 } else { 100 };
            for i in 0..ticks {
                let mut s = sample(0.0, u64::from(loss && i >= 42), u64::from(i) * 78_750);
                if !loss && i >= 42 { s.id = 2; }
                let change = g.step(&[s], 2520, start + ADAPT_INTERVAL * i);
                if loss && i == 42 {
                    assert!(change.is_some_and(|v| v < 2520));
                } else {
                    assert_eq!(change, None);
                }
            }
        }
    }

    #[test]
    fn isolated_mild_queue_spikes_do_not_cut_bitrate() {
        let mut g = Governor::new(1000, 1);
        let start = Instant::now();
        for (i, fill) in [0.0, 0.11, 0.18, 0.05, 0.0].into_iter().enumerate() {
            let sample = sample(fill, 0, i as u64 * 20_000);
            assert_eq!(g.step(&[sample], 1000, start + ADAPT_INTERVAL * i as u32), None);
        }
        for i in 5..=12 {
            assert_eq!(g.step(&[sample(0.0, 0, i * 20_000)], 1000, start + ADAPT_INTERVAL * i as u32), None);
        }
        for i in 13..=15 {
            let cut = g.step(&[sample(0.20, 0, i * 20_000)], 1000, start + ADAPT_INTERVAL * i as u32);
            assert_eq!(cut, (i == 15).then_some(750));
        }
    }

    #[test]
    fn a_queue_sending_at_target_does_not_pay_the_margin_twice() {
        let start = Instant::now() + WARMUP;
        let mut g = Governor::new(1000, 1);
        g.started = Some(start - WARMUP);
        for i in 0..12 {
            let s = sample(0.30, 0, i * 31_250);
            assert_eq!(g.step(&[s], 1000, start + ADAPT_INTERVAL * i as u32), None);
        }
        let loss = sample(0.30, 1, 12 * 31_250);
        assert_eq!(g.step(&[loss], 1000, start + ADAPT_INTERVAL * 12), Some(750));
    }

    #[test]
    fn a_cut_tells_what_it_saw() {
        let start = Instant::now() + WARMUP;
        let mut g = Governor::new(6000, 1);
        g.started = Some(start - WARMUP);
        g.step(&[sample(0.0, 0, 0)], 6000, start);
        g.step(&[sample(0.3, 0, 100_000)], 6000, start + ADAPT_INTERVAL);
        assert_eq!(g.step(&[sample(0.4, 0, 225_000)], 6000, start + ADAPT_INTERVAL * 2), Some(3240));
        assert_eq!(g.seen.why(), "cola 40 %, salían 3600 kbps");
        g.step(&[sample(0.8, 2, 225_000)], 3240, start + ADAPT_INTERVAL * 4);
        assert_eq!(g.seen.why(), "cola 80 %, salían 1800 kbps, con descartes");
    }

    /// Muestras de dos emisiones de prueba a Twitch, justo antes de bajar (una
    /// cada 267 ms). El vídeo sale a golpes: en la última sólo salieron unos
    /// 1300 kbps, pero en dos segundos la conexión daba 2000 y 2300. Se
    /// bajaba a 1152 y 1256, y luego se tardaba en volver.
    #[test]
    fn a_cut_goes_to_what_the_link_really_gives() {
        let jams: [(&[(f32, u64)], std::ops::RangeInclusive<u32>); 2] = [
            (&[(0.066, 19838041), (0.059, 19941471), (0.100, 19994918), (0.094, 20103983), (0.106, 20172092), (0.100, 20277722),
               (0.116, 20345865), (0.131, 20412621), (0.147, 20478816), (0.141, 20592830), (0.156, 20669606), (0.188, 20716245)], 1950..=2300),
            (&[(0.009, 9056768), (0.038, 9108474), (0.050, 9181135), (0.094, 9219497), (0.106, 9291211), (0.147, 9327471),
               (0.138, 9400863), (0.053, 9488868), (0.034, 9551529), (0.084, 9591305), (0.122, 9708568), (0.172, 9751105)], 1650..=2000),
        ];
        for (samples, expected) in jams {
            let start = Instant::now();
            let mut g = Governor::new(2800, 1);
            g.started = Some(start);
            let cut = samples.iter().enumerate().find_map(|(i, (fill, bytes))| {
                g.step(&[sample(*fill, 0, *bytes)], 2800, start + WARMUP + Duration::from_micros(266_700) * i as u32)
            });
            assert!(cut.is_some_and(|kbps| expected.contains(&kbps)), "{cut:?}, se esperaba {expected:?}: {}", g.seen.why());
        }
    }

    /// Veinte segundos a 2800 kbps sin cola; devuelve el instante y los bytes.
    fn steady(g: &mut Governor, start: Instant) -> (Instant, u64) {
        for tick in 0..80u32 {
            assert_eq!(g.step(&[sample(0.0, 0, u64::from(tick) * 87_500)], 2800, start + ADAPT_INTERVAL * tick), None);
        }
        (start + ADAPT_INTERVAL * 79, 79 * 87_500)
    }

    /// El PC se quedó parado a ratos en una emisión de prueba: entre paradas
    /// se codificaban de golpe las imágenes atrasadas y la cola se llenaba.
    /// Se tomó por la conexión y se bajó a 300 kbps. Horas y cola reales.
    #[test]
    fn a_frozen_pc_is_not_a_link_failure() {
        let mut g = Governor::new(2800, 1);
        let (mut now, mut bytes) = steady(&mut g, Instant::now());
        for (gap_ms, fill, sent) in [(1822, 0.0, 24_000), (1569, 0.30, 30_500), (632, 0.63, 25_000), (2139, 0.73, 26_000),
                                     (1754, 0.35, 404_000), (1033, 0.72, 20_000), (250, 0.92, 19_500), (250, 0.0, 409_000)] {
            now += Duration::from_millis(gap_ms);
            bytes += sent;
            assert_eq!(g.step(&[sample(fill, 0, bytes)], 2800, now), None, "cola {fill} tras {gap_ms} ms");
        }
        for _ in 0..40 {
            now += ADAPT_INTERVAL;
            bytes += 87_500;
            assert_eq!(g.step(&[sample(0.0, 0, bytes)], 2800, now), None);
        }
    }

    /// Tras una parada, una conexión que de verdad no da más sigue bajando la
    /// calidad: enseguida si se pierden imágenes y, si no, al poder medirla.
    #[test]
    fn a_bad_link_after_a_freeze_still_lowers_the_bitrate() {
        let mut g = Governor::new(2800, 1);
        let (at, bytes) = steady(&mut g, Instant::now());
        let at = at + Duration::from_millis(1500);
        assert_eq!(g.step(&[sample(0.9, 0, bytes)], 2800, at), None);
        assert!(g.step(&[sample(1.0, 1, bytes)], 2800, at + ADAPT_INTERVAL).is_some_and(|kbps| kbps <= 2100), "con descartes");

        let mut g = Governor::new(2800, 1);
        let (at, bytes) = steady(&mut g, Instant::now());
        let at = at + Duration::from_millis(1500);
        // Salen 1600 kbps y la cola no se vacía.
        let cut = (0..20u32).find_map(|tick| {
            g.step(&[sample(0.3 + tick as f32 * 0.01, 0, bytes + u64::from(tick) * 50_000)], 2800, at + ADAPT_INTERVAL * tick).map(|kbps| (tick, kbps))
        });
        assert_eq!(cut, Some((8, 1440)), "a los 2 s, al 90 % de lo que sale");
    }

    #[test]
    fn lowers_on_sustained_backlog_and_recovers_slowly() {
        let start = Instant::now() + WARMUP;
        let mut g = Governor::new(6000, 1);
        // Pasado el arranque (ver `the_first_seconds_do_not_take_tcp_warmup_for_the_upload`).
        g.started = Some(start - WARMUP);
        let mut step = |tick, fill, overflows, bytes, current| {
            g.step(&[sample(fill, overflows, bytes)], current, start + ADAPT_INTERVAL * tick)
        };
        assert_eq!(step(0, 0.0, 0, 0, 6000), None);
        assert_eq!(step(1, 0.3, 0, 100_000, 6000), None, "tolera una ráfaga");
        assert_eq!(step(2, 0.4, 0, 225_000, 6000), Some(3240), "90 % de los 3600 kbps enviados en medio segundo");
        assert_eq!(step(3, 0.6, 1, 225_000, 3240), None, "no baja dos veces seguidas");
        assert_eq!(step(4, 0.8, 2, 225_000, 3240), Some(1620), "90 % de los 1800 kbps enviados en un segundo");
        assert_eq!(step(8, 0.4, 2, 500_000, 1620), None, "ya está vaciándose");
        let mut current = 1620;
        let mut raises = Vec::new();
        for tick in 9..600 {
            if let Some(next) = step(tick, 0.0, 2, 500_000, current) {
                raises.push((tick, next));
                current = next;
            }
        }
        // Cada subida recorre la mitad de lo que falta hasta el 90 % de lo que
        // falló (5400), nunca menos del 10 % del objetivo: búsqueda binaria.
        assert_eq!(raises[0], (49, 3510));
        assert_eq!(raises[1], (69, 4455));
        assert_eq!(raises[2], (89, 5055));
        assert_eq!(raises[3], (109, 5400));
        // Se queda ahí un minuto y sigue.
        assert_eq!(raises[4], (349, 6000));
        assert_eq!(current, 6000);
    }

    #[test]
    fn a_fast_drain_restores_the_target_even_after_repeated_cuts() {
        let start = Instant::now() + WARMUP;
        for (drain_kbps, delivers, expected) in [(2000, true, 1500), (5800, false, 1500), (5800, true, 5000)] {
            let mut g = Governor::new(5000, 1);
            g.started = Some(start - WARMUP);
            g.failed_at = Some(5000);
            g.repeats = 1;
            g.last_change = Some(start);
            let mut current = 1500;
            let mut bytes = 0;
            for tick in 0..=36 {
                let (fill, sent) = match tick {
                    0 => (0.40, 0),
                    1 => (0.25, drain_kbps),
                    2 => (0.00, drain_kbps),
                    _ => (0.00, if delivers { current } else { 0 }),
                };
                bytes += u64::from(sent) * 250 / 8;
                if let Some(next) = g.step(&[sample(fill, 0, bytes)], current, start + ADAPT_INTERVAL * tick) {
                    current = next;
                }
            }
            assert_eq!(current, expected, "drain at {drain_kbps} kbps, continued delivery: {delivers}");
        }
    }

    #[test]
    fn a_clear_queue_probes_in_small_steps_without_a_visible_drain() {
        let start = Instant::now() + WARMUP;
        let mut g = Governor::new(5000, 1);
        g.started = Some(start - WARMUP);
        g.remember_cut(5000, false, start);
        g.last_change = Some(start);
        let mut current = 2800;
        let mut bytes = 0;
        for tick in 0..=48 {
            bytes += u64::from(current) * 250 / 8;
            if let Some(next) = g.step(&[sample(0.0, 0, bytes)], current, start + ADAPT_INTERVAL * tick) {
                assert!(next - current <= 500);
                current = next;
            }
        }
        assert_eq!(current, 5000);
    }

    /// Un atasco corto tras minutos estables (otro equipo sube algo un
    /// momento): con calma, vuelve de un salto cerca de donde iba. Si al
    /// volver falla otra vez, la siguiente subida ya es poco a poco.
    #[test]
    fn a_short_jam_after_a_steady_stream_returns_at_once() {
        let start = Instant::now();
        let mut g = Governor::new(5600, 1);
        let at = |tick: u32| start + ADAPT_INTERVAL * tick;
        let mut current = 5600;
        let mut overflows = 0;
        // Dos minutos estables.
        for tick in 0..480 {
            assert_eq!(g.step(&[sample(0.0, 0, 0)], current, at(tick)), None);
        }
        // Atasco de 4 s: varios cortes seguidos, como el de hoy (5600 → 1050).
        for tick in 480..496 {
            overflows += 1;
            if let Some(next) = g.step(&[sample(0.9, overflows, 0)], current, at(tick)) {
                current = next;
            }
        }
        assert!(current <= 1400, "{current}");
        // Calma: a los 10 s vuelve al 90 % de golpe, no de 560 en 560.
        let raise = (496..800).find_map(|tick| g.step(&[sample(0.0, overflows, 0)], current, at(tick)).map(|n| (tick, n)));
        assert_eq!(raise, Some((496 + 40, 5040)));
        current = 5040;
        // Falla otra vez al volver: la siguiente subida es la gradual de siempre.
        overflows += 1;
        current = g.step(&[sample(0.9, overflows, 0)], current, at(560)).expect("baja");
        let low = current;
        let raise = (561..1400).find_map(|tick| g.step(&[sample(0.0, overflows, 0)], current, at(tick)));
        assert_eq!(raise, Some(low + 560));
    }

    /// Al conectar, TCP tarda unos segundos en coger ritmo (más con 150 ms
    /// de ida y vuelta y pérdidas): lo que sale entonces no es la subida. En
    /// el banco de red, tomarlo por la subida bajaba de 6000 a 1500 kbps y
    /// costaba 35 s volver. Sin descartes, el arranque baja como mucho a la
    /// mitad; con la cola desbordada, baja lo que haga falta.
    #[test]
    fn the_first_seconds_do_not_take_tcp_warmup_for_the_upload() {
        let start = Instant::now();
        let at = |tick: u32| start + ADAPT_INTERVAL * tick;
        // 2000 kbps de vídeo saliendo (contando el 90 % que mide el gobernador).
        let bytes = |tick: u32| u64::from(tick) * 69_445;
        let mut g = Governor::new(6000, 1);
        let mut current = 6000;
        let warm_ticks = (WARMUP.as_millis() / ADAPT_INTERVAL.as_millis()) as u32;
        for tick in 0..warm_ticks {
            if let Some(next) = g.step(&[sample(0.4, 0, bytes(tick))], current, at(tick)) {
                assert!(next >= current * 3 / 4, "{current} → {next}: a pasos de 3/4");
                current = next;
            }
        }
        assert!(current >= 3000, "en el arranque no baja de la mitad sin descartes: {current}");
        // Pasado el arranque, lo que sale ya es la subida.
        let cut = (warm_ticks..warm_ticks + 20).find_map(|tick| g.step(&[sample(0.4, 0, bytes(tick))], current, at(tick)));
        assert_eq!(cut, Some(2000));

        // Con la cola desbordada en el arranque sí baja de la mitad.
        let mut g = Governor::new(6000, 1);
        let mut current = 6000;
        for tick in 0..warm_ticks {
            if let Some(next) = g.step(&[sample(0.9, u64::from(tick) + 1, 0)], current, at(tick)) {
                current = next;
            }
        }
        assert!(current < 3000, "{current}");
    }

    /// Una conexión que tarda unos 4 s en coger ritmo (medida con BBR2 en
    /// directos de prueba a Twitch). Eso bastaba para ir a 2800 → 2100 → 1575 → 1400 y tardar más de
    /// un minuto en volver. El bache del arranque no dice nada de la subida:
    /// vacía la cola y, en cuanto lo hace, se vuelve de un salto.
    #[test]
    fn a_slow_start_returns_to_the_target_as_soon_as_the_queue_drains() {
        let start = Instant::now();
        let at = |tick: u32| start + ADAPT_INTERVAL * tick;
        let mut g = Governor::new(2800, 1);
        let current = slow_start(&mut g, start);
        assert_eq!(current, 1400);
        let raise = (SLOW_START_TICKS..200).find_map(|tick| g.step(&[sample(0.0, 0, 0)], current, at(tick)).map(|n| (tick, n)));
        assert_eq!(raise, Some((SLOW_START_TICKS + 8, 2800)), "2 s de calma");
    }

    /// Un atasco posterior al arranque es el primero: la subida espera los 10 s
    /// de siempre, no el doble.
    #[test]
    fn a_slow_start_does_not_count_as_a_failure_of_the_link() {
        let start = Instant::now();
        let at = |tick: u32| start + ADAPT_INTERVAL * tick;
        let mut g = Governor::new(2800, 1);
        let mut current = slow_start(&mut g, start);
        for tick in SLOW_START_TICKS..100 {
            current = g.step(&[sample(0.0, 0, 0)], current, at(tick)).unwrap_or(current);
        }
        assert_eq!(current, 2800);
        current = g.step(&[sample(0.9, 1, 0)], current, at(100)).expect("baja");
        let raise = (101..400).find(|tick| g.step(&[sample(0.0, 1, 0)], current, at(*tick)).is_some());
        assert_eq!(raise, Some(101 + 40));
    }

    const SLOW_START_TICKS: u32 = 20;

    /// Cinco segundos de cola sin descartes al conectar; devuelve el bitrate.
    fn slow_start(g: &mut Governor, start: Instant) -> u32 {
        let mut current = 2800;
        for tick in 0..SLOW_START_TICKS {
            current = g.step(&[sample(0.3, 0, 0)], current, start + ADAPT_INTERVAL * tick).unwrap_or(current);
        }
        current
    }

    /// Doblar la espera con cada fallo (10, 20, 40 s) dejaba un directo 42 s a
    /// 533 kbps con la cola vacía. Los pasos cortos y el minuto por debajo de
    /// lo que falló ya evitan ir a tirones.
    #[test]
    fn a_link_that_fails_again_does_not_wait_longer_before_climbing() {
        let start = Instant::now();
        let mut g = Governor::new(6000, 1);
        let at = |tick: u32| start + ADAPT_INTERVAL * tick;
        let mut current = 6000;
        let mut overflows = 0;
        let cut = |g: &mut Governor, tick: u32, current: &mut u32, overflows: &mut u64| {
            *overflows += 1;
            let next = g.step(&[sample(0.9, *overflows, 0)], *current, at(tick)).expect("baja");
            *current = next;
        };
        assert_eq!(g.step(&[sample(0.0, 0, 0)], current, at(0)), None);
        cut(&mut g, 1, &mut current, &mut overflows);
        let first = current;
        // Calma: sube al cabo de 10 s.
        let raise = (2..200).find_map(|tick| g.step(&[sample(0.0, overflows, 0)], current, at(tick)).map(|n| (tick, n)));
        let (tick, next) = raise.unwrap();
        assert_eq!(tick, 2 + 40);
        assert!(next > first);
        current = next;
        // Vuelve a fallar tras subir: la siguiente subida espera lo mismo.
        cut(&mut g, tick + 4, &mut current, &mut overflows);
        let from = tick + 5;
        let raise = (from..from + 400).find(|t| g.step(&[sample(0.0, overflows, 0)], current, at(*t)).is_some());
        assert_eq!(raise, Some(from + 40));
    }

    #[test]
    fn one_slow_destination_does_not_lower_the_others() {
        let start = Instant::now();
        let mut g = Governor::new(10_000, 1);
        let at = |tick| start + ADAPT_INTERVAL * tick;
        let slow = |fill, overflows| sample(fill, overflows, 0);
        let healthy = |bytes| QueueSample { id: 2, video_bytes: bytes, ..Default::default() };
        let mut current = 10_000;
        for tick in 0..120u32 {
            let fill = (0.2 + tick as f32 * 0.05).min(1.0);
            if let Some(next) = g.step(&[slow(fill, u64::from(tick / 4)), healthy(u64::from(tick) * 300_000)], current, at(tick)) {
                current = next;
            }
        }
        assert_eq!(current, 10_000, "un servidor lento no debe rebajar al resto");
        // Si todos se saturan (la subida no da abasto), sí baja.
        let both = |tick: u32| [slow(0.6, u64::from(tick)), QueueSample { id: 2, ..slow(0.6, u64::from(tick)) }];
        let lowered = (120..130).find_map(|tick| g.step(&both(tick), current, at(tick)));
        assert!(lowered.is_some_and(|kbps| kbps < 10_000));
    }

    #[test]
    fn ignores_offline_destinations_and_respects_floor() {
        let start = Instant::now();
        let mut g = Governor::new(2000, 1);
        let mut current = 2000;
        for i in 0..16 {
            current = g.step(&[sample(0.9, i, 0)], current, start + ADAPT_INTERVAL * i as u32).unwrap_or(current);
        }
        assert_eq!(current, 500);
        for i in 16..100 {
            assert_eq!(g.step(&[], current, start + ADAPT_INTERVAL * i), None);
        }
    }

    #[test]
    fn handles_an_uplink_drop_with_three_tracks() {
        for (fps, uplink_kbps) in [(30, 4000), (60, 2000), (60, 4000), (60, 8000), (60, 16000)] {
            simulate_uplink(fps, uplink_kbps);
        }
    }

    // Cola FIFO con tres calidades y AAC. Limita la lectura durante 5 s (pasado
    // el arranque, ver `WARMUP`) y cuenta los bytes de vídeo al terminar cada
    // paquete, como el emisor RTMP.
    fn simulate_uplink(track_fps: u32, uplink_kbps: u32) {
        let start = Instant::now();
        let mut governor = Governor::new(12000, 3);
        let mut current = 12000;
        let mut queue = VecDeque::<(u64, u64)>::new();
        let mut sent_video = 0u64;
        let mut lost = 0;
        let mut peak = 0;
        let mut lowest = current;
        let mut recovered_peak = 0;
        // Tres pistas de vídeo: la cola de la conexión multipista es tres veces la de una.
        const CAPACITY: usize = super::super::output::QUEUE_CAPACITY * 3;
        let drop_at = WARMUP.as_millis() as u32 + 1000;
        for ms in 0..drop_at + 8000 {
            for (fps, share) in [(track_fps, 65), (track_fps, 25), (track_fps, 10), (47, 0)] {
                if (ms + 1) * fps / 1000 == ms * fps / 1000 { continue; }
                let bytes = if share == 0 { 160000 / 8 / fps } else { current * 1000 * share / 100 / 8 / fps };
                if queue.len() == CAPACITY { lost += 1; } else { queue.push_back((bytes as u64, if share == 0 { 0 } else { bytes as u64 })); }
            }
            let mut budget = if (drop_at..drop_at + 5000).contains(&ms) { u64::from(uplink_kbps) / 8 } else { 2000 };
            while let Some((bytes, video)) = queue.front_mut() {
                let n = budget.min(*bytes);
                budget -= n;
                *bytes -= n;
                if *bytes == 0 {
                    sent_video += *video;
                    queue.pop_front();
                }
                if budget == 0 { break; }
            }
            peak = peak.max(queue.len());
            if ms >= drop_at + 7000 { recovered_peak = recovered_peak.max(queue.len()); }
            if ms % 250 == 0 {
                let input = sample(queue.len() as f32 / CAPACITY as f32, lost, sent_video);
                if let Some(next) = governor.step(&[input], current, start + Duration::from_millis(ms as u64)) {
                    current = next;
                    lowest = lowest.min(current);
                }
            }
        }
        println!("{track_fps} fps, subida {uplink_kbps} kbps: cola {peak}/{CAPACITY}, descartes {lost}, bitrate mínimo {lowest}");
        assert_eq!(lost, 0);
        if uplink_kbps < 12000 {
            assert!(lowest < uplink_kbps);
        } else {
            assert_eq!(lowest, 12000, "un enlace sano conserva la calidad configurada");
        }
        assert!(recovered_peak <= 4, "tras recuperarse el enlace sólo queda la ráfaga de un frame");
    }
}

/// Uso de CPU (porcentaje de un núcleo) y memoria física del proceso.
#[derive(Default)]
struct CpuSampler {
    last: Option<(Instant, f64)>,
    cpu: f32,
    mem: f32,
}

impl CpuSampler {
    fn sample(&mut self) -> (f32, f32) {
        let now = Instant::now();
        if self.last.is_some_and(|(t, _)| now.saturating_duration_since(t) < Duration::from_millis(900)) {
            return (self.cpu, self.mem);
        }
        let total = platform::process::cpu_time_secs();
        if let Some((t, prev)) = self.last {
            let dt = now.saturating_duration_since(t).as_secs_f64();
            if dt > 0.0 {
                self.cpu = (((total - prev).max(0.0) / dt) * 100.0) as f32;
            }
        }
        self.last = Some((now, total));
        if let Some(footprint) = platform::process::phys_footprint() {
            self.mem = footprint as f32 / (1024.0 * 1024.0);
        }
        (self.cpu, self.mem)
    }
}

#[cfg(test)]
#[test]
fn live_keeps_captures_of_other_scenes_open() {
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    let window = |id| Source::new("Ventana", SourceKind::Window { window_id: id, title: String::new() }, (1920, 1080));
    let mut hidden = window(3);
    hidden.visible = false;
    let mut other = Scene::new("Otra");
    other.sources = vec![window(2), hidden, Source::new("Fondo", SourceKind::Color { rgb: 0 }, (1920, 1080))];
    cfg.scenes[0].sources.push(window(1));
    cfg.scenes.push(other);
    let (engine, _preview) = Engine::new(&cfg);
    let open = || {
        let mut keys: Vec<_> = engine.inner.captures.lock().keys().cloned().collect();
        keys.sort_by_key(|k| format!("{k:?}"));
        keys
    };
    engine.set_scene(&cfg.scenes[0]);
    assert_eq!(open(), [CaptureKey::Window(1)]);
    // En directo también la de la otra escena (no la oculta); al terminar se cierra.
    *engine.inner.stream_started.lock() = Some(Instant::now());
    engine.set_scenes(&cfg.scenes);
    engine.set_scene(&cfg.scenes[0]);
    assert_eq!(open(), [CaptureKey::Window(1), CaptureKey::Window(2)]);
    engine.set_scene(&cfg.scenes[1]);
    assert_eq!(open(), [CaptureKey::Window(1), CaptureKey::Window(2)]);
    engine.stop_stream();
    assert!(wait_until(20, || !engine.in_transition()), "la transición no termina");
    engine.inner.sync_captures();
    assert_eq!(open(), [CaptureKey::Window(2)]);
    engine.shutdown();
}

/// Con la ventana oculta y sin emitir no se dibuja nada, pero un cambio de
/// escena (un atajo, p. ej.) tiene que terminar: si no, las capturas de la
/// escena anterior siguen abiertas hasta que la ventana vuelve a verse.
#[cfg(test)]
#[test]
fn a_scene_change_ends_with_the_window_hidden() {
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    let window = |id| Source::new("Ventana", SourceKind::Window { window_id: id, title: String::new() }, (1920, 1080));
    let mut other = Scene::new("Otra");
    other.sources = vec![window(2)];
    cfg.scenes[0].sources = vec![window(1)];
    cfg.scenes.push(other);
    let (engine, _preview) = Engine::new(&cfg);
    // Nadie llama a `preview_seen`: al rato, la ventana cuenta como oculta.
    assert!(wait_until(20, || !engine.inner.consuming.load(Ordering::Relaxed)), "el compositor no se paró");
    engine.set_scene(&cfg.scenes[1]);
    assert!(engine.in_transition(), "por defecto, fundido");
    assert!(wait_until(20, || !engine.in_transition()), "la transición no termina");
    let only_new = || engine.inner.captures.lock().keys().eq([&CaptureKey::Window(2)]);
    assert!(wait_until(5, only_new), "la captura de la anterior sigue abierta");
    engine.shutdown();
}

/// En directo, la pantalla de otra escena sigue abierta pero no se ve: su
/// captura da una imagen por segundo hasta que su escena pasa a verse.
#[cfg(test)]
#[test]
fn captures_of_other_scenes_idle_until_shown() {
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    let window = |id| Source::new("Ventana", SourceKind::Window { window_id: id, title: String::new() }, (1920, 1080));
    let mut other = Scene::new("Otra");
    other.sources = vec![window(2)];
    cfg.scenes[0].sources.push(window(1));
    cfg.scenes.push(other);
    let (engine, _preview) = Engine::new(&cfg);
    let shown = |id| engine.inner.captures.lock().get(&CaptureKey::Window(id)).map(|e| e.shown.load(Ordering::Relaxed));
    // Ventana siempre a la vista, aunque el equipo vaya lento.
    let visible = || engine.inner.preview_seen_ns.store(u64::MAX, Ordering::Relaxed);
    visible();
    *engine.inner.stream_started.lock() = Some(Instant::now());
    engine.set_scenes(&cfg.scenes);
    engine.set_scene(&cfg.scenes[0]);
    assert!(wait_until(20, || (shown(1), shown(2)) == (Some(true), Some(false))), "la de la otra escena, en espera");
    engine.set_scene(&cfg.scenes[1]);
    assert!(wait_until(20, || !engine.in_transition()), "la transición no termina");
    assert!(wait_until(20, || (shown(1), shown(2)) == (Some(false), Some(true))), "al cambiar, se cruzan");
    // Sin nadie mirando (ventana oculta y sin emitir) tampoco se copian.
    engine.inner.preview_seen_ns.store(0, Ordering::Relaxed);
    assert!(wait_until(20, || shown(2) == Some(false)), "ventana oculta: en espera");
    visible();
    assert!(wait_until(20, || shown(2) == Some(true)), "ventana a la vista: se despierta");
    engine.shutdown();
}

/// Modo estudio: con una escena preparada, el preview la enseña mientras la
/// salida sigue con la del programa; sin ella, el preview vuelve al programa.
#[cfg(test)]
#[test]
fn the_studio_preview_shows_the_staged_scene() {
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    cfg.video.width = 640;
    cfg.video.height = 360;
    let color = |rgb| Source::new("Color", SourceKind::Color { rgb }, (640, 360));
    cfg.scenes[0].sources = vec![color(0xFF0000)];
    let mut staged = Scene::new("Preparada");
    staged.sources = vec![color(0x0000FF)];
    let (engine, _preview) = Engine::new(&cfg);
    engine.set_preview_size(Canvas::Main, 320, 180);
    engine.set_scene(&cfg.scenes[0]);
    // El color del centro de la imagen que da `frame` (RGB), cuando llegue a ser `want`.
    let wait_for = |what: &str, frame: &dyn Fn() -> Option<PixelBuffer>, want: [u8; 3]| {
        let mut seen = None;
        for _ in 0..150 {
            engine.preview_seen();
            std::thread::sleep(Duration::from_millis(20));
            let Some(frame) = frame() else { continue };
            assert!(!frame.is_planar(), "preview en BGRA");
            let lock = frame.lock_read().unwrap();
            let plane = lock.plane(0).unwrap();
            let (x, y) = (frame.width() / 2, frame.height() / 2);
            let px = &plane.row(y, frame.width() * 4)[x * 4..x * 4 + 4];
            seen = Some([px[2], px[1], px[0]]);
            if seen.is_some_and(|c| c.iter().zip(want).all(|(a, b)| a.abs_diff(b) < 40)) {
                return;
            }
        }
        panic!("{what} no llegó a {want:?}: {seen:?}");
    };
    let preview = || engine.preview_frame(Canvas::Main);
    let program = || engine.program_frame(Canvas::Main);
    wait_for("el preview", &preview, [255, 0, 0]);
    assert!(program().is_none(), "sin modo estudio no hay imagen aparte del programa");
    engine.set_preview_scene(Some(&staged));
    wait_for("el preview", &preview, [0, 0, 255]);
    wait_for("el programa", &program, [255, 0, 0]);
    assert_eq!(engine.inner.scene.lock().id, cfg.scenes[0].id, "el programa no cambia");
    engine.set_preview_scene(None);
    wait_for("el preview", &preview, [255, 0, 0]);
    for _ in 0..50 {
        engine.preview_seen();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(program().is_none(), "al salir se suelta");
    engine.shutdown();
}

/// Pistas de un MP4 terminado, en orden: (tipo de `hdlr`, su nombre, duración del `tkhd` en ms).
#[cfg(test)]
fn mp4_tracks(path: &std::path::Path) -> Vec<(String, String, u32)> {
    let bytes = std::fs::read(path).unwrap();
    let moov = &bytes[bytes.windows(4).rposition(|w| w == b"moov").expect("con índice")..];
    let find = |tag: &[u8]| moov.windows(4).enumerate().filter(|(_, w)| *w == tag).map(|(p, _)| p).collect::<Vec<_>>();
    let be32 = |at: usize| u32::from_be_bytes(moov[at..at + 4].try_into().unwrap());
    find(b"tkhd").into_iter().zip(find(b"hdlr")).map(|(t, h)| {
        let name = &moov[h + 28..];
        let name = String::from_utf8_lossy(&name[..name.iter().position(|b| *b == 0).unwrap()]).into_owned();
        (String::from_utf8_lossy(&moov[h + 12..h + 16]).into_owned(), name, be32(t + 24))
    }).collect()
}

#[cfg(test)]
fn record_test_config(files: &tempfile::TempDir) -> Config {
    let mut cfg = Config::default();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    cfg.video.width = 640;
    cfg.video.height = 360;
    cfg.video.fps = 30;
    cfg.output.record_dir = files.path().to_str().unwrap().to_owned();
    cfg
}

#[cfg(test)]
#[test]
fn record_only_audio_matches_video_length() {
    let files = tempfile::tempdir().unwrap();
    let cfg = record_test_config(&files);
    let (engine, _preview) = Engine::new(&cfg);
    let path = engine.start_record(&cfg).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    engine.stop_record();
    engine.wait_for_outputs();
    engine.shutdown();
    let tracks = mp4_tracks(&path);
    assert_eq!(tracks.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["vide", "soun"], "{tracks:?}");
    let (video, audio) = (tracks[0].2, tracks[1].2);
    assert!(video >= 1500, "{video} ms de vídeo");
    // El último AAC completo acaba a menos de un bloque (1024/48000 s) del corte.
    assert!(video.abs_diff(audio) <= 22, "vídeo {video} ms, audio {audio} ms");
}

#[cfg(test)]
#[test]
fn record_tail_survives_immediate_restart_and_shutdown() {
    let files = tempfile::tempdir().unwrap();
    let mut cfg = record_test_config(&files);
    cfg.video.fps = 60;
    let (engine, _preview) = Engine::new(&cfg);
    let first = engine.start_record(&cfg).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(engine.stop_record(), Some(first.clone()));
    assert!(!engine.is_recording());
    let second = engine.start_record(&cfg).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    engine.shutdown();
    engine.wait_for_outputs();
    assert_ne!(first, second);
    for path in [first, second] {
        let tracks = mp4_tracks(&path);
        assert!(tracks[0].2 > 500 && tracks[0].2.abs_diff(tracks[1].2) <= 22, "{tracks:?}");
    }
}

/// Una grabación MKV de verdad (codificador real) que `ffprobe` lee entera:
/// vídeo y audio con su duración. Sin `ffprobe` en el equipo, sólo se comprueba
/// que el archivo existe con su cabecera de Matroska.
#[cfg(test)]
#[test]
fn an_mkv_recording_opens_in_ffprobe() {
    let files = tempfile::tempdir().unwrap();
    let mut cfg = record_test_config(&files);
    cfg.output.record_format = crate::config::RecordFormat::Mkv;
    let (engine, _preview) = Engine::new(&cfg);
    let path = engine.start_record(&cfg).unwrap();
    assert_eq!(path.extension().and_then(|e| e.to_str()), Some("mkv"));
    std::thread::sleep(Duration::from_secs(2));
    engine.stop_record();
    engine.wait_for_outputs();
    engine.shutdown();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes[..4], [0x1A, 0x45, 0xDF, 0xA3], "cabecera EBML");
    let Ok(out) = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=codec_type,codec_name:format=duration", "-of", "default=nw=1"])
        .arg(&path)
        .output()
    else {
        eprintln!("sin ffprobe: no se comprueba más");
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && errors.trim().is_empty(), "{errors}");
    assert!(text.contains("codec_type=video") && text.contains("codec_type=audio"), "{text}");
    assert!(text.contains("codec_name=aac"), "{text}");
    let duration: f64 = text.lines().find_map(|l| l.strip_prefix("duration=")).and_then(|d| d.parse().ok()).expect("duración");
    assert!(duration >= 1.5, "{duration} s");
    // Y se decodifica entero sin un solo error.
    if let Ok(decoded) = std::process::Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(&path).args(["-f", "null", "-"]).output() {
        let errors = String::from_utf8_lossy(&decoded.stderr);
        assert!(decoded.status.success() && errors.trim().is_empty(), "{errors}");
    }
}

#[cfg(test)]
#[test]
fn record_tracks_writes_one_track_per_channel() {
    use crate::config::AppAudio;
    let files = tempfile::tempdir().unwrap();
    let mut cfg = record_test_config(&files);
    cfg.output.record_tracks = true;
    cfg.audio.system_enabled = true;
    for (id, app, name) in [(7, "firefox", "Firefox"), (9, "spotify", "Spotify"), (11, "game", "Juego")] {
        cfg.audio.apps.push(AppAudio { id, app: app.into(), name: name.into(), ..AppAudio::default() });
    }
    cfg.audio.apps[1].routes.record = false;
    let (engine, _preview) = Engine::new(&cfg);
    let path = engine.start_record(&cfg).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    engine.stop_record();
    engine.wait_for_outputs();
    engine.shutdown();
    let tracks = mp4_tracks(&path);
    assert!(tracks[0].2 > 500 && tracks[1..].iter().all(|t| t.2.abs_diff(tracks[0].2) <= 22), "{tracks:?}");
    let sound: Vec<String> = tracks.into_iter().filter(|t| t.0 == "soun").map(|t| t.1).collect();
    let expected = [tr("Mezcla", "Mix"), tr("Audio del sistema", "System audio"), "Firefox", "Juego"];
    assert_eq!(sound, expected, "la mezcla y cada canal que va a la grabación");
}

#[cfg(test)]
#[test]
fn stopping_record_keeps_stream_audio() {
    use crate::config::Platform;
    let files = tempfile::tempdir().unwrap();
    let mut cfg = record_test_config(&files);
    let (port, received) = fake_server();
    let mut destination = Destination::new(Platform::Custom);
    destination.key = "selftest".into();
    destination.enabled = true;
    destination.server = format!("rtmp://127.0.0.1:{port}/live");
    cfg.destinations = vec![destination];
    let (engine, _preview) = Engine::new(&cfg);
    let path = engine.start_record(&cfg).unwrap();
    engine.start_stream(&cfg).unwrap();
    let audio = |secs: u64| {
        let deadline = Instant::now() + Duration::from_secs(secs);
        let mut ts = Vec::new();
        while let Ok(m) = received.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            if m.type_id == 8 && m.payload.get(1) == Some(&1) {
                ts.push(m.timestamp);
            }
        }
        ts
    };
    let mut ts = audio(2);
    engine.stop_record();
    let after = audio(1);
    engine.stop_stream();
    engine.wait_for_outputs();
    engine.shutdown();
    assert!(after.len() >= 30, "el directo sigue con audio: {} paquetes", after.len());
    let tracks = mp4_tracks(&path);
    assert!(tracks[0].2.abs_diff(tracks[1].2) <= 22, "{tracks:?}");
    ts.extend(after);
    assert!(ts.windows(2).all(|w| w[1] > w[0] && w[1] - w[0] <= 50), "sin saltos: {ts:?}");
}

/// Configuración de prueba con un destino RTMP local (ver `fake_server`).
#[cfg(test)]
fn live_test_config(files: &tempfile::TempDir) -> (Config, std::sync::mpsc::Receiver<crate::engine::rtmp::Message>) {
    use crate::config::Platform;
    let mut cfg = record_test_config(files);
    let (port, received) = fake_server();
    let mut destination = Destination::new(Platform::Custom);
    destination.key = "selftest".into();
    destination.enabled = true;
    destination.server = format!("rtmp://127.0.0.1:{port}/live");
    cfg.destinations = vec![destination];
    (cfg, received)
}

/// Kick puede dar el directo por terminado mientras sigue aceptando el vídeo:
/// se reconecta sólo su emisión, con una publicación nueva, y los demás
/// destinos siguen sin corte.
#[cfg(test)]
#[test]
fn restarting_one_destination_publishes_it_again_and_keeps_the_others() {
    use crate::config::Platform;
    let files = tempfile::tempdir().unwrap();
    let (mut cfg, _received) = live_test_config(&files);
    let (port, kick_received, _cut) = enhanced_session::tests::fake_publications(None, 1);
    let mut kick = Destination::new(Platform::Custom);
    kick.key = "kick".into();
    kick.enabled = true;
    kick.server = format!("rtmp://127.0.0.1:{port}/live");
    cfg.destinations.push(kick.clone());
    let (engine, _preview) = Engine::new(&cfg);
    engine.start_stream(&cfg).unwrap();
    let publishes = |n: usize| {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = 0;
        while seen < n && Instant::now() < deadline {
            if let Ok(m) = kick_received.recv_timeout(Duration::from_millis(100))
                && m.type_id == 0
            {
                seen += 1;
            }
        }
        seen
    };
    assert_eq!(publishes(1), 1, "publica al empezar");
    let first = cfg.destinations[0].id;
    engine.restart_destination(&kick, &cfg).unwrap();
    assert_eq!(publishes(1), 1, "y otra vez tras reconectar");
    let stats = engine.stats();
    engine.stop_stream();
    engine.wait_for_outputs();
    engine.shutdown();
    assert!(stats.streaming, "el directo sigue");
    assert!(stats.dests.iter().any(|d| d.id == first), "el otro destino no se toca");
    assert!(stats.dests.iter().any(|d| d.id == kick.id));
}

/// Con Kick como único destino, reconectarlo no termina el directo.
#[cfg(test)]
#[test]
fn restarting_the_only_destination_keeps_the_stream_going() {
    let files = tempfile::tempdir().unwrap();
    let (mut cfg, _received) = live_test_config(&files);
    let (port, received, _cut) = enhanced_session::tests::fake_publications(None, 1);
    cfg.destinations[0].server = format!("rtmp://127.0.0.1:{port}/live");
    let only = cfg.destinations[0].clone();
    let (engine, _preview) = Engine::new(&cfg);
    engine.start_stream(&cfg).unwrap();
    let published = || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if received.recv_timeout(Duration::from_millis(100)).is_ok_and(|m| m.type_id == 0) {
                return true;
            }
        }
        false
    };
    assert!(published());
    engine.restart_destination(&only, &cfg).unwrap();
    let again = published();
    let streaming = engine.is_streaming();
    engine.stop_stream();
    engine.wait_for_outputs();
    engine.shutdown();
    assert!(streaming, "el directo sigue");
    assert!(again, "y vuelve a publicar");
}

#[cfg(test)]
#[test]
fn record_mix_runs_while_live_without_recording() {
    let files = tempfile::tempdir().unwrap();
    let (cfg, _received) = live_test_config(&files);
    let (engine, _preview) = Engine::new(&cfg);
    engine.start_stream(&cfg).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let live = engine.inner.mixer.take_record_peak();
    engine.stop_stream();
    let after = engine.inner.mixer.take_record_peak();
    engine.wait_for_outputs();
    engine.shutdown();
    assert!(live.is_some(), "en directo la mezcla de la grabación funciona (para los clips)");
    assert!(after.is_none(), "sin directo ni grabación se para");
}

#[cfg(test)]
#[test]
fn record_mix_survives_stream_end_while_recording() {
    let files = tempfile::tempdir().unwrap();
    let (cfg, _received) = live_test_config(&files);
    let (engine, _preview) = Engine::new(&cfg);
    engine.start_stream(&cfg).unwrap();
    let path = engine.start_record(&cfg).unwrap();
    std::thread::sleep(Duration::from_millis(1000));
    engine.stop_stream();
    std::thread::sleep(Duration::from_millis(1500));
    let recording = engine.inner.mixer.take_record_peak();
    engine.stop_record();
    engine.wait_for_outputs();
    engine.shutdown();
    assert!(recording.is_some(), "la grabación sigue con su mezcla");
    let tracks = mp4_tracks(&path);
    assert_eq!(tracks.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["vide", "soun"], "{tracks:?}");
    let (video, audio) = (tracks[0].2, tracks[1].2);
    assert!(video >= 2000, "{video} ms de vídeo");
    assert!(video.abs_diff(audio) <= 150, "vídeo {video} ms, audio {audio} ms");
}

#[cfg(test)]
#[test]
fn stream_audio_never_reaches_a_clip_buffer() {
    use super::clip::ClipBuffer;
    let info = StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 1000, audio_kbps: 128, hevc: false };
    let hub = Hub { clip: Mutex::new(Some(ClipBuffer::new(info, 2))), ..Hub::default() };
    hub.forward(&flv::video_sequence_header_track(&[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 0, 1, 0], false, 0));
    hub.forward(&flv::video_frame(&[1, 2, 3], true, 0, 0, false));
    hub.forward(&flv::audio_frame(&[1; 9], 10));
    let audio = |hub: &Hub| hub.clip.lock().as_ref().unwrap().snapshot().unwrap().audio.len();
    assert_eq!(audio(&hub), 0, "el audio del directo no va a los clips");
    hub.push_record_audio(0, &flv::audio_frame(&[2; 9], 20));
    assert_eq!(audio(&hub), 1, "la mezcla de la grabación sí");
    let mut stem = flv::audio_frame(&[3; 9], 30);
    stem.track = 1;
    hub.push_record_audio(1, &stem);
    assert_eq!(audio(&hub), 1, "las pistas separadas no");
}

#[cfg(test)]
fn wait_until(secs: u64, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    done()
}

#[cfg(test)]
fn vertical_test_config(cfg: &mut Config) {
    cfg.vertical.enabled = true;
    cfg.vertical.width = 360;
    cfg.vertical.height = 640;
}

#[cfg(test)]
#[test]
fn clip_from_live_stream_has_video_and_record_audio() {
    use super::clip::ClipKind;
    let files = tempfile::tempdir().unwrap();
    let (cfg, _received) = live_test_config(&files);
    let (engine, _preview) = Engine::new(&cfg);
    engine.start_stream(&cfg).unwrap();
    assert!(wait_until(10, || engine.stats().clips[0] == ClipState::Ready), "{:?}", engine.stats().clips);
    std::thread::sleep(Duration::from_secs(3));
    let clip = engine.take_clip(ClipKind::Clip).unwrap();
    engine.stop_stream();
    engine.wait_for_outputs();
    engine.shutdown();
    let path = super::recorder::write_clip(files.path(), "clip.mp4", &clip).unwrap();
    let tracks = mp4_tracks(&path);
    assert_eq!(tracks.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["vide", "soun"], "{tracks:?}");
    let (video, audio) = (tracks[0].2, tracks[1].2);
    assert!(video >= 2800, "{video} ms de vídeo");
    assert!(video.abs_diff(audio) <= 200, "vídeo {video} ms, audio {audio} ms");
}

#[cfg(test)]
#[test]
fn short_buffer_runs_without_vertical_destination() {
    use super::clip::ClipKind;
    let files = tempfile::tempdir().unwrap();
    let (mut cfg, _received) = live_test_config(&files);
    vertical_test_config(&mut cfg);
    let (engine, _preview) = Engine::new(&cfg);
    engine.start_stream(&cfg).unwrap();
    // Sin pedirlo, el búfer vertical no corre (ni gasta un codificador).
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(engine.stats().clips[1], shorts_on_demand_state());
    assert!(engine.shorts_on_demand());
    engine.request_shorts(&cfg);
    assert!(!engine.shorts_on_demand());
    let ready = wait_until(10, || engine.stats().clips[1] == ClipState::Ready);
    let clip = engine.take_clip(ClipKind::Short);
    engine.stop_stream();
    engine.wait_for_outputs();
    engine.shutdown();
    assert!(ready, "el short se prepara aunque ningún destino emita en vertical");
    let clip = clip.unwrap();
    assert_eq!((clip.info.width, clip.info.height), (360, 640));
    assert!(!clip.info.hevc, "el vertical va en H.264");
}

#[cfg(test)]
#[test]
fn no_short_when_vertical_is_off() {
    use super::clip::ClipKind;
    let files = tempfile::tempdir().unwrap();
    let (cfg, _received) = live_test_config(&files);
    let (engine, _preview) = Engine::new(&cfg);
    engine.start_stream(&cfg).unwrap();
    assert!(wait_until(10, || engine.stats().clips[0] == ClipState::Ready));
    let stats = engine.stats();
    let short = engine.take_clip(ClipKind::Short);
    engine.stop_stream();
    engine.wait_for_outputs();
    engine.shutdown();
    assert_eq!(stats.clips[1], ClipState::Off);
    assert!(short.is_err());
}

#[cfg(test)]
#[test]
fn stopping_stream_drops_buffers_and_their_encoders() {
    let files = tempfile::tempdir().unwrap();
    let (mut cfg, _received) = live_test_config(&files);
    vertical_test_config(&mut cfg);
    let (engine, _preview) = Engine::new(&cfg);
    engine.start_stream(&cfg).unwrap();
    // El búfer vertical arranca a demanda: como al pulsar «Short».
    engine.request_shorts(&cfg);
    assert!(wait_until(10, || engine.stats().clips == [ClipState::Ready, ClipState::Ready]));
    engine.stop_stream();
    let stats = engine.stats();
    let session = engine.inner.session.lock().is_some();
    engine.wait_for_outputs();
    engine.shutdown();
    assert_eq!(stats.clips, [ClipState::Off, ClipState::Off]);
    assert!(!session, "sin directo no queda ningún codificador");
}

#[cfg(test)]
#[test]
fn turning_vertical_off_mid_stream_closes_its_buffer() {
    let files = tempfile::tempdir().unwrap();
    let (mut cfg, _received) = live_test_config(&files);
    vertical_test_config(&mut cfg);
    let (engine, _preview) = Engine::new(&cfg);
    engine.start_stream(&cfg).unwrap();
    // El búfer vertical arranca a demanda: como al pulsar «Short».
    engine.request_shorts(&cfg);
    assert!(wait_until(10, || engine.stats().clips == [ClipState::Ready, ClipState::Ready]));
    cfg.vertical.enabled = false;
    engine.sync_clip_buffers(&cfg);
    let stats = engine.stats();
    let vertical = engine.hub(Canvas::Vertical).is_some();
    engine.stop_stream();
    engine.wait_for_outputs();
    engine.shutdown();
    assert_eq!(stats.clips, [ClipState::Ready, ClipState::Off]);
    assert!(!vertical, "se suelta el codificador vertical");
}

#[cfg(test)]
#[test]
fn clip_of_a_running_encoder_has_its_video_header() {
    use super::clip::ClipKind;
    let files = tempfile::tempdir().unwrap();
    let (mut cfg, _received) = live_test_config(&files);
    cfg.output.record_quality = crate::config::RecordQuality::SameAsStream;
    let (engine, _preview) = Engine::new(&cfg);
    // Grabando con la calidad del directo, el codificador ya funciona al empezar el directo.
    engine.start_record(&cfg).unwrap();
    std::thread::sleep(Duration::from_millis(1000));
    engine.start_stream(&cfg).unwrap();
    assert!(wait_until(10, || engine.stats().clips[0] == ClipState::Ready));
    std::thread::sleep(Duration::from_millis(500));
    let clip = engine.take_clip(ClipKind::Clip);
    engine.stop_stream();
    engine.stop_record();
    engine.wait_for_outputs();
    engine.shutdown();
    let clip = clip.unwrap();
    assert!(!clip.headers.video.is_empty(), "sin cabecera, el MP4 no se puede reproducir");
}

#[cfg(test)]
#[test]
fn closing_waits_for_a_clip_being_saved() {
    use super::clip::ClipKind;
    let files = tempfile::tempdir().unwrap();
    let (cfg, _received) = live_test_config(&files);
    let (engine, _preview) = Engine::new(&cfg);
    engine.start_stream(&cfg).unwrap();
    assert!(wait_until(10, || engine.stats().clips[0] == ClipState::Ready), "{:?}", engine.stats().clips);
    std::thread::sleep(Duration::from_secs(2));
    let clip = engine.take_clip(ClipKind::Clip).unwrap();
    let done = engine.save_clip(files.path().to_path_buf(), "clip.mp4".into(), clip);
    engine.stop_stream();
    engine.shutdown();
    // Lo que hace la app al cerrar: después de esto el clip está entero.
    engine.wait_for_outputs();
    let path = done.try_recv().expect("al cerrar se espera al clip").unwrap();
    assert_eq!(mp4_tracks(&path).len(), 2);
}

/// ¿Se prepara el búfer de shorts verticales en este directo? Si el vertical
/// se emite, su codificador ya está en marcha. Si no, sería uno más sólo para
/// los shorts: no con el directo por software (dos x264 a la vez) ni en modo
/// «equipo modesto» (una sola codificación).
/// Lo que muestra el botón de short cuando `shorts_mode` lo salta.
fn shorts_skipped_state() -> ClipState {
    ClipState::Failed(
        tr(
            "Sin shorts en este directo: en este equipo serían una segunda codificación. Emite también en vertical para tenerlos.",
            "No shorts in this stream: on this computer they'd be a second encode. Stream vertically too to get them.",
        )
        .to_string(),
    )
}

/// Qué hace el búfer de shorts verticales en un directo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShortsMode {
    /// Sin lienzo vertical.
    Off,
    /// Sería una segunda codificación en un equipo sin gráfica o en modo modesto.
    Skipped,
    /// Listo para arrancar al pulsar «Short»; hasta entonces no gasta nada.
    OnDemand,
    Running,
}

/// El búfer vertical es un segundo codificador a 1080×1920 durante todo el
/// directo: sólo corre si el vertical ya se emite o si se pidió.
fn shorts_mode(enabled: bool, vertical_streamed: bool, main_hardware: Option<bool>, light_mode: bool, requested: bool) -> ShortsMode {
    if !enabled {
        ShortsMode::Off
    } else if vertical_streamed {
        ShortsMode::Running
    } else if light_mode || main_hardware == Some(false) {
        ShortsMode::Skipped
    } else if requested {
        ShortsMode::Running
    } else {
        ShortsMode::OnDemand
    }
}

fn shorts_on_demand_state() -> ClipState {
    ClipState::Failed(
        tr(
            "Pulsa «Short» para empezar a guardar lo último en vertical (usa la gráfica desde entonces hasta el final del directo).",
            "Press «Short» to start keeping the last minutes in vertical (it uses the GPU from then until the stream ends).",
        )
        .to_string(),
    )
}

/// ¿La grabación debe usar el vídeo del directo en vez de su propio
/// codificador? Sólo si ya hay un directo y el suyo sería por software (dos
/// x264 a la vez son lo que más carga un procesador modesto) o el modo
/// «equipo modesto» lo pide (una sola codificación también en la gráfica).
fn share_stream_encoder(record_hardware: Option<bool>, streaming: bool, light_mode: bool) -> bool {
    streaming && (record_hardware == Some(false) || (light_mode && record_hardware.is_some()))
}

#[cfg(test)]
mod started_line_tests {
    use super::{SessionInfo, started_line};

    /// La línea del registro dice con qué sale el directo, no lo elegido:
    /// con la calidad automática o un codificador de reserva, no coinciden.
    #[test]
    fn the_log_says_what_the_stream_really_carries() {
        let main = SessionInfo { width: 1280, height: 720, fps: 60, video_kbps: 3100, audio_kbps: 160, hevc: false };
        let line = started_line(&["Kick"], &[(main, Some(false))]);
        assert_eq!(line, "Emisión iniciada: Kick · 1280×720@60 a 3100 kbps (software) · audio 160 kbps");
        let vertical = SessionInfo { width: 1080, height: 1920, fps: 60, video_kbps: 5600, audio_kbps: 160, hevc: false };
        let main = SessionInfo { width: 1920, height: 1080, ..vertical };
        let line = started_line(&["Kick", "TikTok"], &[(main, Some(true)), (vertical, Some(true))]);
        assert_eq!(line, "Emisión iniciada: Kick, TikTok · 1920×1080@60 a 5600 kbps (hardware) + 1080×1920@60 a 5600 kbps (hardware) · audio 160 kbps");
    }
}

#[cfg(test)]
mod shorts_buffer_tests {
    use super::{ShortsMode, shorts_mode};

    /// El búfer vertical (un segundo codificador a 1080×1920) sólo corre si
    /// se pide pulsando «Short» o si el vertical ya se emite (entonces ya se
    /// codifica). Antes corría en todo directo con lienzo vertical y GPU.
    #[test]
    fn the_shorts_buffer_runs_only_on_demand() {
        assert_eq!(shorts_mode(true, false, Some(true), false, false), ShortsMode::OnDemand, "sin pedirlo, no corre");
        assert_eq!(shorts_mode(true, false, Some(true), false, true), ShortsMode::Running, "pedido, con GPU");
        assert_eq!(shorts_mode(true, true, Some(true), false, false), ShortsMode::Running, "si el vertical se emite, ya se codifica");
        assert_eq!(shorts_mode(false, false, Some(true), false, true), ShortsMode::Off, "sin lienzo vertical, nunca");
    }

    /// Sin gráfica que codifique, los shorts verticales serían un segundo x264
    /// a 1080p60 junto al del directo: en un equipo modesto lo cortaría.
    #[test]
    fn without_a_gpu_the_shorts_buffer_waits_for_a_vertical_stream() {
        assert_eq!(shorts_mode(true, false, Some(false), false, true), ShortsMode::Skipped);
        assert_eq!(shorts_mode(true, true, Some(false), false, false), ShortsMode::Running);
    }

    #[test]
    fn the_skipped_shorts_button_says_why() {
        let super::ClipState::Failed(reason) = super::shorts_skipped_state() else { panic!() };
        assert!(reason.contains("vertical"), "{reason}");
        let super::ClipState::Failed(reason) = super::shorts_on_demand_state() else { panic!() };
        assert!(reason.contains("Short"), "{reason}");
    }

    #[test]
    fn in_modest_mode_the_shorts_buffer_waits_for_a_vertical_stream() {
        assert_eq!(shorts_mode(true, false, Some(true), true, true), ShortsMode::Skipped);
        assert_eq!(shorts_mode(true, true, Some(true), true, false), ShortsMode::Running);
    }
}

#[cfg(test)]
mod record_codec_tests {
    use super::{record_kinds, share_stream_encoder};

    #[test]
    fn without_a_gpu_the_recording_reuses_the_stream() {
        assert!(share_stream_encoder(Some(false), true, false));
        assert!(!share_stream_encoder(Some(false), false, false), "grabando sin directo, su propia calidad");
        assert!(!share_stream_encoder(Some(true), true, false), "con GPU, cada uno el suyo");
        assert!(!share_stream_encoder(None, true, false));
    }

    #[test]
    fn in_modest_mode_the_recording_always_reuses_the_stream() {
        assert!(share_stream_encoder(Some(true), true, true), "una sola codificación aunque haya GPU");
        assert!(!share_stream_encoder(Some(true), false, true), "sin directo, la grabación tiene la suya");
    }
    use crate::config::{EncoderKind, RecordCodec};

    #[test]
    fn hevc_recording_falls_back_to_h264() {
        assert_eq!(record_kinds(RecordCodec::Hevc), vec![EncoderKind::HevcHardware, EncoderKind::H264Hardware]);
        assert_eq!(record_kinds(RecordCodec::H264), vec![EncoderKind::H264Hardware]);
    }
}

#[cfg(test)]
#[test]
fn a_bad_server_url_does_not_stop_the_others() {
    use crate::config::Platform;
    let files = tempfile::tempdir().unwrap();
    let (mut cfg, received) = live_test_config(&files);
    let mut broken = Destination::new(Platform::Custom);
    broken.name = "Roto".into();
    broken.key = "x".into();
    broken.enabled = true;
    broken.server = "htp://mal escrito".into();
    cfg.destinations.push(broken);
    let (engine, _preview) = Engine::new(&cfg);
    let started = engine.start_stream(&cfg);
    let got_video = received.recv_timeout(Duration::from_secs(3)).is_ok();
    engine.stop_stream();
    engine.wait_for_outputs();
    engine.shutdown();
    assert!(started.is_ok(), "{started:?}");
    assert!(got_video, "el destino bueno recibe la emisión");
}

#[cfg(test)]
#[test]
fn only_bad_server_urls_refuse_to_start() {
    let files = tempfile::tempdir().unwrap();
    let (mut cfg, _received) = live_test_config(&files);
    cfg.destinations[0].server = "htp://mal".into();
    let (engine, _preview) = Engine::new(&cfg);
    let started = engine.start_stream(&cfg);
    engine.shutdown();
    assert!(started.is_err());
}
