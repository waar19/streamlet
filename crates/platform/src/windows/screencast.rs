//! Captura de pantallas y ventanas en Windows con `d3d11screencapturesrc` de
//! GStreamer.
//!
//! A diferencia de Wayland, Windows deja listar las pantallas
//! (`EnumDisplayMonitors`) y las ventanas (`EnumWindows`), como macOS: la app
//! las muestra en su propia lista y abre la que se elige, sin diálogo del
//! sistema. Una pantalla se captura con Desktop Duplication y una ventana con
//! Windows Graphics Capture (Windows 10 1903 o posterior), que la captura
//! aunque otra ventana la tape.
//!
//! `start` (la API de Linux, con diálogo) sigue existiendo: abre la pantalla
//! principal.

use super::cv::PixelBuffer;
use super::gst_util;
use gstreamer as gst;
use gstreamer::prelude::*;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows_sys::core::BOOL;

/// Qué se comparte (la API con diálogo de Linux).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Monitor,
    Window,
}

/// Qué capturar, elegido en la lista de la app.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Target {
    /// Por su nombre de dispositivo (`\\.\DISPLAY1`), que no cambia al
    /// reiniciar; su `HMONITOR` sí.
    Monitor(String),
    /// Por su `HWND` (en Windows de 64 bits cabe en 32 bits).
    Window(u32),
}

/// Una pantalla conectada.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// `\\.\DISPLAY1`…
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    handle: usize,
}

/// Las pantallas, la principal primero.
pub fn monitor_list() -> Vec<Monitor> {
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        // SAFETY: `out` es el `&mut Vec<Monitor>` que pasa `monitor_list`, vivo durante la enumeración.
        let out = unsafe { &mut *(out as *mut Vec<Monitor>) };
        // SAFETY: estructura de enteros; se inicializa a cero y se indica su tamaño.
        let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: monitor que da el sistema y estructura extendida con su tamaño en `cbSize`.
        if unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) } != 0 {
            let r = info.monitorInfo.rcMonitor;
            out.push(Monitor {
                name: wide_to_string(&info.szDevice),
                width: (r.right - r.left).max(0) as u32,
                height: (r.bottom - r.top).max(0) as u32,
                primary: info.monitorInfo.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
                handle: monitor as usize,
            });
        }
        1
    }
    let mut out: Vec<Monitor> = Vec::new();
    // SAFETY: sin HDC ni recorte se enumeran todas; `each` sólo usa `out` durante la llamada.
    unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(each), &raw mut out as LPARAM) };
    out.sort_by_key(|m| (!m.primary, m.name.clone()));
    out
}

/// Pantallas: nombre de dispositivo y resolución, la principal primero.
pub fn monitors() -> Vec<(String, u32, u32)> {
    monitor_list().into_iter().map(|m| (m.name, m.width, m.height)).collect()
}

/// Una ventana que se puede capturar.
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub id: u32,
    pub title: String,
    /// El ejecutable, sin «.exe» («chrome», «Code»…).
    pub app: String,
    /// El proceso de la ventana.
    pub pid: u32,
    pub width: u32,
    pub height: u32,
}

/// Las ventanas de primer nivel visibles con título, en orden de apilado (la de
/// delante primero). Fuera las de este proceso, las herramientas flotantes, las
/// minimizadas y las «ocultas» de las apps modernas (cloaked).
pub fn windows() -> Vec<Window> {
    unsafe extern "system" fn each(hwnd: HWND, out: LPARAM) -> BOOL {
        // SAFETY: `out` es el `&mut Vec<Window>` que pasa `windows`, vivo durante la enumeración.
        let out = unsafe { &mut *(out as *mut Vec<Window>) };
        if let Some(window) = describe(hwnd) {
            out.push(window);
        }
        1
    }
    let mut out: Vec<Window> = Vec::new();
    // SAFETY: `each` sólo usa `out` durante la llamada.
    unsafe { EnumWindows(Some(each), &raw mut out as LPARAM) };
    out
}

fn describe(hwnd: HWND) -> Option<Window> {
    // SAFETY (todo el bloque): `hwnd` es una ventana que acaba de dar `EnumWindows`;
    // si se cierra entretanto, estas funciones fallan sin más.
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 || !GetWindow(hwnd, GW_OWNER).is_null() {
            return None;
        }
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0 {
            return None;
        }
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, (&raw mut cloaked).cast(), size_of::<u32>() as u32) == 0 && cloaked != 0 {
            return None;
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let mut title = vec![0u16; len as usize + 1];
        let got = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
        let title = String::from_utf16_lossy(&title[..got.max(0) as usize]);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == std::process::id() {
            return None;
        }
        let mut rect: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut rect);
        let (width, height) = ((rect.right - rect.left).max(0) as u32, (rect.bottom - rect.top).max(0) as u32);
        if width < 2 || height < 2 {
            return None;
        }
        Some(Window { id: hwnd as usize as u32, title, app: process_name(pid).unwrap_or_default(), pid, width, height })
    }
}

/// El nombre del ejecutable del proceso `pid`, sin ruta ni «.exe».
fn process_name(pid: u32) -> Option<String> {
    // SAFETY: abre el proceso sólo para consultar su nombre; el handle se cierra abajo.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: handle abierto arriba; búfer y su capacidad en caracteres.
    let ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) } != 0;
    // SAFETY: handle abierto arriba, que no se vuelve a usar.
    unsafe { CloseHandle(process) };
    if !ok {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    let file = path.rsplit(['\\', '/']).next()?;
    Some(file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file).to_string())
}

fn wide_to_string(wide: &[u16]) -> String {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

/// Captura en marcha. Se para al soltarla.
pub struct ScreenCapture {
    pipeline: gst::Pipeline,
    failed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    /// En Windows no hay token: siempre `None`.
    pub restore_token: Option<String>,
    /// Tamaño de lo capturado al abrir.
    pub size: Option<(i32, i32)>,
}

impl ScreenCapture {
    /// La API de Linux: sin diálogo en Windows, abre la pantalla principal.
    pub fn start(
        kind: Kind,
        cursor: bool,
        _restore_token: Option<&str>,
        fps: u32,
        on_frame: impl Fn(PixelBuffer) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        if kind == Kind::Window {
            return Err("elige la ventana en la lista de la app".into());
        }
        let primary = monitor_list().into_iter().next().ok_or("no hay ninguna pantalla")?;
        Self::open(Target::Monitor(primary.name), cursor, fps, None, on_frame)
    }

    /// Captura `target` y entrega sus frames, como mucho a `fps`, a `on_frame`.
    pub fn open(
        target: Target,
        cursor: bool,
        fps: u32,
        active: Option<Activity>,
        on_frame: impl Fn(PixelBuffer) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        gst_util::init()?;
        let src = gst::ElementFactory::make("d3d11screencapturesrc")
            .build()
            .map_err(|_| "falta el elemento d3d11screencapturesrc de GStreamer (plugins-bad)".to_string())?;
        src.set_property("show-cursor", cursor);
        let (what, size) = match &target {
            Target::Monitor(name) => {
                let monitor = monitor_list().into_iter().find(|m| &m.name == name).ok_or_else(|| format!("la pantalla {name} no está conectada"))?;
                src.set_property("monitor-handle", monitor.handle as u64);
                (format!("Captura de pantalla {name}"), Some((monitor.width as i32, monitor.height as i32)))
            }
            Target::Window(id) => {
                if src.find_property("window-handle").is_none() {
                    return Err("este GStreamer no captura ventanas (hace falta la 1.24 o posterior)".into());
                }
                let window = windows().into_iter().find(|w| w.id == *id).ok_or("la ventana ya no existe")?;
                // Windows Graphics Capture: la ventana aunque esté tapada, sin el borde amarillo.
                src.set_property_from_str("capture-api", "wgc");
                src.set_property("window-handle", u64::from(*id));
                if src.find_property("show-border").is_some() {
                    src.set_property("show-border", false);
                }
                (format!("Captura de ventana «{}»", window.title), Some((window.width as i32, window.height as i32)))
            }
        };
        let make = |name: &str| gst::ElementFactory::make(name).build().map_err(|_| format!("falta el elemento {name} de GStreamer"));
        // Un máximo en videorate deja que la fuente negocie 30/1 incluso
        // con el perfil a 60. Fijar el ritmo en la propia fuente D3D11.
        let rate = make("capsfilter")?;
        rate.set_property("caps", capture_caps(fps));
        let requested = fps;
        src.static_pad("src").ok_or("captura sin salida")?
            .add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                if let Some(event) = info.event()
                    && let gst::EventView::Caps(caps) = event.view()
                    && let Some(actual) = caps.caps().structure(0)
                        .and_then(|s| s.get::<gst::Fraction>("framerate").ok())
                {
                    log::info!("Captura común D3D11: perfil={requested} negociado={actual}");
                }
                gst::PadProbeReturn::Ok
            });
        let convert = gst::ElementFactory::make("videoconvert")
            .property("n-threads", 0u32)
            .build()
            .map_err(|_| "falta el elemento videoconvert de GStreamer".to_string())?;
        let download = make("d3d11download")?;
        if let Some(active) = active {
            let pad = download.static_pad("sink").ok_or("d3d11download no tiene entrada")?;
            limit_unseen_frames(&pad, active)?;
        }
        let sink = gst_util::frame_sink(gst_util::Output::Bgra, None, on_frame);
        let chain = [src, rate, download, make("queue")?, convert, sink.upcast()];
        let pipeline = gst::Pipeline::new();
        pipeline.add_many(&chain).map_err(|e| e.to_string())?;
        gst::Element::link_many(&chain).map_err(|e| format!("no se pudo montar la captura: {e}"))?;
        pipeline.set_state(gst::State::Playing).map_err(|_| format!("{what}: no se pudo abrir"))?;

        let failed = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        gst_util::watch_bus(&pipeline, what.clone(), failed.clone(), stop.clone());
        log::info!("{what} abierta ({size:?})");
        Ok(Self { pipeline, failed, stop, restore_token: None, size })
    }

    /// Se cortó (se cerró la ventana, cambió la resolución, se bloqueó la sesión…).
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

pub struct Activity {
    pub shown: Arc<AtomicBool>,
    pub background_only: Arc<AtomicBool>,
}

fn capture_caps(fps: u32) -> gst::Caps {
    gst::Caps::builder("video/x-raw")
        .features(["memory:D3D11Memory"])
        .field("framerate", gst::Fraction::new(fps.clamp(1, i32::MAX as u32) as i32, 1))
        .build()
}

/// Sin salida activa, una vista de juego en segundo plano sólo necesita
/// cinco descargas por segundo. Una fuente oculta conserva una por segundo.
fn limit_unseen_frames(pad: &gst::Pad, active: Activity) -> Result<(), String> {
    let last = Mutex::new(None);
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        let shown = active.shown.load(Ordering::Relaxed);
        if shown && !active.background_only.load(Ordering::Relaxed) {
            return gst::PadProbeReturn::Ok;
        }
        let Ok(mut last) = last.lock() else { return gst::PadProbeReturn::Ok };
        let now = Instant::now();
        let due = if shown {
            last.is_none_or(|prev| now.saturating_duration_since(prev) >= std::time::Duration::from_millis(195))
        } else {
            gst_util::idle_passes(false, *last, now)
        };
        if due {
            *last = Some(now);
            gst::PadProbeReturn::Ok
        } else {
            gst::PadProbeReturn::Drop
        }
    }).map(|_| ()).ok_or_else(|| "no se pudo limitar la captura oculta".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    #[test]
    fn windows_capture_requests_exact_profile_before_download() {
        gst_util::init().unwrap();
        for fps in [24, 30, 50, 60] {
            let caps = capture_caps(fps);
            assert!(caps.features(0).unwrap().contains("memory:D3D11Memory"));
            assert_eq!(caps.structure(0).unwrap().get::<gst::Fraction>("framerate").unwrap(),
                gst::Fraction::new(fps as i32, 1));
        }
    }

    #[test]
    fn windows_capture_resumes_immediately_after_being_hidden() {
        gst_util::init().unwrap();
        let pipeline = gst::parse::launch("videotestsrc is-live=true ! video/x-raw,framerate=30/1 ! identity name=gate ! fakesink")
            .unwrap().downcast::<gst::Pipeline>().unwrap();
        let active = Arc::new(AtomicBool::new(false));
        let gate = pipeline.by_name("gate").unwrap();
        let background_only = Arc::new(AtomicBool::new(false));
        limit_unseen_frames(&gate.static_pad("sink").unwrap(), Activity {
            shown: active.clone(), background_only: background_only.clone()
        }).unwrap();
        let passed = Arc::new(AtomicUsize::new(0));
        let seen = passed.clone();
        gate.static_pad("src").unwrap().add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            seen.fetch_add(1, Ordering::Relaxed);
            gst::PadProbeReturn::Ok
        });
        pipeline.set_state(gst::State::Playing).unwrap();
        let started = Instant::now();
        while passed.load(Ordering::Relaxed) == 0 && started.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(400));
        let hidden = passed.load(Ordering::Relaxed);
        background_only.store(true, Ordering::Relaxed);
        active.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(500));
        let limited = passed.load(Ordering::Relaxed) - hidden;
        background_only.store(false, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(400));
        let visible = passed.load(Ordering::Relaxed) - hidden - limited;
        pipeline.set_state(gst::State::Null).unwrap();
        assert_eq!(hidden, 1);
        assert!((1..=3).contains(&limited), "llegaron {limited} imágenes en segundo plano");
        assert!(visible >= 6, "llegaron {visible} imágenes al reanudar");
    }

    #[test]
    #[ignore = "requiere Direct3D11 en un equipo Windows"]
    fn windows_capture_drops_surplus_d3d11_frames_before_downloading() {
        gst_util::init().unwrap();
        let run = |before_download: bool| {
            let src = "videotestsrc num-buffers=120 ! video/x-raw,format=BGRA,width=1920,height=1080,framerate=120/1 ! d3d11upload ! video/x-raw(memory:D3D11Memory)";
            let rate = "videorate name=rate drop-only=true max-rate=30";
            let download = "d3d11download name=download ! video/x-raw,format=BGRA";
            let filters = if before_download { format!("{rate} ! {download}") } else { format!("{download} ! {rate}") };
            let pipeline = gst::parse::launch(&format!("{src} ! {filters} ! fakesink"))
                .unwrap().downcast::<gst::Pipeline>().unwrap();
            let downloaded = Arc::new(AtomicUsize::new(0));
            let seen = downloaded.clone();
            let gpu_memory = Arc::new(AtomicBool::new(true));
            let in_gpu = gpu_memory.clone();
            pipeline.by_name("download").unwrap().static_pad("sink").unwrap().add_probe(gst::PadProbeType::BUFFER, move |pad, _| {
                if !pad.current_caps().and_then(|caps| {
                    caps.features(0).map(|f| f.contains("memory:D3D11Memory"))
                }).unwrap_or(false) {
                    in_gpu.store(false, Ordering::Relaxed);
                }
                seen.fetch_add(1, Ordering::Relaxed);
                gst::PadProbeReturn::Ok
            });
            pipeline.set_state(gst::State::Playing).unwrap();
            let message = pipeline.bus().unwrap().timed_pop_filtered(
                gst::ClockTime::from_seconds(15), &[gst::MessageType::Eos, gst::MessageType::Error],
            );
            let out = pipeline.by_name("rate").unwrap().property::<u64>("out");
            pipeline.set_state(gst::State::Null).unwrap();
            assert!(matches!(message.as_ref().map(|m| m.view()), Some(gst::MessageView::Eos(_))), "{message:?}");
            assert!(gpu_memory.load(Ordering::Relaxed), "la entrada de d3d11download debe seguir en la GPU");
            (downloaded.load(Ordering::Relaxed), out)
        };
        let (old_downloads, old_output) = run(false);
        let (new_downloads, new_output) = run(true);
        println!("descargas {old_downloads} → {new_downloads}; salida {old_output} → {new_output}");
        assert_eq!(old_downloads, 120);
        assert_eq!(old_output, new_output);
        assert_eq!(new_downloads as u64, new_output);
        assert!(new_downloads <= 31);
    }
}
