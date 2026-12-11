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

/// Formato en el que se reciben los frames.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Output {
    /// NV12 BT.709 de rango de vídeo (cámaras, vídeo).
    Nv12,
    /// BGRA (pantallas: el texto no pierde color con el submuestreo de croma).
    Bgra,
}

/// `appsink` que entrega cada frame a `on_frame` como buffer de la app.
pub(crate) fn frame_sink(output: Output, on_frame: impl Fn(PixelBuffer) + Send + Sync + 'static) -> gst_app::AppSink {
    let caps = match output {
        Output::Nv12 => gst::Caps::builder("video/x-raw").field("format", "NV12").field("colorimetry", "bt709").build(),
        Output::Bgra => gst::Caps::builder("video/x-raw").field("format", "BGRA").build(),
    };
    let sink = gst_app::AppSink::builder().caps(&caps).max_buffers(2).drop(true).sync(false).build();
    let pool: Mutex<Option<BufferPool>> = Mutex::new(None);
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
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
                dst.data[d..d + row].copy_from_slice(&src[s..s + row]);
            }
        }
    }
    Some(out.into_shared())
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
