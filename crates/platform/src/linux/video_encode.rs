//! Codificación de vídeo en Linux con GStreamer: NVENC (`nvh264enc`, de
//! gstreamer1.0-plugins-bad), VA-API (`vah264enc`, AMD e Intel) o x264.
//!
//! Los frames NV12 entran por un pad propio y salen en Annex-B (`byte-stream`),
//! una unidad de acceso por paquete y sin frames B (PTS = DTS). Pasarlo a
//! AVCC/FLV es cosa del motor.

use super::cv::PixelBuffer;
use super::gst_util;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Codec {
    H264,
    Hevc,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Backend {
    Nvenc,
    VaApi,
    /// AMD en Windows.
    Amf,
    /// Intel Quick Sync en Windows.
    Qsv,
    /// El codificador de Windows: usa el chip de vídeo de la GPU que haya.
    MediaFoundation,
    X264,
}

impl Backend {
    pub fn is_hardware(self) -> bool {
        self != Backend::X264
    }

    pub fn label(self) -> &'static str {
        match self {
            Backend::Nvenc => "NVENC",
            Backend::VaApi => "VA-API",
            Backend::Amf => "AMD AMF",
            Backend::Qsv => "Intel Quick Sync",
            Backend::MediaFoundation => "Media Foundation",
            Backend::X264 => "x264",
        }
    }

    fn element(self, codec: Codec) -> Option<&'static str> {
        match (self, codec) {
            (Backend::Nvenc, Codec::H264) => Some("nvh264enc"),
            (Backend::Nvenc, Codec::Hevc) => Some("nvh265enc"),
            (Backend::VaApi, Codec::H264) => Some("vah264enc"),
            (Backend::VaApi, Codec::Hevc) => Some("vah265enc"),
            (Backend::Amf, Codec::H264) => Some("amfh264enc"),
            (Backend::Amf, Codec::Hevc) => Some("amfh265enc"),
            (Backend::Qsv, Codec::H264) => Some("qsvh264enc"),
            (Backend::Qsv, Codec::Hevc) => Some("qsvh265enc"),
            (Backend::MediaFoundation, Codec::H264) => Some("mfh264enc"),
            (Backend::MediaFoundation, Codec::Hevc) => Some("mfh265enc"),
            (Backend::X264, Codec::H264) => Some("x264enc"),
            (Backend::X264, Codec::Hevc) => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub codec: Codec,
    /// Tamaño de salida; los frames de otro tamaño se escalan.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// Frames entre keyframes como mucho (los demás se piden con `push`).
    pub keyframe_interval: u32,
    /// `baseline`, `main` o `high` (H.264).
    pub profile: &'static str,
    /// Bitrate constante (si no, medio con picos).
    pub cbr: bool,
    /// Directo: latencia mínima. Grabación: más calidad por bit.
    pub real_time: bool,
    pub prefer_hardware: bool,
}

/// Una unidad de acceso codificada, en Annex-B.
pub struct Packet<'a> {
    pub data: &'a [u8],
    pub pts_ms: u64,
    pub keyframe: bool,
}

pub type OnPacket = Box<dyn Fn(Packet<'_>) + Send + Sync>;

/// Los backends para un códec, por preferencia.
pub fn candidates(codec: Codec, prefer_hardware: bool) -> Vec<Backend> {
    // Media Foundation al final: sirve con cualquier GPU, pero con menos control
    // que la API de su fabricante.
    let hardware: &[Backend] = if cfg!(windows) {
        &[Backend::Nvenc, Backend::Amf, Backend::Qsv, Backend::MediaFoundation, Backend::X264]
    } else {
        &[Backend::Nvenc, Backend::VaApi, Backend::X264]
    };
    let order: &[Backend] = if prefer_hardware { hardware } else { &[Backend::X264] };
    order.iter().copied().filter(|b| b.element(codec).is_some()).collect()
}

/// ¿Está instalado el elemento de GStreamer del backend? (Rápido: no lo prueba.)
pub fn installed(backend: Backend, codec: Codec) -> bool {
    gst_util::init().is_ok() && backend.element(codec).is_some_and(|name| gst::ElementFactory::find(name).is_some())
}

/// ¿Funciona este backend aquí? Se prueba una vez (codificando un par de
/// frames de verdad) y se recuerda: un elemento instalado no basta, el
/// controlador puede no admitir el códec.
pub fn works(backend: Backend, codec: Codec) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<(Backend, Codec), bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(&ok) = cache.lock().ok().and_then(|c| c.get(&(backend, codec)).copied()).as_ref() {
        return ok;
    }
    let ok = probe(backend, codec);
    log::info!("Codificador {} {codec:?}: {}", backend.label(), if ok { "disponible" } else { "no disponible" });
    if let Ok(mut c) = cache.lock() {
        c.insert((backend, codec), ok);
    }
    ok
}

fn probe(backend: Backend, codec: Codec) -> bool {
    if gst_util::init().is_err() {
        return false;
    }
    let Some(name) = backend.element(codec) else { return false };
    if gst::ElementFactory::find(name).is_none() {
        return false;
    }
    let launch = format!(
        "videotestsrc num-buffers=3 ! video/x-raw,format=NV12,width=320,height=240,framerate=30/1 ! {name} ! fakesink"
    );
    let Ok(pipeline) = gst::parse::launch(&launch) else { return false };
    let Some(bus) = pipeline.bus() else { return false };
    if pipeline.set_state(gst::State::Playing).is_err() {
        let _ = pipeline.set_state(gst::State::Null);
        return false;
    }
    let ok = matches!(
        bus.timed_pop_filtered(gst::ClockTime::from_seconds(5), &[gst::MessageType::Eos, gst::MessageType::Error])
            .map(|m| m.type_()),
        Some(gst::MessageType::Eos)
    );
    let _ = pipeline.set_state(gst::State::Null);
    ok
}

pub struct VideoEncoder {
    pipeline: gst::Pipeline,
    src: gst::Pad,
    encoder: gst::Element,
    backend: Backend,
    info: Mutex<Option<gst_video::VideoInfo>>,
    failed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl VideoEncoder {
    /// Abre el primer backend que funcione (ver `candidates`).
    pub fn new(settings: &Settings, on_packet: OnPacket) -> Result<Self, String> {
        gst_util::init()?;
        let on_packet: Arc<OnPacket> = Arc::new(on_packet);
        let mut last = String::from("no hay ningún codificador de vídeo");
        for backend in candidates(settings.codec, settings.prefer_hardware) {
            if !works(backend, settings.codec) {
                last = format!("{} no está disponible", backend.label());
                continue;
            }
            match Self::open(backend, settings, on_packet.clone()) {
                Ok(encoder) => return Ok(encoder),
                Err(e) => {
                    log::warn!("Codificador {}: {e}", backend.label());
                    last = e;
                }
            }
        }
        Err(last)
    }

    fn open(backend: Backend, s: &Settings, on_packet: Arc<OnPacket>) -> Result<Self, String> {
        let make = |name: &str| gst::ElementFactory::make(name).build().map_err(|_| format!("falta el elemento {name} de GStreamer"));
        let name = backend.element(s.codec).ok_or("códec no admitido")?;
        let encoder = make(name)?;
        configure(&encoder, backend, s);

        // Sin frames B en ningún caso: PTS = DTS y menos latencia.
        let queue = gst::ElementFactory::make("queue")
            .property("max-size-buffers", 3u32)
            .property("max-size-time", 0u64)
            .property("max-size-bytes", 0u32)
            .build()
            .map_err(|e| e.to_string())?;
        let size = gst::ElementFactory::make("capsfilter")
            .property(
                "caps",
                gst::Caps::builder("video/x-raw")
                    .field("width", s.width as i32)
                    .field("height", s.height as i32)
                    .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                    .build(),
            )
            .build()
            .map_err(|e| e.to_string())?;
        let media = if s.codec == Codec::H264 { "video/x-h264" } else { "video/x-h265" };
        let mut out = gst::Caps::builder(media).field("stream-format", "byte-stream").field("alignment", "au");
        if s.codec == Codec::H264 {
            let profile = match (s.profile, backend) {
                ("baseline", Backend::X264) => "baseline",
                ("baseline", _) => "constrained-baseline",
                (p, _) => p,
            };
            out = out.field("profile", profile);
        }
        let out = gst::ElementFactory::make("capsfilter").property("caps", out.build()).build().map_err(|e| e.to_string())?;
        let sink = gst_app::AppSink::builder().sync(false).build();
        sink.set_property("async", false);
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let Some(buffer) = sample.buffer() else { return Ok(gst::FlowSuccess::Ok) };
                    let Ok(map) = buffer.map_readable() else { return Ok(gst::FlowSuccess::Ok) };
                    // Los codificadores desplazan los tiempos (1000 h, por si hubiera
                    // DTS negativos) y lo compensan en el segmento: tiempo de ejecución.
                    let pts = buffer.pts().or(buffer.dts());
                    let segment = sample.segment().and_then(|s| s.downcast_ref::<gst::ClockTime>());
                    let pts_ms = match (pts, segment) {
                        (Some(pts), Some(segment)) => segment.to_running_time(pts).unwrap_or(pts).mseconds(),
                        (Some(pts), None) => pts.mseconds(),
                        _ => 0,
                    };
                    let keyframe = !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
                    on_packet(Packet { data: &map, pts_ms, keyframe });
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let chain = [queue, make("videoscale")?, size, encoder.clone(), out, sink.upcast()];
        let pipeline = gst::Pipeline::new();
        pipeline.add_many(&chain).map_err(|e| e.to_string())?;
        gst::Element::link_many(&chain).map_err(|e| format!("no se pudo montar el codificador: {e}"))?;
        pipeline.set_state(gst::State::Playing).map_err(|_| "el codificador no arrancó".to_string())?;
        let src = gst::Pad::builder(gst::PadDirection::Src).name("frames").build();
        let input = chain[0].static_pad("sink").ok_or("cola sin pad de entrada")?;
        src.set_active(true).map_err(|e| e.to_string())?;
        src.link(&input).map_err(|e| format!("no se pudo conectar el codificador: {e:?}"))?;
        if !src.push_event(gst::event::StreamStart::new("midulive-video")) {
            return Err("el codificador no aceptó el flujo".into());
        }
        let failed = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        gst_util::watch_bus(&pipeline, format!("Codificador {}", backend.label()), failed.clone(), stop.clone());
        log::info!(
            "Codificador de vídeo {} ({name}) abierto: {}x{} a {} fps, {} kbps{}",
            backend.label(),
            s.width,
            s.height,
            s.fps,
            s.bitrate_kbps,
            if s.real_time { ", directo" } else { "" }
        );
        Ok(Self { pipeline, src, encoder, backend, info: Mutex::new(None), failed, stop })
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// Codifica un frame NV12. `keyframe` fuerza un keyframe en él.
    pub fn push(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64, keyframe: bool) -> bool {
        if self.failed() {
            return false;
        }
        let (w, h) = (frame.width() as u32, frame.height() as u32);
        let mut info = match self.info.lock() {
            Ok(info) => info,
            Err(_) => return false,
        };
        // Cambio de tamaño de entrada (o el primero): nuevas caps.
        if info.as_ref().is_none_or(|i| (i.width(), i.height()) != (w, h)) {
            let Ok(new) = gst_video::VideoInfo::builder(gst_video::VideoFormat::Nv12, w, h)
                .colorimetry(&gst_video::VideoColorimetry::new(
                    gst_video::VideoColorRange::Range16_235,
                    gst_video::VideoColorMatrix::Bt709,
                    gst_video::VideoTransferFunction::Bt709,
                    gst_video::VideoColorPrimaries::Bt709,
                ))
                .fps(gst::Fraction::new(1000, duration_ms.max(1) as i32))
                .build()
            else {
                return false;
            };
            let Ok(caps) = new.to_caps() else { return false };
            let first = info.is_none();
            if !self.src.push_event(gst::event::Caps::new(&caps)) {
                return false;
            }
            if first {
                self.src.push_event(gst::event::Segment::new(&gst::FormattedSegment::<gst::ClockTime>::new()));
            }
            *info = Some(new);
        }
        let Some(info) = info.as_ref() else { return false };
        let Some(buffer) = wrap_nv12(frame, info, pts_ms, duration_ms).or_else(|| copy_nv12(frame, info, pts_ms, duration_ms))
        else {
            return false;
        };
        if keyframe {
            self.src.push_event(gst_video::DownstreamForceKeyUnitEvent::builder().all_headers(true).build());
        }
        match self.src.push(buffer) {
            Ok(_) => true,
            Err(e) => {
                log::warn!("Codificador {}: {e:?}", self.backend.label());
                self.failed.store(true, Ordering::Relaxed);
                false
            }
        }
    }

    /// Cambia el bitrate en marcha (bitrate dinámico).
    pub fn set_bitrate(&self, kbps: u32) -> bool {
        if self.encoder.find_property("bitrate").is_none() {
            return false;
        }
        self.encoder.set_property("bitrate", kbps);
        true
    }

    /// El codificador dio un error y no sirve: hay que crear otro.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.src.set_active(false);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Las propiedades de cada codificador. Sólo se tocan las que existen (cambian
/// entre versiones de GStreamer).
fn configure(e: &gst::Element, backend: Backend, s: &Settings) {
    let set_str = |name: &str, value: &str| {
        if e.find_property(name).is_some() {
            e.set_property_from_str(name, value);
        }
    };
    // Un número, sea cual sea el tipo entero de la propiedad en esta versión.
    let set_num = |name: &str, value: u32| {
        let Some(spec) = e.find_property(name) else { return };
        let ty = spec.value_type();
        if ty == u32::static_type() {
            e.set_property(name, value);
        } else if ty == i32::static_type() {
            e.set_property(name, value as i32);
        } else if ty == u64::static_type() {
            e.set_property(name, u64::from(value));
        } else if ty == i64::static_type() {
            e.set_property(name, i64::from(value));
        }
    };
    let set_bool = |name: &str, value: bool| {
        if e.find_property(name).is_some_and(|p| p.value_type() == bool::static_type()) {
            e.set_property(name, value);
        }
    };
    let gop = s.keyframe_interval.max(1);
    match backend {
        Backend::Amf => {
            set_num("bitrate", s.bitrate_kbps);
            set_num("max-bitrate", s.bitrate_kbps);
            set_num("gop-size", gop);
            set_num("b-frames", 0);
            set_str("rate-control", if s.cbr { "cbr" } else { "vbr" });
            set_str("usage", if s.real_time { "low-latency" } else { "transcoding" });
            set_str("preset", if s.real_time { "speed" } else { "balanced" });
        }
        Backend::Qsv => {
            set_num("bitrate", s.bitrate_kbps);
            set_num("max-bitrate", s.bitrate_kbps);
            set_num("gop-size", gop);
            set_num("b-frames", 0);
            set_str("rate-control", if s.cbr { "cbr" } else { "vbr" });
            // 1 = máxima calidad … 7 = máxima velocidad.
            set_num("target-usage", if s.real_time { 6 } else { 4 });
        }
        Backend::MediaFoundation => {
            set_num("bitrate", s.bitrate_kbps);
            set_num("gop-size", gop);
            set_num("bframes", 0);
            set_str("rc-mode", if s.cbr { "cbr" } else { "uvbr" });
            set_bool("low-latency", s.real_time);
        }
        Backend::X264 => {
            e.set_property("bitrate", s.bitrate_kbps);
            e.set_property("key-int-max", gop);
            e.set_property("bframes", 0u32);
            set_str("speed-preset", if s.real_time { "veryfast" } else { "faster" });
            if s.real_time {
                set_str("tune", "zerolatency");
            }
            set_str("pass", "cbr");
            // Sin keyframes por cambio de escena: los decide la app (alineados
            // entre las calidades de una conexión).
            e.set_property("option-string", "scenecut=0");
            // Búfer VBV: 1 s en CBR, 2 s con bitrate medio.
            e.set_property("vbv-buf-capacity", if s.cbr { 1000u32 } else { 2000 });
            // CBR de verdad (con relleno), como piden las plataformas: si no,
            // una escena quieta baja mucho del bitrate pedido.
            if s.cbr {
                set_str("nal-hrd", "cbr");
            }
        }
        Backend::VaApi => {
            e.set_property("bitrate", s.bitrate_kbps);
            e.set_property("key-int-max", gop);
            e.set_property("b-frames", 0u32);
            set_str("rate-control", if s.cbr { "cbr" } else { "vbr" });
            // 1 = máxima calidad … 7 = máxima velocidad.
            if e.find_property("target-usage").is_some() {
                e.set_property("target-usage", if s.real_time { 6u32 } else { 4 });
            }
        }
        Backend::Nvenc => {
            e.set_property("bitrate", s.bitrate_kbps);
            if e.find_property("gop-size").is_some() {
                e.set_property("gop-size", gop as i32);
            }
            if e.find_property("bframes").is_some() {
                e.set_property("bframes", 0u32);
            }
            set_str("rc-mode", if s.cbr { "cbr" } else { "vbr" });
            if s.real_time {
                if e.find_property("zerolatency").is_some() {
                    e.set_property("zerolatency", true);
                }
                set_str("preset", "low-latency-hq");
            }
        }
    }
}

/// Un plano de un frame compartido, prestado a GStreamer: el frame vive
/// mientras GStreamer lo use y nadie lo modifica (ver `PixelBuffer::plane_bytes`).
struct SharedPlane {
    frame: PixelBuffer,
    index: usize,
}

impl AsRef<[u8]> for SharedPlane {
    fn as_ref(&self) -> &[u8] {
        self.frame.plane_bytes(self.index).map_or(&[], |(data, _)| data)
    }
}

/// El frame NV12 tal cual, sin copiarlo: un trozo de memoria por plano y una
/// `VideoMeta` que dice dónde empieza cada uno, para que los elementos lean
/// cada plano por separado en vez de juntarlos. `None` si su disposición no es
/// la que espera GStreamer (se copia con `copy_nv12`).
fn wrap_nv12(frame: &PixelBuffer, info: &gst_video::VideoInfo, pts_ms: u64, duration_ms: u64) -> Option<gst::Buffer> {
    let (luma, luma_stride) = frame.plane_bytes(0)?;
    let (chroma, chroma_stride) = frame.plane_bytes(1)?;
    let (w, h) = (info.width() as usize, info.height() as usize);
    let fits = luma_stride >= w
        && chroma_stride >= w.div_ceil(2) * 2
        && luma.len() >= luma_stride * h
        && chroma.len() >= chroma_stride * h.div_ceil(2);
    if !fits {
        return None;
    }
    let offsets = [0, luma.len()];
    let strides = [luma_stride as i32, chroma_stride as i32];
    let mut buffer = gst::Buffer::new();
    {
        let b = buffer.get_mut()?;
        b.append_memory(gst::Memory::from_slice(SharedPlane { frame: frame.clone(), index: 0 }));
        b.append_memory(gst::Memory::from_slice(SharedPlane { frame: frame.clone(), index: 1 }));
        b.set_pts(gst::ClockTime::from_mseconds(pts_ms));
        b.set_duration(gst::ClockTime::from_mseconds(duration_ms));
        gst_video::VideoMeta::add_full(
            b,
            gst_video::VideoFrameFlags::empty(),
            gst_video::VideoFormat::Nv12,
            info.width(),
            info.height(),
            &offsets,
            &strides,
        )
        .ok()?;
    }
    Some(buffer)
}

fn copy_nv12(frame: &PixelBuffer, info: &gst_video::VideoInfo, pts_ms: u64, duration_ms: u64) -> Option<gst::Buffer> {
    let read = frame.lock_read()?;
    let mut buffer = gst::Buffer::with_size(info.size()).ok()?;
    {
        let b = buffer.get_mut()?;
        b.set_pts(gst::ClockTime::from_mseconds(pts_ms));
        b.set_duration(gst::ClockTime::from_mseconds(duration_ms));
        let mut out = gst_video::VideoFrameRef::from_buffer_ref_writable(b, info).ok()?;
        for plane in 0..2u32 {
            let src = read.plane(plane as usize)?;
            let stride = info.stride()[plane as usize] as usize;
            let bytes = if plane == 0 { info.width() as usize } else { (info.width() as usize).div_ceil(2) * 2 };
            let dst = out.plane_data_mut(plane).ok()?;
            for y in 0..src.height {
                let row = src.row(y, bytes);
                let d = y * stride;
                if d + row.len() > dst.len() {
                    break;
                }
                dst[d..d + row.len()].copy_from_slice(row);
            }
        }
    }
    Some(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use crate::cv::{BufferPool, ColorMatrix, format};

    fn frame(w: u32, h: u32, shade: u8) -> PixelBuffer {
        let pool = BufferPool::new(w, h, format::NV12_VIDEO, ColorMatrix::Bt709).unwrap();
        let mut f = pool.next_mut().unwrap();
        {
            let mut lock = f.lock().unwrap();
            let y = lock.plane_mut(0).unwrap();
            for (i, px) in y.data.iter_mut().enumerate() {
                *px = shade.wrapping_add((i % 97) as u8);
            }
            lock.plane_mut(1).unwrap().data.fill(128);
        }
        f.into_shared()
    }

    /// El frame prestado se lee igual que el copiado, plano por plano.
    #[test]
    fn wrapped_frames_read_like_copied_ones() {
        gst_util::init().unwrap();
        let (w, h) = (64u32, 36u32);
        let source = frame(w, h, 7);
        let info = gst_video::VideoInfo::builder(gst_video::VideoFormat::Nv12, w, h).build().unwrap();
        let wrapped = wrap_nv12(&source, &info, 40, 33).expect("se presta sin copiar");
        assert_eq!(wrapped.n_memory(), 2, "un trozo por plano");
        assert_eq!(wrapped.pts(), Some(gst::ClockTime::from_mseconds(40)));
        let copied = copy_nv12(&source, &info, 40, 33).unwrap();
        let read = |b: &gst::Buffer| {
            use gst_video::video_frame::VideoFrameExt as _;
            let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(b.as_ref(), &info).unwrap();
            (0..2u32)
                .map(|p| {
                    let stride = frame.plane_stride()[p as usize] as usize;
                    let rows = if p == 0 { h as usize } else { h as usize / 2 };
                    let data = frame.plane_data(p).unwrap();
                    (0..rows).flat_map(|y| data[y * stride..y * stride + w as usize].to_vec()).collect::<Vec<u8>>()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(read(&wrapped), read(&copied));
        // Mientras GStreamer lo tiene, el frame sigue vivo aunque la app lo suelte.
        let id = source.id();
        drop(source);
        drop(copied);
        assert!(read(&wrapped)[0].iter().any(|v| *v != 0), "frame {id:x}");
    }

    /// Cada backend disponible: 60 frames, keyframe al principio y cuando se pide.
    #[test]
    #[ignore = "necesita GStreamer con codificadores de vídeo"]
    fn encodes_with_every_backend() {
        for codec in [Codec::H264, Codec::Hevc] {
            for backend in candidates(codec, true) {
                if !works(backend, codec) {
                    println!("{codec:?} {}: no disponible", backend.label());
                    continue;
                }
                let got: Arc<Mutex<Vec<(u64, bool, usize)>>> = Arc::default();
                let sink = got.clone();
                let settings = Settings {
                    codec,
                    width: 1280,
                    height: 720,
                    fps: 30,
                    bitrate_kbps: 3000,
                    keyframe_interval: 60,
                    profile: "high",
                    cbr: true,
                    real_time: true,
                    prefer_hardware: true,
                };
                let enc = VideoEncoder::open(
                    backend,
                    &settings,
                    Arc::new(Box::new(move |p: Packet<'_>| sink.lock().unwrap().push((p.pts_ms, p.keyframe, p.data.len())))),
                )
                .unwrap();
                let started = std::time::Instant::now();
                for i in 0..60u64 {
                    // Entrada 1920x1080: el codificador escala a 1280x720.
                    assert!(enc.push(&frame(1920, 1080, (i * 3) as u8), i * 33, 33, i == 30));
                }
                let until = std::time::Instant::now() + Duration::from_secs(5);
                while got.lock().unwrap().len() < 60 && std::time::Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let got = got.lock().unwrap();
                let keys: Vec<u64> = got.iter().filter(|p| p.1).map(|p| p.0).collect();
                println!(
                    "{codec:?} {}: {} paquetes en {:?}, keyframes en {keys:?} ms",
                    backend.label(),
                    got.len(),
                    started.elapsed()
                );
                assert_eq!(got.len(), 60);
                assert!(got[0].1 && keys.contains(&990), "keyframes: {keys:?}");
                assert!(!enc.failed());
            }
        }
    }
}
