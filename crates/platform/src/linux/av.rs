//! Archivos de vídeo con GStreamer: lo que hace AVAssetReader en macOS.
//!
//! `Asset` examina el archivo (duración, pistas, tamaño y orientación) y cada
//! `Reader` es una pasada que decodifica desde un punto sin seguir ningún reloj:
//! quien lee marca el ritmo. `decodebin3` elige el decodificador (NVDEC o VA-API
//! si los hay, si no FFmpeg) y lo negocia con lo que viene detrás, para que la
//! imagen salga ya en memoria del sistema (`decodebin` la dejaría en la GPU). La imagen sale en NV12 BT.709 de rango de vídeo,
//! ya girada si el archivo lo pide (móvil en vertical), y el audio en PCM
//! float32 intercalado.

use super::cv::{BufferPool, PixelBuffer};
use super::gst_util::{self, Output};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::collections::VecDeque;
use std::str::FromStr;
use std::time::Duration;

/// Tamaño y transformación de la pista de vídeo, como en macOS.
#[derive(Clone, Copy, Debug, Default)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Transform {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
}

/// Lo que puede tardar en abrirse un archivo (o en llegar a un punto).
const OPEN_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(10);
/// Lo que se espera cada vez a la siguiente muestra antes de mirar si hubo error
/// o si la otra pista está atascando el archivo.
const PULL_WAIT: gst::ClockTime = gst::ClockTime::from_mseconds(10);
/// Fotogramas apartados como mucho mientras se espera al audio (ver `Reader::pull`).
const MAX_SET_ASIDE: usize = 90;

/// Un archivo de vídeo, ya examinado.
pub struct Asset {
    path: String,
    duration: Option<Duration>,
    /// Tiene audio que se puede decodificar.
    audio: bool,
    /// Ancho y alto de la imagen, y si se gira un cuarto de vuelta.
    video: Option<(u32, u32, bool)>,
}

impl Asset {
    pub fn open(path: &str) -> Self {
        let mut asset = Self { path: path.to_string(), duration: None, audio: false, video: None };
        if let Err(error) = asset.probe() {
            log::warn!("No se pudo examinar el vídeo {path}: {error}");
        }
        asset
    }

    /// Duración en segundos (0 si no se sabe).
    pub fn duration_secs(&self) -> f64 {
        self.duration.map_or(0.0, |d| d.as_secs_f64())
    }

    pub fn has_audio(&self) -> bool {
        self.audio
    }

    /// Tamaño de la imagen y su giro, como `preferredTransform` en macOS.
    pub fn video_geometry(&self) -> Option<(Size, Transform)> {
        let (width, height, rotated) = self.video?;
        let size = Size { width: width as f64, height: height as f64 };
        let turn = if rotated { Transform { a: 0.0, b: 1.0, c: -1.0, d: 0.0 } } else { Transform { a: 1.0, b: 0.0, c: 0.0, d: 1.0 } };
        Some((size, turn))
    }

    /// Abre el archivo sin decodificar la imagen: sólo para saber qué tiene.
    fn probe(&mut self) -> Result<(), String> {
        gst_util::init()?;
        let pipeline = Owned(gst::Pipeline::new());
        let decode = source(&pipeline, &self.path, "audio/x-raw")?;
        let found: Arc<Mutex<Vec<gst::Caps>>> = Arc::default();
        let seen = found.clone();
        // La imagen no se decodifica: basta con lo que dice el contenedor.
        decode.connect("autoplug-continue", false, move |values| {
            let caps = values.get(2)?.get::<gst::Caps>().ok()?;
            // Una pista de imagen (el contenedor también se anuncia como `video/…`, sin tamaño).
            let video = caps.structure(0).is_some_and(|s| s.name().starts_with("video/") && s.has_field("width"));
            seen.lock().unwrap_or_else(|e| e.into_inner()).push(caps);
            Some((!video).to_value())
        });
        // El giro viaja como etiqueta dentro de la pista, antes de la imagen.
        let turned = Arc::new(AtomicBool::new(false));
        let seen = turned.clone();
        decode.connect_pad_added(move |decode, pad| {
            let seen = seen.clone();
            pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                if let Some(gst::EventView::Tag(tag)) = info.event().map(|e| e.view())
                    && let Some(orientation) = tag.tag().get::<gst::tags::ImageOrientation>()
                {
                    let orientation = orientation.get();
                    seen.store(orientation.ends_with("90") || orientation.ends_with("270"), Ordering::Relaxed);
                }
                gst::PadProbeReturn::Ok
            });
            discard(decode, pad);
        });
        let opened = preroll(&pipeline);
        let rotated = turned.load(Ordering::Relaxed);
        self.duration = pipeline
            .query_duration::<gst::ClockTime>()
            .map(|d| Duration::from_nanos(d.nseconds()))
            .filter(|d| !d.is_zero());
        drop(pipeline);
        opened?;
        for caps in found.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let Some(s) = caps.structure(0) else { continue };
            if s.name() == "audio/x-raw" {
                self.audio = true;
            } else if s.name().starts_with("video/") && s.has_field("width") && self.video.is_none() {
                let (w, h) = (s.get::<i32>("width").unwrap_or(0), s.get::<i32>("height").unwrap_or(0));
                self.video = Some((w.max(0) as u32, h.max(0) as u32, rotated));
            }
        }
        Ok(())
    }

    /// Lector desde `start` (posición en el archivo), con imagen sólo si
    /// `with_video` y con el audio en PCM float32 intercalado a `audio_rate`
    /// con `channels` canales. El error explica por qué no se pudo abrir.
    pub fn reader(&self, start: Duration, with_video: bool, audio_rate: u32, channels: u32) -> Result<Reader, String> {
        if !(8_000..=384_000).contains(&audio_rate) || !(1..=32).contains(&channels) {
            return Err("Formato PCM fuera de rango".into());
        }
        let with_video = with_video && self.video.is_some();
        if !with_video && !self.audio {
            return Err(format!("El vídeo {} no tiene imagen ni audio que se pueda leer", self.path));
        }
        gst_util::init()?;
        let pipeline = Owned(gst::Pipeline::new());
        let src = make("filesrc")?;
        src.set_property("location", &self.path);
        let decode = make("decodebin3")?;
        pipeline.add_many([&src, &decode]).map_err(|e| e.to_string())?;
        src.link(&decode).map_err(|e| e.to_string())?;
        // Sin imagen, la pista de vídeo ni se selecciona (no se decodifica);
        // de lo demás, la primera de cada tipo, como hace `decodebin3` solo.
        let audio_wanted = self.audio;
        decode.connect("select-stream", false, move |values| {
            let kind = values.get(2)?.get::<gst::Stream>().ok()?.stream_type();
            let wanted = (kind.contains(gst::StreamType::VIDEO) && with_video) || (kind.contains(gst::StreamType::AUDIO) && audio_wanted);
            Some((if wanted { -1i32 } else { 0 }).to_value())
        });
        let video = with_video.then(|| video_branch(&pipeline)).transpose()?;
        let audio = self.audio.then(|| audio_branch(&pipeline, audio_rate, channels)).transpose()?;
        let inputs = (video.as_ref().map(|(input, _)| input.clone()), audio.as_ref().map(|(input, _)| input.clone()));
        decode.connect_pad_added(move |decode, pad| {
            // `decodebin3` nombra sus salidas por tipo (`video_0`, `audio_0`…).
            let name = pad.name();
            let input = if name.starts_with("video") {
                inputs.0.as_ref()
            } else if name.starts_with("audio") {
                inputs.1.as_ref()
            } else {
                None
            };
            // La primera pista de cada tipo; las demás, fuera.
            match input.and_then(|element| element.static_pad("sink")).filter(|sink| !sink.is_linked()) {
                Some(sink) => {
                    let _ = pad.link(&sink);
                }
                None => discard(decode, pad),
            }
        });
        preroll(&pipeline)?;
        if !start.is_zero() {
            let at = gst::ClockTime::from_nseconds(start.as_nanos().min(u64::MAX as u128) as u64);
            pipeline
                .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, at)
                .map_err(|_| format!("No se pudo saltar a {:.2} s en el vídeo", start.as_secs_f64()))?;
            preroll(&pipeline)?;
        }
        pipeline.set_state(gst::State::Playing).map_err(|_| String::from("El vídeo no se pudo reproducir"))?;
        Ok(Reader {
            pipeline,
            video: video.map(|(_, sink)| sink),
            audio: audio.map(|(_, sink)| sink),
            pool: Mutex::new(None),
            error: Mutex::new(None),
            aside: Default::default(),
        })
    }
}

/// Un pipeline que se para (estado `Null`) al soltarlo, también si falla al abrirse.
struct Owned(gst::Pipeline);

impl std::ops::Deref for Owned {
    type Target = gst::Pipeline;
    fn deref(&self) -> &gst::Pipeline {
        &self.0
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

/// `filesrc ! decodebin` en `pipeline`, que se para en `caps` (lo demás sale sin decodificar).
/// Sólo para examinar el archivo: no negocia la memoria de la imagen con quien la usa.
fn source(pipeline: &gst::Pipeline, path: &str, caps: &str) -> Result<gst::Element, String> {
    let src = make("filesrc")?;
    src.set_property("location", path);
    let decode = make("decodebin")?;
    decode.set_property("caps", gst::Caps::from_str(caps).map_err(|e| e.to_string())?);
    pipeline.add_many([&src, &decode]).map_err(|e| e.to_string())?;
    src.link(&decode).map_err(|e| e.to_string())?;
    Ok(decode)
}

fn make(name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(name).build().map_err(|_| format!("Falta el elemento de GStreamer {name}"))
}

/// Una pista que no se usa: a un `fakesink`, para que no pare el resto.
fn discard(decode: &gst::Element, pad: &gst::Pad) {
    let Some(pipeline) = decode.parent().and_then(|p| p.downcast::<gst::Bin>().ok()) else { return };
    let Ok(sink) = gst::ElementFactory::make("fakesink").property("sync", false).build() else { return };
    if pipeline.add(&sink).is_ok() {
        let _ = sink.sync_state_with_parent();
        if let Some(input) = sink.static_pad("sink") {
            let _ = pad.link(&input);
        }
    }
}

/// Pasa a pausa con todo preparado (o explica por qué no).
fn preroll(pipeline: &gst::Pipeline) -> Result<(), String> {
    let result = pipeline.set_state(gst::State::Paused);
    let (done, ..) = pipeline.state(OPEN_TIMEOUT);
    if let Some(error) = bus_error(pipeline) {
        return Err(error);
    }
    match (result, done) {
        (Err(_), _) | (_, Err(_)) => Err("GStreamer no pudo abrir el vídeo".into()),
        (_, Ok(gst::StateChangeSuccess::Async)) => Err("El vídeo tarda demasiado en abrirse".into()),
        _ => Ok(()),
    }
}

/// El primer error del pipeline, si lo hubo.
fn bus_error(pipeline: &gst::Pipeline) -> Option<String> {
    let message = pipeline.bus()?.pop_filtered(&[gst::MessageType::Error])?;
    match message.view() {
        gst::MessageView::Error(e) => Some(format!("{} ({:?})", e.error(), e.debug())),
        _ => None,
    }
}

/// `queue ! videoflip ! videoconvert ! appsink` (NV12 BT.709). Devuelve la entrada y el sumidero.
fn video_branch(pipeline: &gst::Pipeline) -> Result<(gst::Element, gst_app::AppSink), String> {
    // Pocos fotogramas decodificados en espera: la memoria la ocupa el
    // comprimido, en la cola de `decodebin`, que reparte las pistas.
    let queue = gst::ElementFactory::make("queue")
        .property("max-size-buffers", 3u32)
        .property("max-size-time", 0u64)
        .property("max-size-bytes", 0u32)
        .build()
        .map_err(|_| String::from("Falta el elemento de GStreamer queue"))?;
    let flip = make("videoflip")?;
    flip.set_property_from_str("video-direction", "auto");
    let convert = make("videoconvert")?;
    let caps = gst::Caps::builder("video/x-raw").field("format", "NV12").field("colorimetry", "bt709").build();
    let sink = gst_app::AppSink::builder().caps(&caps).max_buffers(2).drop(false).sync(false).build();
    let sink_element: &gst::Element = sink.upcast_ref();
    pipeline.add_many([&queue, &flip, &convert, sink_element]).map_err(|e| e.to_string())?;
    gst::Element::link_many([&queue, &flip, &convert, sink_element]).map_err(|e| e.to_string())?;
    Ok((queue, sink))
}

/// `queue ! audioconvert ! audioresample ! appsink` (F32 intercalado).
fn audio_branch(pipeline: &gst::Pipeline, rate: u32, channels: u32) -> Result<(gst::Element, gst_app::AppSink), String> {
    // Hasta 2 s de audio esperando a que se lea (unos cientos de KB): la imagen
    // no se queda parada si el audio se lee más despacio.
    let queue = gst::ElementFactory::make("queue")
        .property("max-size-buffers", 0u32)
        .property("max-size-bytes", 0u32)
        .property("max-size-time", 2_000_000_000u64)
        .build()
        .map_err(|_| String::from("Falta el elemento de GStreamer queue"))?;
    let convert = make("audioconvert")?;
    let resample = make("audioresample")?;
    let caps = gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("layout", "interleaved")
        .field("rate", rate as i32)
        .field("channels", channels as i32)
        .build();
    let sink = gst_app::AppSink::builder().caps(&caps).max_buffers(16).drop(false).sync(false).build();
    let sink_element: &gst::Element = sink.upcast_ref();
    pipeline.add_many([&queue, &convert, &resample, sink_element]).map_err(|e| e.to_string())?;
    gst::Element::link_many([&queue, &convert, &resample, sink_element]).map_err(|e| e.to_string())?;
    Ok((queue, sink))
}

/// Un fotograma y su posición en el archivo.
pub struct VideoSample {
    pub pts: Duration,
    /// `None` si no se pudo copiar (se salta).
    pub image: Option<PixelBuffer>,
}

/// Un bloque de audio (PCM float32 intercalado) y su posición en el archivo.
pub struct AudioSample {
    pub pts: Duration,
    pub data: Vec<f32>,
}

/// Una pasada de lectura por el archivo.
pub struct Reader {
    pipeline: Owned,
    video: Option<gst_app::AppSink>,
    audio: Option<gst_app::AppSink>,
    pool: Mutex<Option<BufferPool>>,
    error: Mutex<Option<String>>,
    /// Muestras de imagen y de audio sacadas de su sumidero para que el archivo
    /// avance mientras se esperaba a la otra pista.
    aside: [Mutex<VecDeque<gst::Sample>>; 2],
}

impl Reader {
    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }

    pub fn has_video(&self) -> bool {
        self.video.is_some()
    }

    /// Siguiente fotograma (`None` al acabar, si falla o sin vídeo).
    pub fn next_video(&self) -> Option<VideoSample> {
        let sample = self.pull(VIDEO)?;
        let pts = position(&sample);
        Some(VideoSample { pts, image: gst_util::copy_frame(&sample, Output::Nv12, &self.pool) })
    }

    /// Siguiente bloque de audio (`None` al acabar, si falla o sin audio).
    pub fn next_audio(&self) -> Option<AudioSample> {
        let sample = self.pull(AUDIO)?;
        let pts = position(&sample);
        let map = sample.buffer()?.map_readable().ok()?;
        let data = map.as_slice().as_chunks::<4>().0.iter().map(|bytes| f32::from_le_bytes(*bytes)).collect();
        Some(AudioSample { pts, data })
    }

    fn sink(&self, track: usize) -> Option<&gst_app::AppSink> {
        if track == VIDEO { self.video.as_ref() } else { self.audio.as_ref() }
    }

    /// Espera la siguiente muestra de la pista `track`, atento a los errores.
    ///
    /// Las pistas van entrelazadas en el archivo: si la otra tiene su cola llena
    /// porque aún no se ha leído (el reproductor se pone al día pidiendo primero
    /// el audio), el archivo no avanza y esta nunca llegaría. Mientras se espera,
    /// lo que sale por la otra se aparta (como hace AVAssetReader en macOS); de la
    /// imagen, como mucho `MAX_SET_ASIDE` fotogramas, soltando los más antiguos.
    fn pull(&self, track: usize) -> Option<gst::Sample> {
        let sink = self.sink(track)?;
        if let Some(sample) = lock(&self.aside[track]).pop_front() {
            return Some(sample);
        }
        let other = 1 - track;
        loop {
            if let Some(sample) = sink.try_pull_sample(PULL_WAIT) {
                return Some(sample);
            }
            if let Some(stalled) = self.sink(other)
                && let Some(sample) = stalled.try_pull_sample(gst::ClockTime::ZERO)
            {
                let mut aside = lock(&self.aside[other]);
                aside.push_back(sample);
                if other == VIDEO && aside.len() > MAX_SET_ASIDE {
                    aside.pop_front();
                }
                continue;
            }
            if let Some(error) = bus_error(&self.pipeline) {
                *self.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error);
            }
            if sink.is_eos() || self.error.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                return None;
            }
        }
    }

    /// Vuelve a leer desde `start` con el mismo pipeline: arrancar otro
    /// decodificador por hardware cuesta unas décimas (NVDEC crea su contexto de
    /// CUDA), demasiado para cada vuelta de un vídeo en bucle.
    pub fn rewind(&self, start: Duration) -> Result<(), String> {
        let at = gst::ClockTime::from_nseconds(start.as_nanos().min(u64::MAX as u128) as u64);
        self.pipeline
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, at)
            .map_err(|_| format!("No se pudo volver a {:.2} s en el vídeo", start.as_secs_f64()))?;
        *self.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.aside.iter().for_each(|aside| lock(aside).clear());
        Ok(())
    }

    /// El error que cortó la pasada, si lo hubo.
    pub fn finish(&self) -> Option<String> {
        if let Some(error) = bus_error(&self.pipeline) {
            return Some(error);
        }
        self.error.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

const VIDEO: usize = 0;
const AUDIO: usize = 1;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Posición de una muestra en el archivo (0 si no la trae).
fn position(sample: &gst::Sample) -> Duration {
    let Some(pts) = sample.buffer().and_then(|b| b.pts()) else { return Duration::ZERO };
    let stream = sample
        .segment()
        .and_then(|segment| segment.downcast_ref::<gst::ClockTime>())
        .and_then(|segment| segment.to_stream_time(pts))
        .unwrap_or(pts);
    Duration::from_nanos(stream.nseconds())
}

/// Escribe en `path` un MP4 de `frames` fotogramas a 30 fps (320×240, H.264)
/// con un tono de 440 Hz (AAC), girado 90° si `rotate`. Para las pruebas.
#[doc(hidden)]
pub fn write_test_video(path: &str, frames: u32, rotate: bool) -> Result<(), String> {
    gst_util::init()?;
    let tag = if rotate { "! taginject tags=\"image-orientation=rotate-90\" " } else { "" };
    // Bloques de AAC de 1024 muestras a 48 kHz que cubren la imagen.
    let audio_buffers = (frames as u64 * 48_000).div_ceil(30 * 1024);
    let launch = format!(
        "videotestsrc num-buffers={frames} ! video/x-raw,format=I420,width=320,height=240,framerate=30/1 ! x264enc {tag}! h264parse ! queue ! mp4mux name=mux ! filesink name=out \
         audiotestsrc num-buffers={audio_buffers} samplesperbuffer=1024 freq=440 ! audio/x-raw,rate=48000,channels=2 ! avenc_aac ! queue ! mux."
    );
    let pipeline = Owned(gst::parse::launch(&launch).map_err(|e| e.to_string())?.downcast::<gst::Pipeline>().map_err(|_| "No es un pipeline")?);
    // La ruta como propiedad: en el texto del pipeline, las `\` de Windows serían escapes.
    pipeline.by_name("out").ok_or("Sin filesink")?.set_property("location", path);
    pipeline.set_state(gst::State::Playing).map_err(|_| "No se pudo escribir el vídeo")?;
    let bus = pipeline.bus().ok_or("Sin bus")?;
    let message = bus.timed_pop_filtered(gst::ClockTime::from_seconds(60), &[gst::MessageType::Eos, gst::MessageType::Error]);
    match message.as_ref().map(|m| m.view()) {
        Some(gst::MessageView::Eos(_)) => Ok(()),
        Some(gst::MessageView::Error(e)) => Err(e.error().to_string()),
        _ => Err("El vídeo tardó demasiado en escribirse".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lee la pasada entera alternando imagen y audio, como el reproductor.
    fn read_all(reader: &Reader) -> (Vec<VideoSample>, Vec<AudioSample>) {
        let (mut video, mut audio) = (Vec::new(), Vec::new());
        let (mut video_done, mut audio_done) = (!reader.has_video(), !reader.has_audio());
        while !(video_done && audio_done) {
            if !video_done {
                match reader.next_video() {
                    Some(sample) => video.push(sample),
                    None => video_done = true,
                }
            }
            for _ in 0..2 {
                if !audio_done {
                    match reader.next_audio() {
                        Some(sample) => audio.push(sample),
                        None => audio_done = true,
                    }
                }
            }
        }
        (video, audio)
    }

    #[test]
    fn reads_video_and_audio_from_a_point() {
        let dir = std::env::temp_dir().join(format!("midulive-av-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("muestra.mp4").display().to_string();
        write_test_video(&path, 60, false).unwrap();
        let asset = Asset::open(&path);
        assert!((asset.duration_secs() - 2.0).abs() < 0.1, "duración {}", asset.duration_secs());
        assert!(asset.has_audio());
        let (size, turn) = asset.video_geometry().unwrap();
        assert_eq!((size.width, size.height, turn.a), (320.0, 240.0, 1.0));

        let reader = asset.reader(Duration::ZERO, true, 48_000, 2).unwrap();
        let (frames, audio) = read_all(&reader);
        assert_eq!(frames.len(), 60);
        let first = frames[0].image.as_ref().unwrap();
        assert_eq!((first.width(), first.height()), (320, 240));
        assert!(frames.windows(2).all(|w| w[1].pts > w[0].pts), "en orden");
        let samples: usize = audio.iter().map(|s| s.data.len() / 2).sum();
        assert!((samples as i64 - 96_000).abs() < 4_000, "{samples} muestras de audio");
        assert!(reader.finish().is_none());

        // Desde el segundo 1, sin imagen: sólo audio, que empieza ahí.
        let reader = asset.reader(Duration::from_secs(1), false, 48_000, 2).unwrap();
        assert!(reader.next_video().is_none());
        let first = reader.next_audio().unwrap();
        assert!((first.pts.as_secs_f64() - 1.0).abs() < 0.05, "{:?}", first.pts);
        // Con imagen, desde el segundo 1.
        let reader = asset.reader(Duration::from_secs(1), true, 48_000, 2).unwrap();
        let (frames, _) = read_all(&reader);
        assert!((frames[0].pts.as_secs_f64() - 1.0).abs() < 0.05, "{:?}", frames[0].pts);
        assert!((29..=31).contains(&frames.len()), "{} fotogramas desde el segundo 1", frames.len());

        // Todo el audio antes que la imagen (como al ponerse al día con retraso):
        // no se queda esperando a que alguien lea la imagen.
        let reader = asset.reader(Duration::ZERO, true, 48_000, 2).unwrap();
        let samples: usize = std::iter::from_fn(|| reader.next_audio()).map(|s| s.data.len() / 2).sum();
        assert!((samples as i64 - 96_000).abs() < 4_000, "{samples} muestras de audio");
        assert_eq!(std::iter::from_fn(|| reader.next_video()).count(), 60);

        // Otra vuelta con el mismo lector, desde el principio.
        let reader = asset.reader(Duration::ZERO, true, 48_000, 2).unwrap();
        assert_eq!(read_all(&reader).0.len(), 60);
        reader.rewind(Duration::ZERO).unwrap();
        let (frames, audio) = read_all(&reader);
        assert_eq!(frames.len(), 60, "segunda vuelta");
        assert!(frames[0].pts < Duration::from_millis(40) && !audio.is_empty());

        // Grabado en vertical: se gira.
        let rotated = dir.join("vertical.mp4").display().to_string();
        write_test_video(&rotated, 60, true).unwrap();
        let asset = Asset::open(&rotated);
        assert_eq!(asset.video_geometry().unwrap().1.b, 1.0, "girado");
        let reader = asset.reader(Duration::ZERO, true, 48_000, 2).unwrap();
        let image = reader.next_video().unwrap().image.unwrap();
        assert_eq!((image.width(), image.height()), (240, 320));

        // Un archivo que no es un vídeo.
        let bad = dir.join("malo.mp4");
        std::fs::write(&bad, b"no soy un video").unwrap();
        assert!(Asset::open(&bad.display().to_string()).reader(Duration::ZERO, true, 48_000, 2).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
