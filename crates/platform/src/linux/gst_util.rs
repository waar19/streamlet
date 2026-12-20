//! Piezas comunes de las capturas con GStreamer: iniciar la librería, recibir
//! frames en un `appsink` como buffers de la app y vigilar los errores.

use super::cv::{BufferPool, ColorMatrix, PixelBuffer, format};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub(crate) fn init() -> Result<(), String> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| gst::init().map_err(|e| format!("GStreamer no se pudo iniciar: {e}"))).clone()
}

/// Ejecuta `f` en un hilo nuevo de prioridad normal y espera su resultado.
///
/// En Windows, GLib da a cada hilo que crea la prioridad del hilo que lo pide;
/// si ése está en MMCSS (compositor, audio), Windows rechaza esa prioridad y
/// GLib aborta el proceso («Error setting new thread priority»). Abrir un
/// codificador crea hilos (AMF, D3D11…): desde los hilos con plazo, por aquí.
pub(crate) fn on_plain_thread<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        match std::thread::Builder::new().name("midulive-gst-open".into()).spawn_scoped(scope, f) {
            Ok(handle) => handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            Err(e) => panic!("no se pudo crear un hilo: {e}"),
        }
    })
}

/// Formato en el que se reciben los frames.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Output {
    /// NV12 BT.709 de rango de vídeo (cámaras, vídeo).
    Nv12,
    /// BGRA (pantallas: el texto no pierde color con el submuestreo de croma).
    Bgra,
}

/// Cada cuánto pasa una imagen mientras nadie la ve (como el 1 fps de macOS):
/// al volver a verse no se muestra una imagen de hace minutos.
const IDLE_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// Si una imagen pasa: siempre a la vista; si no, una por `IDLE_EVERY`.
pub(crate) fn idle_passes(active: bool, last: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    active || last.is_none_or(|last| now.saturating_duration_since(last) >= IDLE_EVERY)
}

/// `appsink` que entrega cada frame a `on_frame` como buffer de la app. Con
/// `active` en falso (nadie ve la captura) sólo copia una imagen por segundo.
pub(crate) fn frame_sink(
    output: Output,
    active: Option<Arc<AtomicBool>>,
    on_frame: impl Fn(PixelBuffer) + Send + Sync + 'static,
) -> gst_app::AppSink {
    let caps = match output {
        Output::Nv12 => gst::Caps::builder("video/x-raw").field("format", "NV12").field("colorimetry", "bt709").build(),
        // BGRx (lo habitual en pantallas) entra tal cual: el alfa se pone opaco
        // en la copia que ya se hace, sin otra pasada de `videoconvert`.
        Output::Bgra => gst::Caps::builder("video/x-raw").field("format", gst::List::new(["BGRx", "BGRA"])).build(),
    };
    let sink = gst_app::AppSink::builder().caps(&caps).max_buffers(2).drop(true).sync(false).build();
    let pool: Mutex<Option<BufferPool>> = Mutex::new(None);
    let last: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                if let Some(active) = &active
                    && let Ok(mut last) = last.lock()
                {
                    let now = std::time::Instant::now();
                    let shown = active.load(Ordering::Relaxed);
                    if !idle_passes(shown, *last, now) {
                        return Ok(gst::FlowSuccess::Ok);
                    }
                    *last = Some(now);
                }
                if let Some(frame) = copy_frame(&sample, output, &pool) {
                    on_frame(frame);
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    sink
}

/// Copia un frame de GStreamer a un buffer de la app.
pub(crate) fn copy_frame(sample: &gst::Sample, output: Output, pool: &Mutex<Option<BufferPool>>) -> Option<PixelBuffer> {
    let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(sample.buffer()?, &info).ok()?;
    let (width, height) = (info.width(), info.height());
    let pixel_format = if output == Output::Nv12 { format::NV12_VIDEO } else { format::BGRA };
    let mut pool = pool.lock().ok()?;
    if pool.as_ref().is_none_or(|p| (p.width, p.height) != (width, height)) {
        *pool = BufferPool::new(width, height, pixel_format, ColorMatrix::Bt709);
    }
    let mut out = pool.as_ref()?.next_mut()?;
    {
        let mut lock = out.lock()?;
        let planes: &[usize] = if output == Output::Nv12 {
            // Y: 1 byte por píxel; CbCr: 2 bytes por cada 2 píxeles.
            &[width as usize, (width as usize).div_ceil(2) * 2]
        } else {
            &[width as usize * 4]
        };
        let opaque = info.format() == gst_video::VideoFormat::Bgrx;
        for (plane, &bytes) in planes.iter().enumerate() {
            let src = frame.plane_data(plane as u32).ok()?;
            let src_stride = frame.plane_stride()[plane] as usize;
            let dst = lock.plane_mut(plane)?;
            let row = bytes.min(dst.stride).min(src_stride);
            for y in 0..dst.height {
                let (s, d) = (y * src_stride, y * dst.stride);
                if s + row > src.len() || d + row > dst.data.len() {
                    break;
                }
                let (to, from) = (&mut dst.data[d..d + row], &src[s..s + row]);
                if opaque {
                    copy_opaque(to, from);
                } else {
                    to.copy_from_slice(from);
                }
            }
        }
    }
    Some(out.into_shared())
}

/// Copia píxeles BGRx poniendo el cuarto byte (alfa) a 255. El compilador lo
/// vectoriza: cuesta lo mismo que la copia, no una pasada aparte.
fn copy_opaque(to: &mut [u8], from: &[u8]) {
    for (d, s) in to.as_chunks_mut::<4>().0.iter_mut().zip(from.chunks_exact(4)) {
        d.copy_from_slice(&[s[0], s[1], s[2], 255]);
    }
}

/// Vigila los errores del pipeline hasta que `stop` se active: los registra
/// con `what` y marca `failed` (la app sabe así que hay que reabrir la captura).
pub(crate) fn watch_bus(pipeline: &gst::Pipeline, what: String, failed: Arc<AtomicBool>, stop: Arc<AtomicBool>) {
    let Some(bus) = pipeline.bus() else { return };
    super::process::spawn_detached("midulive-gst-bus", move || {
        while !stop.load(Ordering::Relaxed) {
            let Some(message) =
                bus.timed_pop_filtered(gst::ClockTime::from_mseconds(200), &[gst::MessageType::Error, gst::MessageType::Eos])
            else {
                continue;
            };
            match message.view() {
                gst::MessageView::Error(e) => log::warn!("{what}: {} ({:?})", e.error(), e.debug()),
                _ => log::warn!("{what}: dejó de entregar vídeo"),
            }
            failed.store(true, Ordering::Relaxed);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(format: &str, bytes: &[u8], width: i32) -> gst::Sample {
        init().unwrap();
        let caps = gst::Caps::builder("video/x-raw")
            .field("format", format)
            .field("width", width)
            .field("height", 1)
            .field("framerate", gst::Fraction::new(30, 1))
            .build();
        gst::Sample::builder().buffer(&gst::Buffer::from_slice(bytes.to_vec())).caps(&caps).build()
    }

    /// Una pantalla que no se ve (de otra escena, abierta para cambiar al
    /// instante) da una imagen por segundo, como en macOS: no se copia cada una.
    #[test]
    fn an_unseen_capture_passes_one_frame_a_second() {
        let t0 = std::time::Instant::now();
        let ms = |n| t0 + std::time::Duration::from_millis(n);
        assert!(idle_passes(true, Some(ms(0)), ms(10)), "a la vista: todas");
        assert!(idle_passes(false, None, ms(0)), "la primera siempre");
        assert!(!idle_passes(false, Some(ms(0)), ms(500)));
        assert!(idle_passes(false, Some(ms(0)), ms(1000)), "una por segundo");
    }

    /// Con una fuente de 30 fps de verdad: cerrada pasan una o dos; abierta, muchas.
    #[test]
    fn a_gated_sink_skips_frames_while_unseen() {
        init().unwrap();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let active = Arc::new(AtomicBool::new(false));
        let seen = count.clone();
        let sink = frame_sink(Output::Bgra, Some(active.clone()), move |_| {
            seen.fetch_add(1, Ordering::Relaxed);
        });
        let src = gst::ElementFactory::make("videotestsrc").property("is-live", true).build().unwrap();
        let caps = gst::Caps::builder("video/x-raw").field("format", "BGRx").field("width", 64).field("height", 36).field("framerate", gst::Fraction::new(30, 1)).build();
        let filter = gst::ElementFactory::make("capsfilter").property("caps", &caps).build().unwrap();
        let pipeline = gst::Pipeline::new();
        let chain = [src, filter, sink.upcast()];
        pipeline.add_many(&chain).unwrap();
        gst::Element::link_many(&chain).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(600));
        let unseen = count.load(Ordering::Relaxed);
        active.store(true, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(600));
        let seen_now = count.load(Ordering::Relaxed) - unseen;
        pipeline.set_state(gst::State::Null).unwrap();
        assert!(unseen <= 2, "sin verse pasaron {unseen}");
        assert!(seen_now >= 10, "a la vista sólo pasaron {seen_now}");
    }

    /// Las pantallas llegan casi siempre en BGRx: se aceptan tal cual (sin
    /// una pasada de `videoconvert`) y el alfa se pone opaco al copiarlas.
    #[test]
    fn bgrx_screens_are_copied_opaque_without_a_conversion() {
        init().unwrap();
        let sink = frame_sink(Output::Bgra, None, |_| {});
        let caps = sink.caps().unwrap();
        let formats: Vec<String> = caps.structure(0).unwrap().get::<gst::List>("format").unwrap().iter().map(|v| v.get::<String>().unwrap()).collect();
        assert!(formats.contains(&"BGRx".to_string()) && formats.contains(&"BGRA".to_string()), "{formats:?}");

        let pool = Mutex::new(None);
        let frame = copy_frame(&sample("BGRx", &[1, 2, 3, 0, 4, 5, 6, 9], 2), Output::Bgra, &pool).unwrap();
        assert_eq!(frame.plane_bytes(0).unwrap().0, &[1, 2, 3, 255, 4, 5, 6, 255]);
        let frame = copy_frame(&sample("BGRA", &[1, 2, 3, 40, 4, 5, 6, 9], 2), Output::Bgra, &pool).unwrap();
        assert_eq!(frame.plane_bytes(0).unwrap().0, &[1, 2, 3, 40, 4, 5, 6, 9], "el alfa real se respeta");
    }
}
