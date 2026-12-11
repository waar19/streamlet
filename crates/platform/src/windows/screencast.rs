//! Captura de pantalla en Windows con `d3d11screencapturesrc` de GStreamer
//! (Desktop Duplication / Windows Graphics Capture).
//!
//! Fase 0 del port: se captura la pantalla principal. Elegir otra pantalla o
//! una ventana (Windows sí deja listarlas, como macOS) llegará en la siguiente
//! fase; mientras, una fuente de ventana falla con un aviso.
//!
//! Misma API que el módulo de Linux. En Windows no hay diálogo del sistema ni
//! *restore token*: `restore_token` siempre es `None`.

use super::cv::PixelBuffer;
use super::gst_util;
use gstreamer as gst;
use gstreamer::prelude::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Qué se comparte.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Monitor,
    Window,
}

/// Pantallas: de momento, sólo la principal, con su resolución.
pub fn monitors() -> Vec<(String, u32, u32)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    // SAFETY: `GetSystemMetrics` sólo lee una métrica del sistema.
    let (width, height) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    if width <= 0 || height <= 0 {
        return Vec::new();
    }
    vec![("DISPLAY1".into(), width as u32, height as u32)]
}

/// Captura en marcha. Se para al soltarla.
pub struct ScreenCapture {
    pipeline: gst::Pipeline,
    failed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    /// En Windows no hay token: siempre `None`.
    pub restore_token: Option<String>,
    /// Tamaño de la pantalla capturada.
    pub size: Option<(i32, i32)>,
}

impl ScreenCapture {
    /// Captura la pantalla principal y entrega sus frames, como mucho a `fps`,
    /// a `on_frame`. Las ventanas todavía no se pueden capturar.
    pub fn start(
        kind: Kind,
        cursor: bool,
        _restore_token: Option<&str>,
        fps: u32,
        on_frame: impl Fn(PixelBuffer) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        if kind == Kind::Window {
            return Err("capturar una ventana todavía no está disponible en Windows".into());
        }
        gst_util::init()?;
        let src = gst::ElementFactory::make("d3d11screencapturesrc")
            .property("show-cursor", cursor)
            .build()
            .map_err(|_| "falta el elemento d3d11screencapturesrc de GStreamer (plugins-bad)".to_string())?;
        let make = |name: &str| gst::ElementFactory::make(name).build().map_err(|_| format!("falta el elemento {name} de GStreamer"));
        let rate = gst::ElementFactory::make("videorate")
            .property("drop-only", true)
            .property("max-rate", fps.max(1) as i32)
            .build()
            .map_err(|_| "falta el elemento videorate de GStreamer".to_string())?;
        let convert = gst::ElementFactory::make("videoconvert")
            .property("n-threads", 0u32)
            .build()
            .map_err(|_| "falta el elemento videoconvert de GStreamer".to_string())?;
        let sink = gst_util::frame_sink(gst_util::Output::Bgra, on_frame);
        // La captura sale en memoria de la GPU (D3D11): `d3d11download` la baja.
        let chain = [src, make("d3d11download")?, make("queue")?, rate, convert, sink.upcast()];
        let pipeline = gst::Pipeline::new();
        pipeline.add_many(&chain).map_err(|e| e.to_string())?;
        gst::Element::link_many(&chain).map_err(|e| format!("no se pudo montar la captura de pantalla: {e}"))?;
        pipeline.set_state(gst::State::Playing).map_err(|_| "no se pudo abrir la captura de pantalla".to_string())?;

        let failed = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        gst_util::watch_bus(&pipeline, "Captura de pantalla".to_string(), failed.clone(), stop.clone());
        let size = monitors().first().map(|(_, w, h)| (*w as i32, *h as i32));
        log::info!("Captura de pantalla abierta ({size:?})");
        Ok(Self { pipeline, failed, stop, restore_token: None, size })
    }

    /// Se cortó (cambió la resolución, se bloqueó la sesión…).
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
