//! Codificador de vídeo en Linux: NVENC, VA-API o x264 a través de GStreamer
//! (ver `platform::video_encode`). Aquí se pasa lo que sale (Annex-B) a lo que
//! espera FLV: NALUs con prefijo de longitud y la cabecera de secuencia
//! (`avcC` / `hvcC`) armada a partir de los SPS/PPS/VPS.
//!
//! Los tipos públicos y el reloj de keyframes son los de `engine/video_encoder.rs`
//! (macOS); al cambiar uno, cambiar el otro.

use super::flv::{self, MediaPacket};
use super::sys::PixelBuffer;
use crate::config::{EncoderKind, H264Profile, RateControl};
use anyhow::{Result, anyhow};
use parking_lot::Mutex;
use platform::video_encode::{self, Codec, Packet, Settings};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct VideoEncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub keyframe_sec: u32,
    pub kind: EncoderKind,
    pub profile: H264Profile,
    pub rate_control: RateControl,
    /// `true` en directo (baja latencia); `false` en grabación local.
    pub real_time: bool,
    /// Calidad constante (0.0..=1.0). En Linux no se usa: va por bitrate.
    pub quality: Option<f32>,
}

pub type PacketSink = Box<dyn Fn(MediaPacket) + Send + Sync>;

/// Para qué hace falta un keyframe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyframeNeed {
    /// Un destino o una grabación empieza (o se resincroniza): en el siguiente frame.
    Now,
    /// Un destino descartó frames por congestión: basta el siguiente GOP.
    Recovery,
}

/// Pide un keyframe en la pista indicada (`None`: todas).
pub type KeyframeRequester = Arc<dyn Fn(Option<u8>, KeyframeNeed) + Send + Sync>;

/// Momento del lienzo de un frame (ver la versión de macOS).
#[derive(Clone, Copy, Debug)]
pub struct FrameTick {
    pub index: u64,
    pub fps: u32,
    pub align: u64,
}

const RECOVERY_MAX_WAIT_SEC: u64 = 3;
const NO_GOP: u64 = u64::MAX;

/// Cuándo va cada keyframe; las calidades de una conexión lo comparten.
pub struct KeyframeClock(Mutex<ClockState>);

struct ClockState {
    now: bool,
    recovery: bool,
    last_gop: u64,
    last_key_tick: u64,
    decided: Option<(u64, bool)>,
}

impl KeyframeClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(ClockState {
            now: true,
            recovery: false,
            last_gop: NO_GOP,
            last_key_tick: NO_GOP,
            decided: None,
        })))
    }

    fn request(&self, need: KeyframeNeed) {
        let mut state = self.0.lock();
        match need {
            KeyframeNeed::Now => state.now = true,
            KeyframeNeed::Recovery => state.recovery = true,
        }
    }

    fn decide(&self, tick: FrameTick, keyframe_sec: u32) -> bool {
        let mut state = self.0.lock();
        if let Some((index, keyframe)) = state.decided
            && index == tick.index
        {
            return keyframe;
        }
        if !tick.index.is_multiple_of(tick.align.max(1)) {
            return false;
        }
        let fps = u64::from(tick.fps.max(1));
        let gop_ticks = (fps * u64::from(keyframe_sec.clamp(1, 10))).max(1);
        let gop = tick.index / gop_ticks;
        let scheduled = std::mem::replace(&mut state.last_gop, gop) != gop;
        let now = std::mem::take(&mut state.now);
        let recovery = state.recovery && {
            let max_wait = RECOVERY_MAX_WAIT_SEC * fps;
            let until_next = gop_ticks - tick.index % gop_ticks;
            let last = state.last_key_tick;
            until_next > max_wait && (last == NO_GOP || tick.index.saturating_sub(last) >= max_wait)
        };
        let keyframe = scheduled || now || recovery;
        if keyframe {
            state.recovery = false;
            state.last_key_tick = tick.index;
        }
        state.decided = Some((tick.index, keyframe));
        keyframe
    }
}

/// Entre dos intentos de recrear el codificador.
const REBUILD_COOLDOWN: Duration = Duration::from_secs(2);
/// Tantas recreaciones en `REBUILD_WINDOW`: el codificador de la gráfica no
/// aguanta y se pasa al del procesador (sólo H.264: HEVC no tiene).
const REBUILDS_BEFORE_CPU: usize = 3;
const REBUILD_WINDOW: Duration = Duration::from_secs(60);

/// Anota una recreación en `now`; ¿toca dejar la gráfica?
fn too_many_rebuilds(recent: &mut Vec<Instant>, now: Instant) -> bool {
    recent.retain(|at| now.duration_since(*at) < REBUILD_WINDOW);
    recent.push(now);
    recent.len() >= REBUILDS_BEFORE_CPU
}

/// El siguiente codificador que probar si `current` falla una y otra vez: el
/// próximo en preferencia que funcione aquí y no haya fallado ya (x264 el
/// último, sólo en H.264). `None` si no queda otro: se insiste con el mismo.
fn next_backend(settings: &Settings, current: video_encode::Backend) -> Option<video_encode::Backend> {
    video_encode::candidates(settings.codec, true)
        .into_iter()
        .find(|b| *b != current && !settings.avoid.contains(b) && video_encode::works(*b, settings.codec))
}

/// Lo que comparte la salida del codificador con `VideoEncoder`.
struct Output {
    sink: PacketSink,
    hevc: bool,
    track: u8,
    params: Mutex<ParamSets>,
    last_config: Mutex<Vec<u8>>,
    encoded: AtomicU64,
    #[cfg(windows)]
    last_direct_pts: AtomicU64,
    #[cfg(windows)]
    delivery: Mutex<WindowsDelivery>,
}

#[cfg(windows)]
#[derive(Default)]
struct WindowsDelivery {
    direct: bool,
    last_pts: Option<u64>,
}

#[cfg(windows)]
impl WindowsDelivery {
    fn accept(&mut self, direct: bool, pts: u64) -> Option<u64> {
        if self.direct != direct {
            return None;
        }
        let pts = pts.max(self.last_pts.map_or(0, |last| last.saturating_add(1)));
        self.last_pts = Some(pts);
        Some(pts)
    }
}

#[cfg(windows)]
fn retry_direct_window(previous: Option<u32>, selected: Option<u32>) -> bool {
    previous.zip(selected).is_some_and(|(old, new)| old != new)
}

#[cfg(windows)]
enum VideoRoute {
    Unselected,
    Direct { window: u32, video: video_encode::DirectVideo },
    Ram { last_window: Option<u32> },
}

#[cfg(all(windows, test))]
#[test]
fn ram_only_retries_direct_capture_when_a_different_window_is_selected() {
    assert!(!retry_direct_window(Some(7), Some(7)));
    assert!(!retry_direct_window(Some(7), None));
    assert!(!retry_direct_window(None, Some(9)));
    assert!(retry_direct_window(Some(7), Some(9)));
}

#[cfg(all(windows, test))]
#[test]
fn changing_the_windows_route_rejects_old_packets_and_preserves_the_timeline() {
    let mut out = WindowsDelivery::default();
    assert_eq!(out.accept(false, 3000), Some(3000));
    out.direct = true;
    assert_eq!(out.accept(false, 3060), None);
    assert_eq!(out.accept(true, 2990), Some(3001));
    assert_eq!(out.accept(true, 3017), Some(3017));
    out.direct = false;
    assert_eq!(out.accept(true, 3050), None);
    assert_eq!(out.accept(false, 3017), Some(3018));
}

pub struct VideoEncoder {
    encoder: Mutex<video_encode::VideoEncoder>,
    #[cfg(windows)]
    route: Mutex<VideoRoute>,
    #[cfg(windows)]
    direct_keyframe: std::sync::atomic::AtomicBool,
    settings: Mutex<Settings>,
    out: Arc<Output>,
    cfg: VideoEncoderConfig,
    keyframes: Arc<KeyframeClock>,
    bitrate_kbps: AtomicU32,
    failed: AtomicU64,
    last_rebuild: Mutex<Option<Instant>>,
    /// Recreaciones recientes (ver `too_many_rebuilds`).
    rebuilds: Mutex<Vec<Instant>>,
    /// Frames perdidos por codificadores ya sustituidos.
    dropped_before: AtomicU64,
}

impl VideoEncoder {
    pub fn new(cfg: &VideoEncoderConfig, sink: PacketSink) -> Result<Self> {
        Self::new_track(cfg, 0, (cfg.width, cfg.height), sink)
    }

    pub fn new_track(cfg: &VideoEncoderConfig, track: u8, input_size: (u32, u32), sink: PacketSink) -> Result<Self> {
        Self::new_in_group(cfg, track, input_size, sink, KeyframeClock::new())
    }

    /// Acepta frames de cualquier tamaño: se escalan al de `cfg`.
    pub fn new_in_group(
        cfg: &VideoEncoderConfig,
        track: u8,
        _input_size: (u32, u32),
        sink: PacketSink,
        keyframes: Arc<KeyframeClock>,
    ) -> Result<Self> {
        let kbps = cfg.bitrate_kbps.max(100);
        let settings = Settings {
            codec: if cfg.kind.is_hevc() { Codec::Hevc } else { Codec::H264 },
            width: even(cfg.width),
            height: even(cfg.height),
            fps: cfg.fps.max(1),
            bitrate_kbps: kbps,
            keyframe_interval: cfg.fps.max(1) * cfg.keyframe_sec.clamp(1, 10),
            profile: match cfg.profile {
                H264Profile::Baseline => "baseline",
                H264Profile::Main => "main",
                H264Profile::High => "high",
            },
            cbr: cfg.rate_control == RateControl::Cbr,
            real_time: cfg.real_time,
            prefer_hardware: cfg.kind != EncoderKind::H264Software,
            avoid: Vec::new(),
        };
        let out = Arc::new(Output {
            sink,
            hevc: cfg.kind.is_hevc(),
            track,
            params: Mutex::default(),
            last_config: Mutex::default(),
            encoded: AtomicU64::new(0),
            #[cfg(windows)]
            last_direct_pts: AtomicU64::new(0),
            #[cfg(windows)]
            delivery: Mutex::default(),
        });
        let encoder = open(&settings, &out)?;
        Ok(Self {
            encoder: Mutex::new(encoder),
            #[cfg(windows)]
            route: Mutex::new(VideoRoute::Unselected),
            #[cfg(windows)]
            direct_keyframe: std::sync::atomic::AtomicBool::new(false),
            settings: Mutex::new(settings),
            out,
            cfg: cfg.clone(),
            keyframes,
            bitrate_kbps: AtomicU32::new(kbps),
            failed: AtomicU64::new(0),
            last_rebuild: Mutex::new(None),
            rebuilds: Mutex::default(),
            dropped_before: AtomicU64::new(0),
        })
    }

    /// ¿Codifica la GPU?
    pub fn hardware(&self) -> Option<bool> {
        #[cfg(windows)]
        if matches!(*self.route.lock(), VideoRoute::Direct { .. }) {
            return Some(true);
        }
        Some(self.encoder.lock().backend().is_hardware())
    }

    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps.load(Ordering::Relaxed)
    }

    /// Cambia el bitrate sin reiniciar el codificador (bitrate dinámico).
    pub fn set_bitrate(&self, kbps: u32) -> bool {
        let kbps = kbps.clamp(100, 500_000);
        let ok = self.encoder.lock().set_bitrate(kbps);
        #[cfg(windows)]
        let ok = {
            let route = self.route.lock();
            if let VideoRoute::Direct { video, .. } = &*route {
                video.set_bitrate(kbps);
                true
            } else {
                ok
            }
        };
        if ok {
            self.bitrate_kbps.store(kbps, Ordering::Relaxed);
            self.settings.lock().bitrate_kbps = kbps;
        }
        ok
    }

    /// Pide un keyframe (a todo su grupo, si comparte reloj).
    pub fn request(&self, need: KeyframeNeed) {
        self.keyframes.request(need);
        // El camino directo no pasa por KeyframeClock::decide. También debe
        // recibir Recovery aunque la fuente entregue menos fps de los pedidos.
        #[cfg(windows)]
        self.direct_keyframe.store(true, Ordering::Relaxed);
    }

    /// Al fallar D3D11 se vuelve al pipeline común. Si se elige otra ventana
    /// apta, se puede abrir de nuevo la ruta directa una vez para ese HWND.
    #[cfg(windows)]
    pub fn drive_direct(&self, window: Option<u32>, started: Instant, handoff: Option<(u32, &super::capture::FrameSlot)>) -> bool {
        let mut route = self.route.lock();
        match &*route {
            VideoRoute::Ram { last_window } if !retry_direct_window(*last_window, window) => return false,
            VideoRoute::Direct { window: current, video } => {
                if window == Some(*current) && !video.failed() {
                    if self.direct_keyframe.swap(false, Ordering::Relaxed) {
                        video.request_keyframe();
                    }
                    return true;
                }
                let reason = if window != Some(*current) { "cambió la escena o la salida" } else { "fallo o espera agotada de D3D11" };
                if let Some((id, slot)) = handoff
                    && id == *current && !video.failed()
                {
                    let start = Instant::now();
                    let frame = video.finish_with_preview();
                    log::info!("Relevo D3D11 a RAM: muestra_nueva={} espera_ms={:.2}", frame.is_some(), start.elapsed().as_secs_f64() * 1000.);
                    if let Some(frame) = frame {
                        slot.publish(frame);
                    }
                }
                self.dropped_before.fetch_add(video.frames_dropped(), Ordering::Relaxed);
                *route = VideoRoute::Ram { last_window: Some(*current) };
                self.out.select_windows_delivery(false);
                self.keyframes.request(KeyframeNeed::Now);
                log::info!("Vídeo Windows: se pasa de D3D11 directo a la ruta por RAM ({reason})");
                return false;
            }
            VideoRoute::Unselected | VideoRoute::Ram { .. } => {}
        }
        if std::env::var_os("STREAMLET_DIRECT_VIDEO").is_some_and(|v| v == "0") {
            log::info!("Vídeo Windows: ruta común solicitada con STREAMLET_DIRECT_VIDEO=0");
        } else if let Some(window) = window {
            let out = self.out.clone();
            let settings = self.settings.lock().clone();
            if settings.prefer_hardware && settings.codec == Codec::H264 {
                let sink = Box::new(move |packet: Packet<'_>| {
                    deliver_windows_packet(&out, packet, true);
                });
                self.out.select_windows_delivery(true);
                match video_encode::DirectVideo::start(window, settings, started, sink) {
                    Ok(video) => {
                        *route = VideoRoute::Direct { window, video };
                        return true;
                    }
                    Err(error) => {
                        self.out.select_windows_delivery(false);
                        self.keyframes.request(KeyframeNeed::Now);
                        log::warn!("No se pudo arrancar el vídeo D3D11 directo: {error}");
                    }
                }
            }
        }
        *route = VideoRoute::Ram { last_window: window };
        false
    }

    /// Sólo el compositor publica en el slot compartido. Así, al pasar a RAM
    /// ningún callback tardío de la rama D3D11 puede sobrescribir sus cuadros.
    #[cfg(windows)]
    pub fn share_preview(&self, slot: &super::capture::FrameSlot, due: bool) -> bool {
        let route = self.route.lock();
        let VideoRoute::Direct { video, .. } = &*route else { return false };
        let ready = video.shared_ready();
        if let Some(frame) = video.poll_preview(due || !ready) {
            slot.publish(frame);
        }
        ready
    }

    #[cfg(test)]
    pub fn encode(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64) -> bool {
        let fps = self.cfg.fps.max(1);
        let tick = FrameTick { index: pts_ms * u64::from(fps) / 1000, fps, align: 1 };
        self.encode_at(frame, pts_ms, duration_ms, tick)
    }

    /// Tamaño de lo que sale codificado.
    pub fn output_size(&self) -> (u32, u32) {
        (even(self.cfg.width), even(self.cfg.height))
    }

    pub fn encode_at(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64, tick: FrameTick) -> bool {
        #[cfg(windows)]
        let pts_ms = {
            let last = self.out.last_direct_pts.load(Ordering::Relaxed);
            pts_ms.max(last)
        };
        // La copia ya reducida en la GPU, si el compositor la hizo: así no
        // se escala en la CPU.
        let (w, h) = self.output_size();
        let frame = frame.rendition(w, h).unwrap_or(frame);
        let keyframe = self.keyframes.decide(tick, self.cfg.keyframe_sec);
        let ok = {
            let encoder = self.encoder.lock();
            !encoder.failed() && encoder.push(frame, pts_ms, duration_ms, keyframe)
        };
        if !ok {
            self.failed.fetch_add(1, Ordering::Relaxed);
            if keyframe {
                self.keyframes.request(KeyframeNeed::Now);
            }
            self.rebuild();
        }
        ok
    }

    /// El codificador falló (la GPU se reinició, se acabó la memoria…): uno nuevo.
    fn rebuild(&self) {
        {
            let mut last = self.last_rebuild.lock();
            if last.is_some_and(|at| at.elapsed() < REBUILD_COOLDOWN) {
                return;
            }
            *last = Some(Instant::now());
        }
        // Antes que `settings`: `set_bitrate` los toma en este orden.
        let current = self.encoder.lock().backend();
        let settings = {
            let mut settings = self.settings.lock();
            if current.is_hardware()
                && settings.prefer_hardware
                && too_many_rebuilds(&mut self.rebuilds.lock(), Instant::now())
                && let Some(next) = next_backend(&settings, current)
            {
                // Otra gráfica antes que el procesador: en un portátil con dos
                // GPU, si NVENC no abre sesión, AMF o Quick Sync suelen poder.
                log::warn!("El codificador {} falla una y otra vez: se pasa a {}", current.label(), next.label());
                settings.avoid.push(current);
                self.rebuilds.lock().clear();
            }
            settings.clone()
        };
        match open(&settings, &self.out) {
            Ok(fresh) => {
                let old = std::mem::replace(&mut *self.encoder.lock(), fresh);
                self.dropped_before.fetch_add(old.frames_dropped(), Ordering::Relaxed);
                self.keyframes.request(KeyframeNeed::Now);
                log::info!("Codificador de vídeo recreado");
            }
            Err(e) => log::error!("No se pudo recrear el codificador de vídeo: {e:#}"),
        }
    }

    pub fn frames_encoded(&self) -> u64 {
        self.out.encoded.load(Ordering::Relaxed)
    }

    /// Frames que el codificador no llegó a procesar a tiempo.
    pub fn frames_dropped(&self) -> u64 {
        let dropped = self.dropped_before.load(Ordering::Relaxed) + self.encoder.lock().frames_dropped();
        #[cfg(windows)]
        if let VideoRoute::Direct { video, .. } = &*self.route.lock() {
            return dropped + video.frames_dropped();
        }
        dropped
    }

    pub fn frames_failed(&self) -> u64 {
        self.failed.load(Ordering::Relaxed)
    }
}

fn even(v: u32) -> u32 {
    (v.max(2) + 1) & !1
}

fn open(settings: &Settings, out: &Arc<Output>) -> Result<video_encode::VideoEncoder> {
    let out = out.clone();
    // Un codificador nuevo vuelve a mandar la cabecera.
    out.last_config.lock().clear();
    let output = Box::new(move |packet: Packet<'_>| {
        #[cfg(windows)]
        deliver_windows_packet(&out, packet, false);
        #[cfg(not(windows))]
        on_packet(&out, packet);
    });
    video_encode::VideoEncoder::new(settings, output).map_err(|e| {
        anyhow!(crate::trf!(
            "No se pudo abrir el codificador de vídeo: {e}",
            "Could not open the video encoder: {e}"
        ))
    })
}

#[cfg(windows)]
impl Output {
    fn select_windows_delivery(&self, direct: bool) {
        let mut delivery = self.delivery.lock();
        delivery.direct = direct;
        *self.params.lock() = ParamSets::default();
        self.last_config.lock().clear();
    }
}

#[cfg(windows)]
fn deliver_windows_packet(out: &Output, mut packet: Packet<'_>, direct: bool) {
    // El encoder por RAM puede conservar cuadros al empezar WGC. La misma
    // exclusión cubre la selección de ruta, el PTS y la entrega del paquete.
    let mut delivery = out.delivery.lock();
    let Some(pts) = delivery.accept(direct, packet.pts_ms) else { return };
    packet.pts_ms = pts;
    if direct {
        out.last_direct_pts.store(pts.saturating_add(1), Ordering::Relaxed);
    }
    on_packet(out, packet);
}

fn on_packet(out: &Output, packet: Packet<'_>) {
    let ts_ms = packet.pts_ms.min(u64::from(u32::MAX)) as u32;
    let mut body = Vec::with_capacity(packet.data.len() + 16);
    let mut keyframe = packet.keyframe;
    {
        let mut params = out.params.lock();
        for nal in nal_units(packet.data) {
            let kind = nal_type(nal, out.hevc);
            if params.take(nal, kind, out.hevc) {
                continue;
            }
            if is_aud(kind, out.hevc) {
                continue;
            }
            keyframe |= is_idr(kind, out.hevc);
            body.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            body.extend_from_slice(nal);
        }
        if keyframe && let Some(config) = params.config(out.hevc) {
            let mut last = out.last_config.lock();
            if *last != config {
                let mut header = flv::video_sequence_header_track(&config, out.hevc, out.track);
                header.ts_ms = ts_ms;
                (out.sink)(header);
                *last = config;
            }
        }
    }
    if body.is_empty() {
        return;
    }
    // Sin frames B: el desfase de composición es 0.
    let len = body.len();
    let packet = flv::video_frame_track(len, keyframe, ts_ms, 0, out.hevc, out.track, |dst| {
        dst.extend_from_slice(&body);
        true
    });
    if let Some(packet) = packet {
        out.encoded.fetch_add(1, Ordering::Relaxed);
        (out.sink)(packet);
    }
}

// ---------- Annex-B ----------

/// Las NAL de un flujo Annex-B (separadas por 00 00 01 / 00 00 00 01).
fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (n, &start) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(data.len(), |next| next - 3);
        // Los ceros del siguiente código de inicio de 4 bytes no son de esta NAL.
        while end > start && data[end - 1] == 0 {
            end -= 1;
        }
        if end > start {
            out.push(&data[start..end]);
        }
    }
    out
}

fn nal_type(nal: &[u8], hevc: bool) -> u8 {
    match nal.first() {
        Some(b) if hevc => (b >> 1) & 0x3F,
        Some(b) => b & 0x1F,
        None => 0,
    }
}

fn is_idr(kind: u8, hevc: bool) -> bool {
    if hevc { (16..=21).contains(&kind) } else { kind == 5 }
}

fn is_aud(kind: u8, hevc: bool) -> bool {
    if hevc { kind == 35 } else { kind == 9 }
}

/// Los últimos conjuntos de parámetros vistos.
#[derive(Default)]
struct ParamSets {
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

impl ParamSets {
    /// Guarda la NAL si es un conjunto de parámetros (y entonces no va en el frame).
    fn take(&mut self, nal: &[u8], kind: u8, hevc: bool) -> bool {
        let slot = match (hevc, kind) {
            (true, 32) => &mut self.vps,
            (true, 33) | (false, 7) => &mut self.sps,
            (true, 34) | (false, 8) => &mut self.pps,
            _ => return false,
        };
        *slot = Some(nal.to_vec());
        true
    }

    fn config(&self, hevc: bool) -> Option<Vec<u8>> {
        if hevc {
            hvcc(self.vps.as_deref()?, self.sps.as_deref()?, self.pps.as_deref()?)
        } else {
            avcc(self.sps.as_deref()?, self.pps.as_deref()?)
        }
    }
}

/// AVCDecoderConfigurationRecord (ISO 14496-15 §5.2.4.1).
fn avcc(sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    if sps.len() < 4 {
        return None;
    }
    let mut out = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1);
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    Some(out)
}

/// HEVCDecoderConfigurationRecord (ISO 14496-15 §8.3.3.1). El perfil, el
/// nivel y sus banderas se copian del `profile_tier_level` del SPS.
fn hvcc(vps: &[u8], sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    let rbsp = unescape(sps);
    // 2 bytes de cabecera NAL + 1 (vps_id, max_sub_layers, nesting) + 12 de perfil general.
    let ptl = rbsp.get(3..15)?;
    let mut out = vec![1];
    out.extend_from_slice(ptl);
    out.extend_from_slice(&[
        0xF0, 0x00, // min_spatial_segmentation_idc = 0
        0xFC,       // parallelismType = 0
        0xFD,       // chroma_format_idc = 1 (4:2:0)
        0xF8,       // bit_depth_luma_minus8 = 0
        0xF8,       // bit_depth_chroma_minus8 = 0
        0x00, 0x00, // avgFrameRate
        0x0F,       // constantFrameRate 0, numTemporalLayers 1, temporalIdNested 1, lengthSizeMinusOne 3
        3,          // numOfArrays
    ]);
    for (kind, nal) in [(32u8, vps), (33, sps), (34, pps)] {
        out.push(0x80 | kind);
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        out.extend_from_slice(nal);
    }
    Some(out)
}

/// Quita los bytes de prevención de emulación (00 00 03 → 00 00).
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

#[cfg(test)]
mod rebuild_tests {
    use super::*;

    #[test]
    fn three_rebuilds_in_a_minute_leave_the_gpu() {
        let start = Instant::now();
        let mut recent = Vec::new();
        assert!(!too_many_rebuilds(&mut recent, start));
        assert!(!too_many_rebuilds(&mut recent, start + Duration::from_secs(10)));
        assert!(too_many_rebuilds(&mut recent, start + Duration::from_secs(20)));
        // Espaciadas, nunca.
        let mut recent = Vec::new();
        assert!((0..10).all(|i| !too_many_rebuilds(&mut recent, start + Duration::from_secs(i * 40))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::sys::{BufferPool, ColorMatrix};
    use platform::cv::format;

    #[test]
    fn splits_annex_b_into_nal_units() {
        let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9];
        let nals = nal_units(&data);
        assert_eq!(nals, vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 9, 9][..]]);
        assert_eq!(nals.iter().map(|n| nal_type(n, false)).collect::<Vec<_>>(), vec![7, 8, 5]);
    }

    #[test]
    fn builds_an_avcc_record() {
        let sps = [0x67, 0x64, 0x00, 0x28, 0xAC];
        let pps = [0x68, 0xEE, 0x3C];
        let rec = avcc(&sps, &pps).unwrap();
        assert_eq!(&rec[..6], &[1, 0x64, 0x00, 0x28, 0xFF, 0xE1]);
        assert_eq!(&rec[6..8], &[0, 5]);
        assert_eq!(rec[13], 1);
        assert_eq!(&rec[rec.len() - 3..], &pps);
    }

    #[test]
    fn removes_emulation_prevention_bytes() {
        assert_eq!(unescape(&[1, 0, 0, 3, 1, 0, 0, 3, 0]), vec![1, 0, 0, 1, 0, 0, 0]);
    }

    fn test_frame(shade: u8) -> PixelBuffer {
        let pool = BufferPool::new(640, 360, format::NV12_VIDEO, ColorMatrix::Bt709).unwrap();
        let mut f = pool.next_mut().unwrap();
        {
            let mut lock = f.lock().unwrap();
            for (i, px) in lock.plane_mut(0).unwrap().data.iter_mut().enumerate() {
                *px = shade.wrapping_add((i % 61) as u8);
            }
            lock.plane_mut(1).unwrap().data.fill(128);
        }
        f.into_shared()
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requiere una ventana abierta y NVIDIA; indicar HWND en STREAMLET_TEST_WGC_WINDOW"]
    fn windows_direct_encoder_returns_to_ram_with_a_keyframe() {
        let window = std::env::var("STREAMLET_TEST_WGC_WINDOW").unwrap().parse().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let cfg = VideoEncoderConfig {
            width: 640, height: 360, fps: 30, bitrate_kbps: 1500, keyframe_sec: 2,
            kind: EncoderKind::H264Hardware, profile: H264Profile::High, rate_control: RateControl::Cbr,
            real_time: true, quality: None,
        };
        let encoder = VideoEncoder::new(&cfg, Box::new(move |p| { let _ = tx.send(p); })).unwrap();
        let started = Instant::now();
        assert!(encoder.drive_direct(Some(window), started, None));
        assert!(rx.recv_timeout(Duration::from_secs(6)).unwrap().header);
        assert!(rx.recv_timeout(Duration::from_secs(1)).unwrap().keyframe);

        assert!(!encoder.drive_direct(None, started, None));
        let last_direct = rx.try_iter().map(|packet| packet.ts_ms).max().unwrap_or(0);
        let pts = started.elapsed().as_millis() as u64;
        assert!(encoder.encode(&test_frame(32), pts, 33));
        assert!(encoder.encode(&test_frame(64), pts + 34, 33));
        let header = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let keyframe = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(header.header && keyframe.keyframe && !keyframe.header);
        assert!(header.ts_ms > last_direct);
        assert_eq!(keyframe.ts_ms, header.ts_ms);
        assert!(!encoder.drive_direct(Some(window), started, None));
    }

    /// De punta a punta con el codificador que haya: cabecera de secuencia
    /// primero, keyframe, y frames AVCC (`cargo test linux_encodes -- --ignored`).
    #[test]
    #[ignore = "necesita GStreamer con un codificador de vídeo"]
    fn linux_encodes_flv_packets() {
        for kind in [EncoderKind::H264Hardware, EncoderKind::H264Software, EncoderKind::HevcHardware] {
            let packets: Arc<Mutex<Vec<MediaPacket>>> = Arc::default();
            let sink = packets.clone();
            let cfg = VideoEncoderConfig {
                width: 640,
                height: 360,
                fps: 30,
                bitrate_kbps: 1500,
                keyframe_sec: 1,
                kind,
                profile: H264Profile::High,
                rate_control: RateControl::Cbr,
                real_time: true,
                quality: None,
            };
            let enc = VideoEncoder::new(&cfg, Box::new(move |p| sink.lock().push(p))).unwrap();
            for i in 0..45u64 {
                assert!(enc.encode(&test_frame(i as u8 * 5), (i * 1000).div_ceil(30), 33));
            }
            let until = Instant::now() + Duration::from_secs(5);
            while enc.frames_encoded() < 45 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            let packets = packets.lock();
            let headers = packets.iter().filter(|p| p.header).count();
            let keys: Vec<u32> = packets.iter().filter(|p| p.keyframe && !p.header).map(|p| p.ts_ms).collect();
            println!("{kind:?} (hardware {:?}): {} paquetes, {headers} cabecera(s), keyframes en {keys:?}", enc.hardware(), packets.len());
            assert!(packets[0].header, "la cabecera va primero");
            assert_eq!(enc.frames_encoded(), 45);
            assert_eq!(keys, vec![0, 1000]);
            // El primer frame: prefijo de longitud que cubre su NAL.
            let frame = &packets[1];
            let at = if kind.is_hevc() { 8 } else { 5 };
            let len = u32::from_be_bytes(frame.data[at..at + 4].try_into().unwrap()) as usize;
            assert!(at + 4 + len <= frame.data.len());
        }
    }
}
