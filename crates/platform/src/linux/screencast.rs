//! Captura de pantalla y ventanas en Linux con el portal ScreenCast de
//! xdg-desktop-portal (funciona en Wayland y en X11) y PipeWire.
//!
//! En Wayland una app no puede listar pantallas ni ventanas: el escritorio
//! (GNOME, KDE…) muestra su propio diálogo para elegir qué compartir. El portal
//! devuelve un *restore token* con el que la siguiente vez se reabre lo mismo
//! sin preguntar; la app lo guarda por fuente.
//!
//! La imagen llega por PipeWire y se recibe con `pipewiresrc` de GStreamer, en
//! BGRA (el texto de una pantalla pierde nitidez con el submuestreo de NV12).

use super::cv::PixelBuffer;
use super::gst_util;
use ashpd::WindowIdentifier;
use ashpd::desktop::PersistMode;
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use gstreamer as gst;
use gstreamer::prelude::*;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// La ventana delante de la que el escritorio abre su diálogo de captura,
/// como texto del portal (`wayland:…`, `x11:…`).
static PARENT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// El diálogo de captura sale delante de `window` (la principal de Streamlet).
/// Sin padre, GNOME lo abre como una ventana más y puede quedar detrás:
/// la captura se queda esperando sin que se vea qué elegir. Llamar una vez,
/// desde el hilo de la ventana, cuando ya está abierta.
pub fn set_parent_window(window: &(impl raw_window_handle::HasWindowHandle + raw_window_handle::HasDisplayHandle)) {
    let (Ok(handle), Ok(display)) = (window.window_handle(), window.display_handle()) else {
        log::warn!("Captura: la ventana no tiene identificador; el diálogo del sistema puede abrirse detrás");
        return;
    };
    let Some(identifier) = pollster::block_on(WindowIdentifier::from_raw_handle(&handle.as_raw(), Some(&display.as_raw()))) else {
        log::warn!("Captura: el escritorio no exporta la ventana; el diálogo del sistema puede abrirse detrás");
        return;
    };
    let text = identifier.to_string();
    log::info!("Captura: el diálogo del sistema se abrirá delante de Streamlet ({})", text.split(':').next().unwrap_or("?"));
    *PARENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(text);
    // En Wayland la ventana deja de estar exportada al soltarlo: vive lo que la app.
    std::mem::forget(identifier);
}

/// El identificador del portal a partir de su texto.
fn parent_identifier(text: &str) -> Option<WindowIdentifier> {
    if let Some(handle) = text.strip_prefix("wayland:").filter(|h| !h.is_empty()) {
        return Some(WindowIdentifier::from_xdg_foreign_exported(handle.to_string()));
    }
    let xid = text.strip_prefix("x11:")?;
    std::os::raw::c_ulong::from_str_radix(xid, 16).ok().map(WindowIdentifier::from_xid)
}

/// Qué se comparte.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Monitor,
    Window,
}

/// Pantallas conectadas: conector (`eDP-1`, `HDMI-A-1`…) y resolución.
pub fn monitors() -> Vec<(String, u32, u32)> {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else { return Vec::new() };
    let mut out: Vec<(String, u32, u32)> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let name = e.file_name().into_string().ok()?;
            // «card1-eDP-1» → «eDP-1»
            let connector = name.split_once('-').filter(|(card, _)| card.starts_with("card"))?.1.to_string();
            if std::fs::read_to_string(e.path().join("status")).ok()?.trim() != "connected" {
                return None;
            }
            let modes = std::fs::read_to_string(e.path().join("modes")).ok()?;
            let (w, h) = modes.lines().next()?.split_once('x')?;
            Some((connector, w.parse().ok()?, h.trim_end_matches(|c: char| !c.is_ascii_digit()).parse().ok()?))
        })
        .collect();
    // La integrada primero (suele ser la principal de un portátil).
    out.sort_by_key(|(c, _, _)| (!c.starts_with("eDP") && !c.starts_with("LVDS") && !c.starts_with("DSI"), c.clone()));
    out
}

/// Captura en marcha. Se para al soltarla (y se cierra la sesión del portal).
pub struct ScreenCapture {
    pipeline: gst::Pipeline,
    failed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    /// Token para reabrir lo mismo sin preguntar (guárdalo para la próxima vez).
    pub restore_token: Option<String>,
    /// Tamaño que dio el portal.
    pub size: Option<(i32, i32)>,
    /// La sesión del portal vive en su hilo hasta que esto se suelta.
    _session: std::sync::mpsc::Sender<()>,
    _fd: OwnedFd,
}

struct Opened {
    fd: OwnedFd,
    node: u32,
    size: Option<(i32, i32)>,
    token: Option<String>,
}

impl ScreenCapture {
    /// Pide al escritorio una pantalla o ventana (con `restore_token`, la misma
    /// que la última vez, sin diálogo si el escritorio lo permite) y entrega sus
    /// frames, como mucho a `fps`, a `on_frame`. Bloquea hasta que el usuario
    /// elige o cancela: llamar fuera del hilo de la interfaz. Con `active` en
    /// falso (no se ve) entrega sólo una imagen por segundo.
    pub fn start(
        kind: Kind,
        cursor: bool,
        restore_token: Option<&str>,
        fps: u32,
        active: Option<Arc<AtomicBool>>,
        on_frame: impl Fn(PixelBuffer) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        gst_util::init()?;
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        let (close_tx, close_rx) = std::sync::mpsc::channel::<()>();
        let token = restore_token.map(str::to_string);
        let parent = PARENT.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // La sesión del portal tiene que seguir abierta mientras se captura: vive
        // en su propio hilo y se cierra cuando se suelta `close_tx`.
        super::process::spawn_detached("midulive-portal", move || {
            pollster::block_on(async move {
                let proxy = match Screencast::new().await {
                    Ok(proxy) => proxy,
                    Err(e) => return drop(opened_tx.send(Err(format!("el portal de captura no está disponible: {e}")))),
                };
                let result = async {
                    let session = proxy.create_session(Default::default()).await?;
                    let cursor_mode = if cursor { CursorMode::Embedded } else { CursorMode::Hidden };
                    let sources = if kind == Kind::Monitor { SourceType::Monitor } else { SourceType::Window };
                    proxy
                        .select_sources(
                            &session,
                            SelectSourcesOptions::default()
                                .set_cursor_mode(cursor_mode)
                                .set_sources(Some(sources.into()))
                                .set_multiple(false)
                                .set_persist_mode(PersistMode::ExplicitlyRevoked)
                                .set_restore_token(token.as_deref()),
                        )
                        .await?;
                    let parent = parent.as_deref().and_then(parent_identifier);
                    let streams = proxy.start(&session, parent.as_ref(), Default::default()).await?.response()?;
                    let stream = streams.streams().first().ok_or(ashpd::Error::NoResponse)?.clone();
                    let fd = proxy.open_pipe_wire_remote(&session, Default::default()).await?;
                    let opened = Opened {
                        fd,
                        node: stream.pipe_wire_node_id(),
                        size: stream.size(),
                        token: streams.restore_token().map(str::to_string),
                    };
                    Ok::<_, ashpd::Error>((session, opened))
                }
                .await;
                match result {
                    Ok((session, opened)) => {
                        let _ = opened_tx.send(Ok(opened));
                        // Hasta que la captura se suelte.
                        let _ = close_rx.recv();
                        let _ = session.close().await;
                    }
                    Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => {
                        let _ = opened_tx.send(Err("se canceló la elección en el diálogo del sistema".into()));
                    }
                    Err(e) => {
                        let _ = opened_tx.send(Err(format!("el portal no abrió la captura: {e}")));
                    }
                }
            });
        });
        let opened = opened_rx.recv().map_err(|_| "el portal se cerró sin responder".to_string())??;

        let src = gst::ElementFactory::make("pipewiresrc")
            .property("fd", opened.fd.as_raw_fd())
            .property("path", opened.node.to_string())
            .property("do-timestamp", true)
            // Una pantalla quieta no manda frames: repite el último para no quedarse sin imagen.
            .property("keepalive-time", 1000i32)
            .build()
            .map_err(|_| "falta el elemento pipewiresrc: instala gstreamer1.0-pipewire".to_string())?;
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
        let sink = gst_util::frame_sink(gst_util::Output::Bgra, active, on_frame);
        let chain = [src, make("queue")?, rate, convert, sink.upcast()];
        let pipeline = gst::Pipeline::new();
        pipeline.add_many(&chain).map_err(|e| e.to_string())?;
        gst::Element::link_many(&chain).map_err(|e| format!("no se pudo montar la captura de pantalla: {e}"))?;
        pipeline.set_state(gst::State::Playing).map_err(|_| "PipeWire no entregó la captura".to_string())?;

        let failed = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let what = if kind == Kind::Monitor { "Captura de pantalla" } else { "Captura de ventana" };
        gst_util::watch_bus(&pipeline, what.to_string(), failed.clone(), stop.clone());
        log::info!("{what} abierta (nodo PipeWire {}, {:?})", opened.node, opened.size);
        Ok(Self {
            pipeline,
            failed,
            stop,
            restore_token: opened.token,
            size: opened.size,
            _session: close_tx,
            _fd: opened.fd,
        })
    }

    /// Se cortó (el usuario dejó de compartir desde el escritorio, se cerró la ventana…).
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// El texto del portal vuelve a dar la misma ventana; uno raro, ninguna.
    #[test]
    fn the_parent_window_survives_its_text() {
        for text in ["wayland:abc-123", "x11:1a2b3c"] {
            assert_eq!(parent_identifier(text).map(|w| w.to_string()).as_deref(), Some(text));
        }
        for text in ["", "wayland:", "x11:zz", "quartz:1"] {
            assert!(parent_identifier(text).is_none(), "{text}");
        }
    }

    fn grab(token: Option<&str>) -> (Option<String>, Vec<PixelBuffer>, Duration) {
        let frames = Arc::new(Mutex::new(Vec::new()));
        let sink = frames.clone();
        let started = Instant::now();
        let capture = ScreenCapture::start(Kind::Monitor, true, token, 30, None, move |f| sink.lock().unwrap().push(f)).unwrap();
        let opened = started.elapsed();
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until && frames.lock().unwrap().len() < 10 {
            std::thread::sleep(Duration::from_millis(20));
        }
        let token = capture.restore_token.clone();
        drop(capture);
        let frames = std::mem::take(&mut *frames.lock().unwrap());
        (token, frames, opened)
    }

    /// Abre el diálogo del sistema (hay que elegir una pantalla) y luego reabre
    /// sin diálogo con el token (`cargo test -p midulive-platform screencast -- --ignored --nocapture`).
    #[test]
    #[ignore = "abre el diálogo del escritorio y necesita que alguien elija"]
    fn captures_a_screen_and_reopens_without_asking() {
        println!("monitores: {:?}", monitors());
        let (token, frames, waited) = grab(None);
        let first = frames.first().expect("la pantalla no entregó frames");
        println!("1.ª: {} frames de {}x{} (elegida en {waited:?}), token: {}", frames.len(), first.width(), first.height(), token.is_some());
        let (_, again, waited) = grab(token.as_deref());
        println!("2.ª con token: {} frames, abierta en {waited:?}", again.len());
        assert!(!again.is_empty());
    }
}
