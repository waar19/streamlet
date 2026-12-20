//! Captura de una ventana y codificación H.264 en el mismo adaptador D3D11.

use super::video_timing::{Cadence, FrameTrace, Keyframes};
use super::{
    Backend, Codec, OnPacket, Packet, PixelBuffer, Settings, configure, frame_queue, gst_util,
};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[path = "wgc.rs"]
mod wgc;

// Una entrega por intervalo del perfil. El PTS procede del reloj de captura,
// sin inventar cuadros si Windows dejó de entregar imágenes.
#[derive(Default)]
struct CaptureClock {
    use_arrival: bool,
    first: Option<(i64, u64)>,
    latest: Option<i64>,
    slot: Option<u64>,
    last_surplus_ns: Option<u64>,
    reference_slot: Option<u64>,
    stale: u64,
    limited: u64,
    recovered: u64,
    last_arrival: Option<(u64, Option<i64>)>,
    arrivals: ArrivalStats,
    total_frames: u64,
    total_missed: u64,
}

#[derive(Default)]
struct ArrivalStats {
    frames: u64,
    max_ns: u64,
    over_25: u64,
    over_50: u64,
}

impl CaptureClock {
    fn accept(&mut self, stamp: i64, now_ns: u64, fps: u32) -> Option<u64> {
        // Antes de filtrar por sello o FPS. El reloj del tee ya incluye la
        // espera del canal y de appsrc. Sólo el banco activa la traza QPC.
        self.arrivals.frames += 1;
        self.total_frames += 1;
        let mark = FrameTrace::mark();
        let previous_arrival = self.last_arrival.replace((now_ns, mark));
        if let Some((previous, mark)) = previous_arrival {
            let gap = now_ns.saturating_sub(previous);
            self.arrivals.max_ns = self.arrivals.max_ns.max(gap);
            if gap > 25_000_000 {
                self.arrivals.over_25 += 1;
                self.arrivals.over_50 += u64::from(gap > 50_000_000);
                FrameTrace::end(mark, "gap", "FrameArrived");
            }
        }
        let repeated = self.latest == Some(stamp);
        if self.latest.is_some_and(|last| stamp < last) || (repeated && !self.use_arrival) {
            self.stale += 1;
            return None;
        }
        self.latest = Some(stamp);
        let (first, base) = *self.first.get_or_insert((stamp, now_ns));
        if self.use_arrival {
            // Dos texturas diferentes pueden compartir SystemRelativeTime.
            // Usar la llegada a FrameArrived, no la salida de la cola. Sólo
            // existe un PTS si llegó una textura, incluso después de una pausa.
            let rate = u128::from(fps.max(1));
            let elapsed = u128::from(now_ns.checked_sub(base)?) * rate;
            let nearest = u64::try_from((elapsed + 500_000_000) / 1_000_000_000).ok()?;
            // Sólo en el banco, evaluar también el filtro anterior con las
            // mismas texturas, sin abrir otra sesión ni duplicar la codificación.
            if let Some(qpc) = mark {
                let next = self.reference_slot.map_or(0, |s| s.saturating_add(1));
                if nearest >= next {
                    let reference = select_slot(next, nearest, elapsed, 750_000_000);
                    self.reference_slot = Some(reference);
                    FrameTrace::filter_sample("WGC-ref", qpc, reference, fps);
                }
            }
            let next = self.slot.map_or(0, |s| s.saturating_add(1));
            if nearest < next {
                self.limited += 1;
                self.last_surplus_ns = Some(now_ns);
                return None;
            }
            // Si venían sobrando imágenes y Windows las agrupa, tolerar hasta
            // 1,5 periodos (25 ms a 60 Hz). Una pausa real o una fuente lenta
            // conserva sus saltos. Cada textura produce a lo sumo un cuadro.
            let surplus = self
                .last_surplus_ns
                .is_some_and(|t| now_ns.saturating_sub(t) <= 250_000_000);
            let short_gap = previous_arrival
                .is_some_and(|(t, _)| u128::from(now_ns.saturating_sub(t)) * rate < 2_000_000_000);
            let tolerance = if surplus && short_gap {
                (25_000_000 * rate).clamp(750_000_000, 1_500_000_000)
            } else {
                750_000_000
            };
            let slot = select_slot(next, nearest, elapsed, tolerance);
            if slot > next {
                self.total_missed += slot - next;
                self.last_surplus_ns = None;
            }
            if let Some(qpc) = mark {
                FrameTrace::filter_sample("WGC-filter", qpc, slot, fps);
            }
            let offset = u64::try_from(u128::from(slot) * 1_000_000_000 / rate).ok()?;
            let pts = base.checked_add(offset)?;
            self.slot = Some(slot);
            self.recovered += u64::from(repeated);
            return Some(pts);
        }
        let delta = stamp.abs_diff(first);
        // SystemRelativeTime usa unidades de 100 ns. Redondear al intervalo
        // más próximo tolera jitter de ambos lados del periodo nominal.
        let slot = (u128::from(delta) * u128::from(fps) + 5_000_000) / 10_000_000;
        let slot = u64::try_from(slot).ok()?;
        if self.slot.is_some_and(|sent| slot <= sent) {
            self.limited += 1;
            return None;
        }
        let pts = base.checked_add(delta.checked_mul(100)?)?;
        self.slot = Some(slot);
        Some(pts)
    }
}

fn select_slot(next: u64, nearest: u64, elapsed: u128, tolerance: u128) -> u64 {
    if elapsed <= u128::from(next) * 1_000_000_000 + tolerance {
        next
    } else {
        nearest
    }
}

// Traducir una sola vez entre los relojes del pipeline y la sesión. El
// tiempo de entrega del callback puede variar incluso con PTS perfectos.
#[derive(Default)]
struct SessionClock(Option<Duration>);

impl SessionClock {
    fn translate(&mut self, elapsed: Duration, now: Duration, running: Duration) -> u64 {
        let base = self.0.get_or_insert_with(|| elapsed.saturating_sub(now));
        base.saturating_add(running).as_millis() as u64
    }
}

const DEVICE_CONTEXT: &str = "gst.d3d11.device.handle";
const GPU_MEMORY: &str = "memory:D3D11Memory";
const STALL: Duration = Duration::from_secs(4);
const NATIVE_STALL_MS: u64 = 2000;
const NATIVE_SOURCE_IDLE_MS: u64 = 1000;
const SOURCE_PAUSE_EXTENSION_MS: u64 = 6000;

// La tolerancia corresponde al último paquete: si la ventana vuelve a
// presentar cuadros, se mantiene hasta que NVENC confirme la salida.
fn native_pause_packet(now_ms: u64, packet_ms: u64, arrival_ms: u64, paused_packet: u64) -> u64 {
    if packet_ms != 0
        && (paused_packet == packet_ms
            || (arrival_ms != 0
                && now_ms.saturating_sub(packet_ms) >= NATIVE_STALL_MS
                && now_ms.saturating_sub(arrival_ms) >= NATIVE_SOURCE_IDLE_MS))
    {
        packet_ms
    } else {
        0
    }
}

fn stall_limit_ms(packet_ms: u64, paused_packet: u64, normal_ms: u64) -> u64 {
    normal_ms + if packet_ms != 0 && packet_ms == paused_packet {
        SOURCE_PAUSE_EXTENSION_MS
    } else {
        0
    }
}

#[derive(Default)]
struct Preview {
    wanted: AtomicBool,
    latest: Mutex<Option<PixelBuffer>>,
    fresh: std::sync::Condvar,
    delivered: AtomicU64,
    last_ms: AtomicU64,
}

impl Preview {
    // Una petición pendiente como máximo, aunque la GPU o la UI se retrasen.
    fn poll(&self, request: bool) -> Option<PixelBuffer> {
        let available = self.latest.lock().ok()?.take();
        if request {
            self.wanted.store(true, Relaxed);
        }
        available
    }

    fn consume_request(&self) -> bool {
        self.wanted.swap(false, Relaxed)
    }

    fn recent(&self, now_ms: u64) -> bool {
        self.delivered.load(Relaxed) > 0
            && now_ms.saturating_sub(self.last_ms.load(Relaxed)) < STALL.as_millis() as u64
    }
}

struct Control {
    origin: Instant,
    stop: AtomicBool,
    failed: AtomicBool,
    last_packet_ms: AtomicU64,
    native_arrival_ms: AtomicU64,
    native_pause_packet: AtomicU64,
    bitrate: AtomicU32,
    keyframe: AtomicBool,
    dropped: Arc<AtomicU64>,
    captured: AtomicU64,
    encoded: AtomicU64,
    preview: Preview,
    deliver: Mutex<bool>,
}

pub struct DirectVideo(Arc<Control>);

impl DirectVideo {
    pub fn start(
        window: u32,
        settings: Settings,
        started: Instant,
        on_packet: OnPacket,
    ) -> Result<Self, String> {
        if !settings.prefer_hardware || settings.codec != Codec::H264 {
            return Err("la captura directa requiere H.264 por hardware".into());
        }
        let state = Arc::new(Control {
            origin: Instant::now(),
            stop: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            last_packet_ms: AtomicU64::new(0),
            native_arrival_ms: AtomicU64::new(0),
            native_pause_packet: AtomicU64::new(0),
            bitrate: AtomicU32::new(settings.bitrate_kbps),
            keyframe: AtomicBool::new(false),
            dropped: Arc::default(),
            captured: AtomicU64::new(0),
            encoded: AtomicU64::new(0),
            preview: Preview::default(),
            deliver: Mutex::new(true),
        });
        let worker = state.clone();
        std::thread::Builder::new()
            .name("streamlet-d3d11-video".into())
            .spawn(move || {
                let on_packet = Arc::new(on_packet);
                let native = match std::env::var("STREAMLET_NATIVE_WGC").as_deref() {
                    Ok("1") => true,
                    Ok("0") => false,
                    _ => {
                        settings.fps == 60
                            && direct_encoder(
                                std::env::var("STREAMLET_DIRECT_ENCODER").ok().as_deref(),
                            )
                            .0 == Backend::Nvenc
                    }
                };
                if native {
                    let mut result = run(&worker, window, &settings, started, on_packet.clone(), true);
                    if matches!(result, Ok(RunExit::WindowResized)) && !worker.stop.load(Relaxed) {
                        log::info!("WGC nativa: reabriendo la captura con el nuevo tamaño de la ventana");
                        result = run(&worker, window, &settings, started, on_packet.clone(), true);
                    }
                    let reason = match result {
                        Ok(RunExit::Stopped) => return,
                        Ok(RunExit::WindowResized) => "volvió a cambiar el tamaño de la ventana".into(),
                        Err(reason) => reason,
                    };
                    if !worker.stop.load(Relaxed) {
                        log::warn!("WGC nativa: {reason}. Reintentando con la captura D3D11 de GStreamer");
                    }
                }
                if worker.stop.load(Relaxed) {
                    return;
                }
                if let Err(error) = run(&worker, window, &settings, started, on_packet, false) {
                    log::warn!("Vídeo D3D11 directo: {error}");
                    worker.failed.store(true, Relaxed);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self(state))
    }

    pub fn failed(&self) -> bool {
        let packet = self.0.last_packet_ms.load(Relaxed);
        let paused = self.0.native_pause_packet.load(Relaxed);
        self.0.failed.load(Relaxed)
            || (self.0.origin.elapsed().as_millis() as u64).saturating_sub(packet)
                >= stall_limit_ms(packet, paused, STALL.as_millis() as u64)
    }

    pub fn set_bitrate(&self, kbps: u32) {
        self.0.bitrate.store(kbps, Relaxed);
    }

    pub fn request_keyframe(&self) {
        self.0.keyframe.store(true, Relaxed);
    }

    pub fn frames_dropped(&self) -> u64 {
        self.0.dropped.load(Relaxed)
    }

    /// La primera imagen y el primer paquete confirman las dos ramas antes
    /// de que el motor cierre la captura de ventana anterior.
    pub fn shared_ready(&self) -> bool {
        self.0.encoded.load(Relaxed) > 0
            && self
                .0
                .preview
                .recent(self.0.origin.elapsed().as_millis() as u64)
    }

    pub fn poll_preview(&self, request: bool) -> Option<PixelBuffer> {
        self.0.preview.poll(request)
    }

    /// Sólo al pasar a RAM con la misma fuente visible. Termina los paquetes
    /// directos antes de pedir una última textura para el compositor. La
    /// muestra de seguridad de una previa oculta puede tener hasta un segundo.
    pub fn finish_with_preview(&self) -> Option<PixelBuffer> {
        *self.0.deliver.lock().ok()? = false;
        let preview = &self.0.preview;
        let mut latest = preview.latest.lock().ok()?;
        *latest = None;
        preview.wanted.store(true, Relaxed);
        // Una ventana estática puede no entregar nada. Acotar la espera a
        // 25 ms y conservar en ese caso la muestra de seguridad del motor.
        let (mut frame, _) = preview
            .fresh
            .wait_timeout_while(latest, Duration::from_millis(25), |p| p.is_none())
            .ok()?;
        frame.take()
    }
}

impl Drop for DirectVideo {
    fn drop(&mut self) {
        self.0.stop.store(true, Relaxed);
        // Espera sólo una entrega en curso. El hilo libera el driver por separado.
        drop(self.0.deliver.lock());
    }
}

struct Playing(gst::Pipeline);

impl Drop for Playing {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

fn device_luid(pad: &gst::Pad, peer: bool) -> Option<i64> {
    let mut query = gst::query::Context::new(DEVICE_CONTEXT);
    let found = if peer {
        pad.peer_query(&mut query)
    } else {
        pad.query(&mut query)
    };
    if !found {
        return None;
    }
    let device = query
        .context()?
        .structure()
        .get::<gst::glib::Object>("device")
        .ok()?;
    device.find_property("adapter-luid")?;
    Some(device.property::<i64>("adapter-luid"))
}

fn adapter_for(luid: i64, state: &Control) -> Result<i32, String> {
    static ADAPTER: OnceLock<(i64, i32)> = OnceLock::new();
    if let Some(&(known, adapter)) = ADAPTER.get()
        && known == luid
    {
        return Ok(adapter);
    }
    for adapter in 0..8 {
        if state.stop.load(Relaxed) {
            return Err("captura cancelada".into());
        }
        let pipeline = gst::parse::launch(&format!(
            "d3d11testsrc name=probe adapter={adapter} num-buffers=1 ! video/x-raw({GPU_MEMORY}),width=160,height=90 ! fakesink"
        )).map_err(|e| e.to_string())?.downcast::<gst::Pipeline>().map_err(|_| "prueba D3D11 inválida")?;
        let probe = Playing(pipeline);
        if probe.0.set_state(gst::State::Paused).is_err() {
            continue;
        }
        let _ = probe.0.state(gst::ClockTime::from_mseconds(200));
        let pad = probe
            .0
            .by_name("probe")
            .and_then(|element| element.static_pad("src"));
        if pad.as_ref().and_then(|pad| device_luid(pad, false)) == Some(luid) {
            let _ = ADAPTER.set((luid, adapter));
            return Ok(adapter);
        }
    }
    Err("no se encontró el adaptador D3D11 del codificador".into())
}

// La preferencia experimental afecta sólo al camino directo. El respaldo
// mantiene la selección de hardware normal de la aplicación.
fn direct_encoder(request: Option<&str>) -> (Backend, &'static str, &'static str) {
    match request {
        Some("amf") => (Backend::Amf, "amfh264enc", "AMF"),
        _ => (Backend::Nvenc, "nvd3d11h264enc", "NVENC"),
    }
}

enum RunExit {
    Stopped,
    WindowResized,
}

fn run(
    state: &Arc<Control>,
    window: u32,
    s: &Settings,
    started: Instant,
    on_packet: Arc<OnPacket>,
    native: bool,
) -> Result<RunExit, String> {
    gst_util::init()?;
    let make = |name: &str| {
        gst::ElementFactory::make(name)
            .build()
            .map_err(|_| format!("falta {name} de GStreamer"))
    };
    let (backend, factory, label) =
        direct_encoder(std::env::var("STREAMLET_DIRECT_ENCODER").ok().as_deref());
    let encoder = make(factory)?;
    if encoder.find_property("adapter-luid").is_none() {
        return Err(format!("{label} no permite verificar el adaptador D3D11"));
    }
    let luid = encoder.property::<i64>("adapter-luid");
    if luid == 0 {
        return Err(format!("{label} no informó su adaptador D3D11"));
    }
    let adapter = adapter_for(luid, state)?;
    configure(&encoder, backend, s);
    // Sólo para comparar el coste de NVENC. No bajar el perfil de calidad
    // de una grabación normal a causa de la carga de otro proceso.
    if backend == Backend::Nvenc
        && s.real_time
        && std::env::var_os("STREAMLET_NVENC_P2").is_some_and(|v| v == "1")
    {
        super::set_str(&encoder, "preset", "p2");
        super::set_str(&encoder, "multi-pass", "disabled");
    }
    for name in ["preset", "multi-pass"] {
        if let Some(prop) = encoder.find_property(name)
            && let Some(spec) = prop.downcast_ref::<gst::glib::ParamSpecEnum>()
            && let Some((_, value)) =
                gst::glib::EnumValue::from_value(&encoder.property_value(name))
        {
            log::info!("{label} {}={}", spec.name(), value.nick());
        }
    }

    // Se declara antes de Playing para cerrar el pipeline antes del pool.
    let use_arrival = native
        && match std::env::var("STREAMLET_WGC_ARRIVAL").as_deref() {
            Ok("1") => true,
            Ok("0") => false,
            _ => s.fps == 60 && backend == Backend::Nvenc,
        };
    let cadence = Arc::new(Mutex::new(CaptureClock {
        use_arrival,
        ..Default::default()
    }));
    let capture = if native {
        let clock = cadence.clone();
        let input = state.clone();
        let fps = s.fps;
        Some(
            wgc::Capture::new(
                window as usize,
                adapter as u32,
                4,
                Some(0),
                move |stamp, ns| {
                    input.native_arrival_ms.store(input.origin.elapsed().as_millis() as u64, Relaxed);
                    clock.lock().ok()?.accept(stamp, ns, fps)
                },
            )
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let source = if native {
        gst::ElementFactory::make("appsrc")
            .property("is-live", true)
            .property("format", gst::Format::Time)
            .property("max-bytes", 0u64)
            .property("max-buffers", 4u64)
            .build()
            .map_err(|e| e.to_string())?
    } else {
        gst::ElementFactory::make("d3d11screencapturesrc")
            .property_from_str("capture-api", "wgc")
            .property("window-handle", u64::from(window))
            .property("adapter", adapter)
            .property("show-cursor", false)
            .build()
            .map_err(|e| e.to_string())?
    };
    let caps_filter = |caps: gst::Caps| {
        gst::ElementFactory::make("capsfilter")
            .property("caps", caps)
            .build()
            .map_err(|e| e.to_string())
    };
    let capture_caps = caps_filter(
        gst::Caps::builder("video/x-raw")
            .features([GPU_MEMORY])
            .field("format", "BGRA")
            .field("framerate", gst::Fraction::new(s.fps as i32, 1))
            .build(),
    )?;
    let raw_caps = caps_filter(
        gst::Caps::builder("video/x-raw")
            .features([GPU_MEMORY])
            .field("format", "NV12")
            .field("width", s.width as i32)
            .field("height", s.height as i32)
            .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
            .field("colorimetry", "bt709")
            .build(),
    )?;
    let profile = if s.profile == "baseline" {
        "constrained-baseline"
    } else {
        s.profile
    };
    let encoded_caps = caps_filter(
        gst::Caps::builder("video/x-h264")
            .field("profile", profile)
            .field("stream-format", "byte-stream")
            .field("alignment", "au")
            .build(),
    )?;
    let convert = make("d3d11convert")?;
    convert.set_property("add-borders", true);
    let sink = gst_app::AppSink::builder().sync(false).build();
    sink.set_property("async", false);
    sink.set_property("enable-last-sample", false);
    let pipeline = Playing(gst::Pipeline::new());
    let mut bridge = if let Some(capture) = &capture {
        let appsrc = source
            .clone()
            .downcast::<gst_app::AppSrc>()
            .map_err(|_| "falta appsrc")?;
        Some(
            capture
                .attach(&pipeline.0, appsrc, s.fps as i32)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let clock = pipeline.0.downgrade();
    let output = state.clone();
    let keyframes = Arc::new(Mutex::new(Keyframes::new(s.keyframe_interval, s.fps)));
    let confirmed = keyframes.clone();
    let mut encoded_timing = Cadence::default();
    let mut packet_timing = Cadence::default();
    let mut session_clock = SessionClock::default();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                let segment = sample
                    .segment()
                    .and_then(|segment| segment.downcast_ref::<gst::ClockTime>())
                    .ok_or(gst::FlowError::Error)?;
                let running = segment
                    .to_running_time(buffer.pts().ok_or(gst::FlowError::Error)?)
                    .ok_or(gst::FlowError::Error)?;
                let now = clock
                    .upgrade()
                    .and_then(|p| p.current_running_time())
                    .ok_or(gst::FlowError::Flushing)?;
                let pts_ms = if native {
                    session_clock.translate(
                        started.elapsed(),
                        Duration::from_nanos(now.nseconds()),
                        Duration::from_nanos(running.nseconds()),
                    )
                } else {
                    let age = Duration::from_nanos(now.saturating_sub(running).nseconds());
                    started.elapsed().saturating_sub(age).as_millis() as u64
                };
                let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                let deliver = output.deliver.lock().map_err(|_| gst::FlowError::Error)?;
                if *deliver && !output.stop.load(Relaxed) {
                    let keyframe = !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
                    if keyframe {
                        confirmed
                            .lock()
                            .map_err(|_| gst::FlowError::Error)?
                            .confirm(running.mseconds());
                    }
                    encoded_timing.observe(label, running.mseconds(), keyframe);
                    packet_timing.observe("salida", pts_ms, keyframe);
                    on_packet(Packet {
                        data: &map,
                        pts_ms,
                        keyframe,
                    });
                    output.encoded.fetch_add(1, Relaxed);
                    output
                        .last_packet_ms
                        .store(output.origin.elapsed().as_millis() as u64, Relaxed);
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    let input = encoder
        .static_pad("sink")
        .ok_or("el codificador no tiene entrada")?;
    let seen = Arc::new(AtomicBool::new(false));
    let verified = seen.clone();
    let input_state = state.clone();
    let expected = (s.width, s.height);
    input
        .add_probe(gst::PadProbeType::BUFFER, move |pad, _| {
            if input_state.stop.load(Relaxed) {
                return gst::PadProbeReturn::Drop;
            }
            let gpu = pad.current_caps().is_some_and(|caps| {
                caps.features(0).is_some_and(|f| f.contains(GPU_MEMORY))
                    && gst_video::VideoInfo::from_caps(&caps).is_ok_and(|info| {
                        info.format() == gst_video::VideoFormat::Nv12
                            && (info.width(), info.height()) == expected
                    })
            });
            if !gpu || device_luid(pad, true) != Some(luid) {
                log::warn!(
                    "Vídeo D3D11 directo: {label} no recibe NV12 {expected:?} en el adaptador esperado"
                );
                input_state.failed.store(true, Relaxed);
                return gst::PadProbeReturn::Drop;
            }
            verified.store(true, Relaxed);
            gst::PadProbeReturn::Remove
        })
        .ok_or("no se pudo comprobar la entrada D3D11")?;

    // A diferencia del GOP por número de imágenes, este reloj sigue el
    // tiempo del vídeo si WGC pasa de 60 a 30 fps. Enviar el evento en el
    // hilo de entrada, antes de este buffer y sin retener el cerrojo.
    let requests = state.clone();
    let input_timing = Mutex::new(Cadence::default());
    raw_caps
        .static_pad("src")
        .ok_or("falta la salida NV12")?
        .add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
            let running = info.buffer().and_then(|b| b.pts()).and_then(|pts| {
                pad.sticky_event::<gst::event::Segment>(0)?
                    .segment()
                    .downcast_ref::<gst::ClockTime>()?
                    .to_running_time(pts)
            });
            let explicit = requests.keyframe.swap(false, Relaxed);
            let force = if let Some(pts) = running {
                if let Ok(mut timing) = input_timing.lock() {
                    timing.observe("NV12", pts.mseconds(), false);
                }
                keyframes.lock().map_or(explicit, |mut clock| {
                    clock.request(pts.mseconds(), explicit)
                })
            } else {
                explicit
            };
            if force
                && !pad.push_event(
                    gst_video::DownstreamForceKeyUnitEvent::builder()
                        .all_headers(true)
                        .build(),
                )
            {
                log::warn!("D3D11: {label} rechazó la petición de imagen clave");
            }
            gst::PadProbeReturn::Ok
        })
        .ok_or("no se pudo instalar el reloj de imágenes clave")?;

    // La vista previa mantiene su propia cola antes de descargar la imagen.
    let split = make("tee")?;
    let counter = state.clone();
    let capture_timing = Mutex::new(Cadence::default());
    split
        .static_pad("sink")
        .ok_or("tee sin entrada")?
        .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            counter.captured.fetch_add(1, Relaxed);
            if let Some(pts) = info.buffer().and_then(|b| b.pts())
                && let Ok(mut timing) = capture_timing.lock()
            {
                timing.observe("WGC", pts.mseconds(), false);
            }
            gst::PadProbeReturn::Ok
        })
        .ok_or("no se pudo medir WGC")?;
    let mut chain = vec![source, capture_caps, split.clone()];
    // appsrc ya tiene un hilo de entrega y el pool limita a cuatro las
    // texturas WGC en vuelo. Una cola leaky adicional de tres cuadros
    // podía tirar el primero mientras se preparaba el conversor.
    if !native {
        chain.push(frame_queue(s.real_time, state.dropped.clone())?);
    }
    chain.extend([
        convert,
        raw_caps,
        encoder.clone(),
        encoded_caps,
        sink.upcast(),
    ]);
    pipeline.0.add_many(&chain).map_err(|e| e.to_string())?;
    gst::Element::link_many(&chain).map_err(|e| e.to_string())?;
    let preview_queue = gst::ElementFactory::make("queue")
        .property("max-size-buffers", 1u32)
        .property("max-size-time", 0u64)
        .property("max-size-bytes", 0u32)
        .property_from_str("leaky", "downstream")
        .build()
        .map_err(|e| e.to_string())?;
    // Antes de encolar y descargar: ni siquiera se despierta el hilo de
    // descarga para los cuadros que la interfaz no ha solicitado.
    let gate = state.clone();
    preview_queue
        .static_pad("sink")
        .ok_or("cola de vista previa sin entrada")?
        .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            if gate.preview.consume_request() {
                gst::PadProbeReturn::Ok
            } else {
                gst::PadProbeReturn::Drop
            }
        })
        .ok_or("no se pudo limitar la vista previa")?;
    // El pad de salida de la cola cambia de caps en orden con las imágenes,
    // incluso si la ventana cambia de tamaño mientras queda un cuadro en cola.
    let original = preview_queue
        .static_pad("src")
        .ok_or("cola sin salida")?
        .downgrade();
    let preview_convert = make("d3d11convert")?;
    // El compositor encaja la textura una sola vez con la geometría original.
    preview_convert.set_property("add-borders", false);
    let preview_caps = caps_filter(
        gst::Caps::builder("video/x-raw")
            .features([GPU_MEMORY])
            .field("format", "BGRA")
            .field("width", gst::IntRange::<i32>::new(1, 960))
            .field("height", gst::IntRange::<i32>::new(1, 540))
            .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
            .build(),
    )?;
    let receiver = state.clone();
    let preview_sink = gst_util::frame_sink(gst_util::Output::Bgra, None, move |mut frame| {
        if let Some(caps) = original.upgrade().and_then(|pad| pad.current_caps())
            && let Ok(info) = gst_video::VideoInfo::from_caps(&caps)
        {
            frame.set_native_size((info.width(), info.height()));
        }
        if receiver.preview.delivered.load(Relaxed) == 0 {
            log::info!(
                "D3D11 ventana {:?}, previa BGRA {}×{}",
                frame.native_size(),
                frame.width(),
                frame.height()
            );
        }
        if let Ok(mut latest) = receiver.preview.latest.lock() {
            *latest = Some(frame);
            receiver
                .preview
                .last_ms
                .store(receiver.origin.elapsed().as_millis() as u64, Relaxed);
            receiver.preview.delivered.fetch_add(1, Relaxed);
            receiver.preview.fresh.notify_one();
        }
    });
    // No esperar preroll de una rama que puede estar oculta.
    preview_sink.set_property("async", false);
    preview_sink.set_property("enable-last-sample", false);
    let branch = [
        preview_queue,
        preview_convert,
        preview_caps,
        make("d3d11download")?,
        preview_sink.upcast(),
    ];
    pipeline.0.add_many(&branch).map_err(|e| e.to_string())?;
    gst::Element::link_many(&branch).map_err(|e| e.to_string())?;
    split.link(&branch[0]).map_err(|e| e.to_string())?;
    let bus = pipeline.0.bus().ok_or("el pipeline D3D11 no tiene bus")?;
    if state.stop.load(Relaxed) {
        return Ok(RunExit::Stopped);
    }
    pipeline
        .0
        .set_state(gst::State::Playing)
        .map_err(|_| "no se inició la captura D3D11")?;
    let mut capture_base = None;
    let mut max_wait_ns = 0;
    if let Some(capture) = &capture {
        capture.start().map_err(|e| e.to_string())?;
        log::info!(
            "WGC nativa iniciada, intervalo_100ns={:?}, límite={} fps, reloj_llegada={}",
            capture.interval(),
            s.fps,
            use_arrival
        );
    }
    let mut kbps = s.bitrate_kbps;
    let mut reported = false;
    let mut measured = Instant::now();
    // El respaldo reutiliza el estado. Descontar los cuadros de la fuente
    // anterior desde el primer informe para no inflar los FPS al cambiar.
    let counters = || {
        [
            state.captured.load(Relaxed),
            state.encoded.load(Relaxed),
            state.preview.delivered.load(Relaxed),
            state.dropped.load(Relaxed),
        ]
    };
    let mut previous = counters();
    let mut adaptive = (native
        && use_arrival
        && s.fps == 60
        && std::env::var_os("STREAMLET_ADAPTIVE_WGC").is_some_and(|v| v == "1"))
    .then(AdaptiveInterval::default);
    let mut checked = Instant::now();
    let mut baseline = (0, 0, previous[1]);
    while !state.stop.load(Relaxed) && !state.failed.load(Relaxed) {
        // La fuente nativa ya espera el evento FrameArrived. Esperar además
        // los 30 ms del bus limitaría la salida a unos 33 cuadros por segundo.
        if let (Some(capture), Some(bridge)) = (&capture, &mut bridge) {
            if let Some(policy) = &mut adaptive
                && !policy.disabled
                && checked.elapsed() >= Duration::from_secs(1)
            {
                let (frames, missed) = {
                    let c = cadence.lock().map_err(|_| "falló el reloj WGC")?;
                    (c.total_frames, c.total_missed)
                };
                let encoded = state.encoded.load(Relaxed);
                let now = Instant::now();
                let seconds = now.duration_since(checked).as_secs_f64();
                let raw = (frames - baseline.0) as f64 / seconds;
                let out = (encoded - baseline.2) as f64 / seconds;
                let gaps = missed - baseline.1;
                checked = now;
                baseline = (frames, missed, encoded);
                if let Some(ticks) =
                    policy.update(crate::gpu_monitor::under_pressure(), raw, out, gaps)
                {
                    log::info!(
                        "WGC adaptativa: entrada={raw:.1} salida={out:.1} saltos={gaps} intervalo_100ns={ticks}"
                    );
                    if let Err(e) = capture.set_interval(ticks) {
                        log::warn!("WGC adaptativa desactivada: {e}");
                        // Si Windows dejó aplicado un límite desconocido, volver
                        // a cero o ceder al respaldo normal de captura.
                        if capture.interval() != Some(0) {
                            capture.set_interval(0).map_err(|e| e.to_string())?;
                        }
                        adaptive = None;
                    }
                }
            }
            let frame = match capture.receive(Duration::from_millis(30)) {
                Ok(frame) => frame,
                Err(e) if e.is::<wgc::WindowSizeChanged>() => return Ok(RunExit::WindowResized),
                Err(e) => return Err(e.to_string()),
            };
            if let Some((first, arrival_ns, offset, frame)) = frame {
                if let Some(policy) = &mut adaptive
                    && policy.gap(offset)
                {
                    log::info!("WGC adaptativa: salto de PTS, intervalo_100ns=0");
                    capture.set_interval(0).map_err(|e| e.to_string())?;
                }
                let wait_ns = (first.elapsed().as_nanos() as u64).saturating_sub(arrival_ns);
                max_wait_ns = max_wait_ns.max(wait_ns);
                if offset.abs_diff(arrival_ns) > 250_000_000 {
                    return Err("desfase superior a 250 ms entre WGC y el reloj local".into());
                }
                // Anclar una sola vez al reloj del pipeline, sin sumar el tiempo en cola.
                let base = match capture_base {
                    Some(base) => base,
                    None => {
                        let now = pipeline
                            .0
                            .current_running_time()
                            .ok_or("falta reloj WGC")?
                            .nseconds();
                        let base = now.saturating_sub(first.elapsed().as_nanos() as u64);
                        capture_base = Some(base);
                        base
                    }
                };
                bridge
                    .push(frame, base.saturating_add(offset))
                    .map_err(|e| e.to_string())?;
            }
            // Mantener la captura nativa en una pausa de la ventana. Si aún
            // llegan cuadros y no sale vídeo, conservar el plazo corto.
            let now_ms = state.origin.elapsed().as_millis() as u64;
            let packet = state.last_packet_ms.load(Relaxed);
            let previous_pause = state.native_pause_packet.load(Relaxed);
            let pause = native_pause_packet(now_ms, packet, state.native_arrival_ms.load(Relaxed), previous_pause);
            if pause != previous_pause {
                state.native_pause_packet.store(pause, Relaxed);
                if pause == 0 {
                    log::info!("WGC nativa: volvió la salida de vídeo tras la pausa de la ventana");
                } else {
                    log::info!("WGC nativa: la ventana dejó de entregar cuadros; se conserva la captura durante la pausa");
                }
            }
            // El vigilante exterior concede dos segundos adicionales para
            // arrancar el respaldo tras agotar el plazo nativo.
            let limit = stall_limit_ms(packet, pause, NATIVE_STALL_MS);
            if now_ms.saturating_sub(packet) >= limit {
                return Err(format!("{limit} ms sin salida de vídeo"));
            }
        }
        if let Some(message) = bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(if native { 0 } else { 30 }),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        ) {
            return Err(match message.view() {
                gst::MessageView::Error(error) => error.error().to_string(),
                _ => "terminó la captura de la ventana".into(),
            });
        }
        if !reported && seen.load(Relaxed) && state.last_packet_ms.load(Relaxed) != 0 {
            log::info!(
                "Vídeo D3D11 directo: WGC → NV12 {}×{} → {label} en el adaptador {adapter} (LUID {luid})",
                s.width,
                s.height
            );
            reported = true;
        }
        let elapsed = measured.elapsed().as_secs_f64();
        if elapsed >= 5.0 {
            if let Some(capture) = &capture {
                state.dropped.fetch_add(capture.take_overflow(), Relaxed);
                let (stale, limited, recovered, arrivals) = {
                    let mut c = cadence.lock().map_err(|_| "falló el reloj WGC")?;
                    (
                        std::mem::take(&mut c.stale),
                        std::mem::take(&mut c.limited),
                        std::mem::take(&mut c.recovered),
                        std::mem::take(&mut c.arrivals),
                    )
                };
                log::info!(
                    "FrameArrived antes del filtro n={} max_ms={:.2} >25={} >50={} espera_hasta_puente_max_ms={:.2}",
                    arrivals.frames,
                    arrivals.max_ns as f64 / 1e6,
                    arrivals.over_25,
                    arrivals.over_50,
                    max_wait_ns as f64 / 1e6
                );
                max_wait_ns = 0;
                log::info!(
                    "WGC nativa: sin avance={stale}, filtrados por límite={limited}, aceptados con marca repetida={recovered}, filtro en FrameArrived"
                );
            }
            let counts = counters();
            let [capture, output, preview, lost] = std::array::from_fn(|i| counts[i] - previous[i]);
            log::info!(
                "D3D11 ({elapsed:.2} s): objetivo {} fps, WGC {:.1} fps, {label} {:.1} fps, vista previa {:.1} fps, descartes de cola {lost}",
                s.fps,
                capture as f64 / elapsed,
                output as f64 / elapsed,
                preview as f64 / elapsed
            );
            previous = counts;
            measured = Instant::now();
        }
        let requested = state.bitrate.load(Relaxed);
        if kbps != requested {
            let mut updated = true;
            for name in super::rate_properties(backend) {
                updated &= super::set_num(&encoder, name, requested);
            }
            if updated {
                kbps = requested;
            }
        }
    }
    Ok(RunExit::Stopped)
}

// Sólo para el perfil experimental de 60 fps. Dejar margen para la
// cuantización del compositor y las entregas agrupadas de Windows.
#[derive(Default)]
struct AdaptiveInterval {
    stable: u8,
    active: bool,
    disabled: bool,
    last_pts: Option<u64>,
}

impl AdaptiveInterval {
    // Revisar el PTS ya calculado sin tomar el mutex del callback.
    fn gap(&mut self, pts: u64) -> bool {
        let previous = self.last_pts.replace(pts);
        if self.active && previous.is_some_and(|last| pts.saturating_sub(last) > 25_000_000) {
            self.active = false;
            self.disabled = true;
            return true;
        }
        false
    }

    fn update(&mut self, pressure: bool, raw: f64, out: f64, gaps: u64) -> Option<i64> {
        if self.disabled {
            return None;
        }
        let healthy = gaps == 0 && out >= 58.0;
        if self.active {
            if !healthy || raw < 66.0 || !pressure {
                self.active = false;
                // No volver a experimentar en la misma sesión tras una pérdida.
                self.disabled = !healthy || raw < 66.0;
                return Some(0);
            }
        } else {
            self.stable = if pressure && healthy && raw >= 84.0 {
                self.stable + 1
            } else {
                0
            };
            if self.stable == 3 {
                self.stable = 0;
                self.active = true;
                return Some(40_000);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_interval_releases_on_first_missed_frame() {
        let mut policy = AdaptiveInterval::default();
        assert!(!policy.gap(0));
        for _ in 0..3 {
            policy.update(true, 90., 60., 0);
        }
        assert!(!policy.gap(16_666_667));
        assert!(policy.gap(50_000_000));
        assert!(!policy.gap(83_333_334));
        for _ in 0..5 {
            assert_eq!(policy.update(true, 90., 60., 0), None);
        }
    }

    #[test]
    fn adaptive_interval_needs_sustained_surplus_and_stops_after_starvation() {
        for (raw, out, gaps) in [(65., 60., 0), (90., 57., 0), (90., 60., 1)] {
            let mut policy = AdaptiveInterval::default();
            for _ in 0..4 {
                assert_eq!(policy.update(false, 110., 60., 0), None);
                assert_eq!(policy.update(true, 83., 60., 0), None);
            }
            for _ in 0..2 {
                assert_eq!(policy.update(true, 90., 60., 0), None);
                assert_eq!(policy.update(true, 90., 60., 0), None);
                assert_eq!(policy.update(true, 90., 60., 0), Some(40_000));
                assert_eq!(policy.update(true, 72., 60., 0), None);
                assert_eq!(policy.update(false, 72., 60., 0), Some(0));
            }
            for _ in 0..3 {
                policy.update(true, 90., 60., 0);
            }
            assert_eq!(policy.update(true, raw, out, gaps), Some(0));
            for _ in 0..10 {
                assert_eq!(policy.update(true, 110., 60., 0), None);
            }
        }
    }

    #[test]
    fn amf_is_opt_in_and_uses_the_d3d11_encoder() {
        let normal = (Backend::Nvenc, "nvd3d11h264enc", "NVENC");
        assert_eq!(direct_encoder(None), normal);
        assert_eq!(direct_encoder(Some("unknown")), normal);
        assert_eq!(
            direct_encoder(Some("amf")),
            (Backend::Amf, "amfh264enc", "AMF")
        );
    }

    #[test]
    fn arrival_gaps_include_filtered_frames_and_span_reports() {
        let mut clock = CaptureClock::default();
        assert!(clock.accept(1, 0, 60).is_some());
        assert!(clock.accept(1, 20_000_000, 60).is_none());
        assert!(clock.accept(400_001, 40_000_000, 60).is_some());
        let first = std::mem::take(&mut clock.arrivals);
        assert_eq!(
            (first.frames, first.max_ns, first.over_25),
            (3, 20_000_000, 0)
        );
        clock.accept(900_001, 90_000_000, 60);
        clock.accept(1_500_001, 150_000_000, 60);
        assert_eq!(clock.arrivals.max_ns, 60_000_000);
        assert_eq!((clock.arrivals.over_25, clock.arrivals.over_50), (2, 1));
    }

    #[test]
    fn arrival_clock_accepts_new_deliveries_but_does_not_fill_pauses() {
        let mut clock = CaptureClock {
            use_arrival: true,
            ..Default::default()
        };
        let pts = [
            (1, 100),
            (1, 101),
            (1, 116),
            (0, 133),
            (2, 145),
            (3, 151),
            (4, 600),
        ]
        .into_iter()
        .filter_map(|(stamp, ms)| clock.accept(stamp, ms * 1_000_000, 60))
        .collect::<Vec<_>>();
        assert_eq!(
            pts,
            [
                100_000_000,
                116_666_666,
                133_333_333,
                150_000_000,
                600_000_000
            ]
        );
        assert_eq!((clock.stale, clock.limited, clock.recovered), (1, 1, 1));
    }

    #[test]
    fn arrival_clock_recovers_bursts_only_with_recent_surplus() {
        let mut clock = CaptureClock {
            use_arrival: true,
            ..Default::default()
        };
        let pts = [0, 5, 31, 34, 50, 150, 181]
            .into_iter()
            .filter_map(|ms| clock.accept(ms as i64, ms * 1_000_000, 60))
            .collect::<Vec<_>>();
        assert_eq!(
            pts,
            [
                0,
                16_666_666,
                33_333_333,
                50_000_000,
                150_000_000,
                183_333_333
            ]
        );
    }

    #[test]
    fn arrival_clock_limits_phase_error_and_never_synthesizes_frames() {
        let mut clock = CaptureClock {
            use_arrival: true,
            ..Default::default()
        };
        let mut previous = None;
        for i in 0..2000u64 {
            let now = i / 3 * 40_000_000 + [0, 4_000_000, 32_000_000][i as usize % 3];
            if let Some(pts) = clock.accept(i as i64, now, 60) {
                assert!(now.abs_diff(pts) <= 25_000_000);
                assert!(previous.is_none_or(|prev| pts > prev));
                previous = Some(pts);
            }
        }
    }

    #[test]
    fn arrival_clock_handles_both_fast_and_slow_sources_without_drift() {
        for source in [30u64, 60, 72, 90, 120, 144] {
            let mut clock = CaptureClock {
                use_arrival: true,
                ..Default::default()
            };
            let pts = (0..=source * 100)
                .filter_map(|i| clock.accept((i / 2) as i64, i * 1_000_000_000 / source, 60))
                .collect::<Vec<_>>();
            assert_eq!(pts.len(), source.min(60) as usize * 100 + 1);
            assert_eq!(pts.last(), Some(&100_000_000_000));
            assert!(pts.windows(2).all(|p| p[1] > p[0]));
            assert!(
                pts.windows(2)
                    .all(|p| (p[1] - p[0]).abs_diff(1_000_000_000 / source.min(60)) <= 1)
            );
        }
    }

    #[test]
    fn native_clock_filters_duplicate_times_and_preserves_real_gaps() {
        let mut clock = CaptureClock::default();
        let stamps = [0, 0, 1, 166_666, 166_666, 100_000, 333_333, 1_000_000];
        let pts = stamps
            .into_iter()
            .filter_map(|stamp| clock.accept(stamp, 500, 60))
            .collect::<Vec<_>>();
        assert_eq!(pts, [500, 16_667_100, 33_333_800, 100_000_500]);
        assert_eq!((clock.stale, clock.limited), (3, 1));
    }

    #[test]
    fn native_pts_ignore_delivery_jitter_and_preserve_session_offset() {
        let mut clock = SessionClock::default();
        let ms = Duration::from_millis;
        let pts = [(691, 45, 40), (707, 58, 57), (712, 66, 73), (780, 130, 90)]
            .map(|(wall, now, running)| clock.translate(ms(wall), ms(now), ms(running)));
        assert_eq!(pts, [686, 703, 719, 736]);
    }

    #[test]
    fn native_clock_caps_fast_sources_without_rounding_drift() {
        for fps in [24, 30, 50, 60] {
            let mut clock = CaptureClock::default();
            let frames = (0..=14_400i64)
                .filter_map(|i| clock.accept(i * 10_000_000 / 144, 0, fps))
                .collect::<Vec<_>>();
            assert_eq!(frames.len(), fps as usize * 100 + 1);
            assert!(frames.windows(2).all(|p| p[1] > p[0]));
        }
    }

    #[test]
    fn preview_skips_unrequested_frames_and_coalesces_requests() {
        let preview = Preview::default();
        assert!(!preview.consume_request());
        for _ in 0..10 {
            assert!(preview.poll(true).is_none());
        }
        assert!(preview.consume_request());
        assert!(!preview.consume_request());
        assert!(preview.poll(false).is_none());
        assert!(!preview.consume_request());
    }

    #[test]
    fn a_stalled_preview_releases_the_window_even_if_nvenc_keeps_running() {
        let preview = Preview::default();
        assert!(!preview.recent(0));
        preview.last_ms.store(100, Relaxed);
        preview.delivered.store(1, Relaxed);
        assert!(preview.recent(1100));
        assert!(!preview.recent(100 + STALL.as_millis() as u64));
    }

    #[test]
    fn an_idle_native_source_can_resume_without_abandoning_wgc() {
        // Emitía hasta el segundo 5. Deja de presentar cuadros durante
        // cuatro segundos, luego WGC vuelve antes que el codificador.
        let packet = 5000;
        assert_eq!(native_pause_packet(6999, packet, 5010, 0), 0);
        let pause = native_pause_packet(7000, packet, 5010, 0);
        assert_eq!(pause, packet);
        assert_eq!(stall_limit_ms(packet, pause, NATIVE_STALL_MS), 8000);
        assert_eq!(stall_limit_ms(packet, pause, 4000), 10000);
        assert_eq!(native_pause_packet(9100, packet, 9090, pause), packet);
        // Un paquete nuevo termina la pausa y devuelve los plazos normales.
        assert_eq!(native_pause_packet(9120, 9120, 9090, pause), 0);
        assert_eq!(stall_limit_ms(9120, pause, NATIVE_STALL_MS), 2000);
    }

    #[test]
    fn a_missing_first_packet_or_a_stalled_encoder_still_uses_the_short_deadline() {
        assert_eq!(native_pause_packet(2000, 0, 5, 0), 0);
        assert_eq!(native_pause_packet(7000, 5000, 6990, 0), 0);
        assert_eq!(stall_limit_ms(0, 0, NATIVE_STALL_MS), 2000);
        assert_eq!(stall_limit_ms(5000, 0, 4000), 4000);
    }

    #[test]
    #[ignore = "requiere una ventana abierta y NVIDIA; indicar HWND en STREAMLET_TEST_WGC_WINDOW"]
    fn direct_window_emits_timed_h264() {
        // El arranque normal ya inicializó GStreamer al abrir la captura.
        // Separar el escaneo inicial de plugins del plazo del primer paquete.
        gst_util::init().unwrap();
        let handle = std::env::var("STREAMLET_TEST_WGC_WINDOW")
            .unwrap()
            .parse()
            .unwrap();
        let settings = Settings {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 6000,
            keyframe_interval: 120,
            profile: "high",
            cbr: true,
            real_time: true,
            prefer_hardware: true,
            avoid: Vec::new(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let origin = Instant::now();
        let direct = DirectVideo::start(
            handle,
            settings,
            origin,
            Box::new(move |packet| {
                let _ = tx.send((
                    packet.pts_ms,
                    packet.keyframe,
                    packet.data.starts_with(&[0, 0, 0, 1]),
                ));
            }),
        )
        .unwrap();
        let (first, keyframe, annex_b) = rx
            .recv_timeout(STALL)
            .expect("NVENC directo no entregó el primer paquete");
        assert!(first < 4000 && keyframe && annex_b);
        // Incluso sin pedir vista previa la codificación debe avanzar.
        assert!(!direct.shared_ready());
        assert!(direct.poll_preview(true).is_none());
        let mut previous = first;
        for _ in 0..12 {
            let (pts, _, _) = rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(pts > previous, "{previous} → {pts}");
            previous = pts;
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !direct.shared_ready() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(direct.shared_ready());
        let frame = direct
            .poll_preview(false)
            .expect("falta el cuadro solicitado");
        assert!(frame.width() > 0 && frame.height() > 0);
        assert!(frame.width() <= 960 && frame.height() <= 540);
        assert_eq!(direct.0.preview.delivered.load(Relaxed), 1);
        assert!(!direct.failed());
    }
}
