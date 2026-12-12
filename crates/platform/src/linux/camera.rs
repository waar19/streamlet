//! Cámaras en Linux y Windows: se capturan con GStreamer.
//!
//! - Lista en Linux: los nodos `/dev/videoN` que capturan vídeo (cada webcam
//!   UVC crea además un nodo de metadatos, que no cuenta). El id es su nombre en
//!   `/dev/v4l/by-id`, que no cambia al reiniciar ni al conectar otra cámara
//!   (`/dev/videoN` sí).
//! - Lista en Windows: las cámaras de Media Foundation (`mfvideosrc`), con su
//!   ruta de dispositivo como id, que tampoco cambia.
//! - Captura: `v4l2src` o `mfvideosrc` en el modo de la cámara que mejor encaja
//!   con el lienzo (alto y fps), decodificado si es MJPEG y convertido a NV12
//!   (BT.709, rango de vídeo), el formato que usa el resto de la app.

use super::cv::PixelBuffer;
use super::gst_util;
use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Camera {
    /// Estable: en Linux, el nombre en `/dev/v4l/by-id` («usb-…-video-index0»),
    /// o «videoN» si no hay; en Windows, la ruta del dispositivo.
    pub id: String,
    /// «Webcam», «Integrated Camera»…
    pub name: String,
    /// `/dev/video0`… (en Windows, la ruta del dispositivo, `\\?\usb#…`).
    pub path: PathBuf,
}

/// Las cámaras conectadas, por orden de nodo.
#[cfg(target_os = "linux")]
pub fn list() -> Vec<Camera> {
    let Ok(entries) = std::fs::read_dir("/sys/class/video4linux") else { return Vec::new() };
    let mut nodes: Vec<(u32, String)> = entries
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            Some((name.strip_prefix("video")?.parse().ok()?, name))
        })
        .collect();
    nodes.sort();
    let stable = stable_ids();
    let mut cameras: Vec<Camera> = nodes
        .into_iter()
        .filter_map(|(_, node)| {
            let path = Path::new("/dev").join(&node);
            let card = query_card(&path)?;
            let id = stable.iter().find(|(_, target)| *target == path).map_or(node, |(id, _)| id.clone());
            Some(Camera { id, name: clean_name(&card), path })
        })
        .collect();
    number_duplicates(&mut cameras);
    cameras
}

/// Las cámaras de Media Foundation, en el orden en que las da el sistema.
#[cfg(windows)]
pub fn list() -> Vec<Camera> {
    if gst_util::init().is_err() {
        return Vec::new();
    }
    let monitor = gst::DeviceMonitor::new();
    let _ = monitor.add_filter(Some("Video/Source"), None);
    let mut cameras: Vec<Camera> = monitor
        .devices()
        .into_iter()
        .filter_map(|device| {
            let props = device.properties()?;
            // Sólo las de Media Foundation: las de DirectShow o KS repiten las mismas.
            if props.get::<String>("device.api").ok().as_deref() != Some("mediafoundation") {
                return None;
            }
            let path = props.get::<String>("device.path").ok()?;
            Some(Camera { id: path.clone(), name: device.display_name().to_string(), path: PathBuf::from(path) })
        })
        .collect();
    number_duplicates(&mut cameras);
    cameras
}

/// Dos cámaras del mismo modelo: que se distingan en la lista.
fn number_duplicates(cameras: &mut [Camera]) {
    for i in 1..cameras.len() {
        let same = cameras[..i].iter().filter(|c| c.name == cameras[i].name || c.name.starts_with(&format!("{} (", cameras[i].name))).count();
        if same > 0 {
            cameras[i].name = format!("{} ({})", cameras[i].name, same + 1);
        }
    }
}

/// La cámara con ese id (o, sin id, la primera).
pub fn find(id: &str) -> Option<Camera> {
    let cameras = list();
    if id.is_empty() {
        return cameras.into_iter().next();
    }
    cameras.into_iter().find(|c| c.id == id || c.path.to_str() == Some(id))
}

/// `/dev/v4l/by-id/<id>` → `/dev/videoN`.
#[cfg(target_os = "linux")]
fn stable_ids() -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir("/dev/v4l/by-id") else { return Vec::new() };
    entries
        .filter_map(|e| {
            let e = e.ok()?;
            Some((e.file_name().into_string().ok()?, std::fs::canonicalize(e.path()).ok()?))
        })
        .collect()
}

/// «Integrated Camera: Integrated C» → «Integrated Camera» (V4L2 corta el nombre a 31 bytes).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn clean_name(card: &str) -> String {
    let name = card.split_once(": ").map_or(card, |(head, _)| head).trim();
    if name.is_empty() { "Cámara".into() } else { name.to_string() }
}

/// `struct v4l2_capability` (linux/videodev2.h).
#[cfg(target_os = "linux")]
#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

/// `_IOR('V', 0, struct v4l2_capability)`.
#[cfg(target_os = "linux")]
const VIDIOC_QUERYCAP: libc::c_ulong = 0x8068_5600;
#[cfg(target_os = "linux")]
const CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
#[cfg(target_os = "linux")]
const CAP_DEVICE_CAPS: u32 = 0x8000_0000;

/// El nombre del dispositivo, si captura vídeo.
#[cfg(target_os = "linux")]
fn query_card(path: &Path) -> Option<String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    // Sin bloquear: una cámara ocupada por otra app no debe colgar la lista.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let mut cap = Capability { driver: [0; 16], card: [0; 32], bus_info: [0; 32], version: 0, capabilities: 0, device_caps: 0, reserved: [0; 3] };
    // SAFETY: descriptor abierto de un nodo V4L2 y estructura con el formato de
    // `v4l2_capability`, que el kernel rellena.
    if unsafe { libc::ioctl(file.as_raw_fd(), VIDIOC_QUERYCAP as _, &mut cap) } != 0 {
        return None;
    }
    let caps = if cap.capabilities & CAP_DEVICE_CAPS != 0 { cap.device_caps } else { cap.capabilities };
    if caps & CAP_VIDEO_CAPTURE == 0 {
        return None;
    }
    let end = cap.card.iter().position(|b| *b == 0).unwrap_or(cap.card.len());
    Some(String::from_utf8_lossy(&cap.card[..end]).into_owned())
}

// ---------- Modos ----------

/// Un modo que da la cámara.
#[derive(Clone, Debug, PartialEq)]
pub struct Mode {
    pub width: i32,
    pub height: i32,
    /// fps máximo del modo, como fracción (30/1, 30000/1001…).
    pub fps: (i32, i32),
    /// Lo entrega comprimido en JPEG (hay que decodificarlo).
    pub mjpeg: bool,
}

impl Mode {
    fn fps_f64(&self) -> f64 {
        self.fps.0 as f64 / self.fps.1.max(1) as f64
    }
}

/// Los modos de la cámara (abre el dispositivo un momento).
pub fn modes(camera: &Camera) -> Result<Vec<Mode>, String> {
    gst_util::init()?;
    let src = source(camera)?;
    src.set_state(gst::State::Ready).map_err(|_| format!("no se pudo abrir {} (¿la usa otra app?)", camera.name))?;
    let caps = src.static_pad("src").map(|pad| pad.query_caps(None));
    let _ = src.set_state(gst::State::Null);
    let caps = caps.ok_or("la cámara no tiene salida de vídeo")?;
    let mut out = Vec::new();
    for s in caps.iter() {
        let mjpeg = match s.name().as_str() {
            "image/jpeg" => true,
            "video/x-raw" => false,
            _ => continue,
        };
        let (Ok(width), Ok(height)) = (s.get::<i32>("width"), s.get::<i32>("height")) else { continue };
        let Some(fps) = s.value("framerate").ok().and_then(max_fraction) else { continue };
        let mode = Mode { width, height, fps, mjpeg };
        if !out.contains(&mode) {
            out.push(mode);
        }
    }
    Ok(out)
}

/// El elemento de GStreamer que abre la cámara.
fn source(camera: &Camera) -> Result<gst::Element, String> {
    #[cfg(target_os = "linux")]
    let src = gst::ElementFactory::make("v4l2src")
        .property("device", camera.path.to_string_lossy().as_ref())
        .build()
        .map_err(|_| "falta el elemento v4l2src: instala gstreamer1.0-plugins-good".to_string());
    #[cfg(windows)]
    let src = gst::ElementFactory::make("mfvideosrc")
        .property("device-path", camera.path.to_string_lossy().as_ref())
        .build()
        .map_err(|_| "falta el elemento mfvideosrc de GStreamer (plugins-bad)".to_string());
    src
}

fn max_fraction(value: &glib::SendValue) -> Option<(i32, i32)> {
    let as_pair = |f: gst::Fraction| (f.numer(), f.denom());
    let ratio = |f: &(i32, i32)| f.0 as f64 / f.1.max(1) as f64;
    if let Ok(f) = value.get::<gst::Fraction>() {
        return Some(as_pair(f));
    }
    if let Ok(list) = value.get::<gst::List>() {
        return list.iter().filter_map(|v| v.get::<gst::Fraction>().ok().map(as_pair)).max_by(|a, b| ratio(a).total_cmp(&ratio(b)));
    }
    if let Ok(range) = value.get::<gst::FractionRange>() {
        return Some(as_pair(range.max()));
    }
    None
}

/// El modo para un lienzo de `height` píxeles de alto a `fps`: el primero que
/// llega a esos fps, con el alto más cercano (mejor de sobra que corto) y, a
/// igualdad, sin comprimir (no hay que decodificar JPEG).
pub fn pick_mode(modes: &[Mode], height: u32, fps: u32) -> Option<Mode> {
    let (height, fps) = (height.max(1) as i32, fps.max(1) as f64);
    let fast_enough = |m: &Mode| m.fps_f64() + 0.5 >= fps;
    let best_fps = modes.iter().map(Mode::fps_f64).fold(0., f64::max);
    modes
        .iter()
        // Si ninguno llega a los fps pedidos, los más rápidos que haya.
        .filter(|m| fast_enough(m) || (m.fps_f64() + 0.5 >= best_fps && !modes.iter().any(fast_enough)))
        .min_by_key(|m| {
            let size = if m.height >= height { (m.height - height) as i64 } else { (height - m.height) as i64 * 4 };
            (size, m.mjpeg, -(m.width as i64))
        })
        .cloned()
}

// ---------- Captura ----------

/// Captura en marcha. Se para (y se apaga la luz de la cámara) al soltarla o con `pause`.
pub struct CameraCapture {
    pipeline: gst::Pipeline,
    failed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    pub mode: Mode,
}

impl CameraCapture {
    /// Abre la cámara para un lienzo de `height` de alto a `fps` y entrega cada
    /// frame (NV12) a `on_frame` desde un hilo de GStreamer.
    pub fn start(
        camera: &Camera,
        height: u32,
        fps: u32,
        on_frame: impl Fn(PixelBuffer) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        gst_util::init()?;
        let modes = modes(camera)?;
        let mode = pick_mode(&modes, height, fps).ok_or("la cámara no ofrece ningún modo de vídeo que se pueda usar")?;
        let rate = if mode.fps_f64() > fps as f64 + 0.5 { gst::Fraction::new(fps as i32, 1) } else { gst::Fraction::new(mode.fps.0, mode.fps.1) };
        let make = |name: &str| gst::ElementFactory::make(name).build().map_err(|_| format!("falta el elemento {name} de GStreamer"));

        let src = source(camera)?;
        let wanted = gst::Caps::builder(if mode.mjpeg { "image/jpeg" } else { "video/x-raw" })
            .field("width", mode.width)
            .field("height", mode.height)
            .field("framerate", rate)
            .build();
        let filter = gst::ElementFactory::make("capsfilter").property("caps", &wanted).build().map_err(|e| e.to_string())?;
        let convert = gst::ElementFactory::make("videoconvert")
            .property("n-threads", 0u32)
            .build()
            .map_err(|_| "falta el elemento videoconvert de GStreamer".to_string())?;
        let sink = gst_util::frame_sink(gst_util::Output::Nv12, None, on_frame);

        let pipeline = gst::Pipeline::new();
        let mut chain: Vec<gst::Element> = vec![src, filter];
        if mode.mjpeg {
            chain.push(make("jpegdec")?);
        }
        chain.push(convert);
        chain.push(sink.clone().upcast());
        pipeline.add_many(&chain).map_err(|e| e.to_string())?;
        gst::Element::link_many(&chain).map_err(|e| format!("no se pudo montar la captura: {e}"))?;

        let failed = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let capture = Self { pipeline, failed: failed.clone(), stop: stop.clone(), mode };
        capture.play()?;
        // Errores del dispositivo (desconectado, ocupado…): la app la reabre.
        gst_util::watch_bus(&capture.pipeline, format!("Cámara «{}»", camera.name), failed, stop);
        log::info!(
            "Cámara «{}» ({}) abierta: {}x{} a {:.0} fps{}",
            camera.name,
            camera.path.display(),
            capture.mode.width,
            capture.mode.height,
            rate.numer() as f64 / rate.denom().max(1) as f64,
            if capture.mode.mjpeg { " (MJPEG)" } else { "" }
        );
        Ok(capture)
    }

    fn play(&self) -> Result<(), String> {
        self.pipeline
            .set_state(gst::State::Playing)
            .map(|_| ())
            .map_err(|_| "no se pudo arrancar la cámara (¿la usa otra app?)".to_string())
    }

    /// Para la captura y libera el dispositivo (se apaga su luz).
    pub fn pause(&self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }

    /// Vuelve a capturar tras `pause`.
    pub fn resume(&self) -> Result<(), String> {
        self.failed.store(false, Ordering::Relaxed);
        self.play()
    }

    /// Falló o dejó de entregar vídeo (desconectada, ocupada…).
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

impl Drop for CameraCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Espera a que la cámara entregue `count` frames (para pruebas y diagnósticos).
pub fn grab(camera: &Camera, height: u32, fps: u32, count: usize, timeout: Duration) -> Result<(Mode, Vec<PixelBuffer>), String> {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let sink = frames.clone();
    let capture = CameraCapture::start(camera, height, fps, move |frame| {
        if let Ok(mut frames) = sink.lock() {
            frames.push(frame);
        }
    })?;
    let started = std::time::Instant::now();
    while started.elapsed() < timeout {
        if frames.lock().map_or(0, |f| f.len()) >= count || capture.failed() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mode = capture.mode.clone();
    drop(capture);
    let frames = std::mem::take(&mut *frames.lock().map_err(|_| "cerrojo envenenado")?);
    if frames.is_empty() {
        return Err("la cámara no entregó ningún frame".into());
    }
    Ok((mode, frames))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: i32, height: i32, fps: i32, mjpeg: bool) -> Mode {
        Mode { width, height, fps: (fps, 1), mjpeg }
    }

    #[test]
    fn cleans_v4l2_card_names() {
        assert_eq!(clean_name("Integrated Camera: Integrated C"), "Integrated Camera");
        assert_eq!(clean_name("Webcam: Webcam"), "Webcam");
        assert_eq!(clean_name("HD Pro Webcam C920"), "HD Pro Webcam C920");
        assert_eq!(clean_name(""), "Cámara");
    }

    #[test]
    fn picks_the_mode_that_fits_the_canvas() {
        // Webcam típica: YUY2 a 1080p sólo a 5 fps; MJPEG a 30.
        let modes = [
            mode(640, 480, 30, false),
            mode(1920, 1080, 5, false),
            mode(1280, 720, 10, false),
            mode(1920, 1080, 30, true),
            mode(1280, 720, 30, true),
            mode(3840, 2160, 30, true),
        ];
        assert_eq!(pick_mode(&modes, 1080, 30), Some(mode(1920, 1080, 30, true)));
        assert_eq!(pick_mode(&modes, 720, 30), Some(mode(1280, 720, 30, true)));
        assert_eq!(pick_mode(&modes, 480, 30), Some(mode(640, 480, 30, false)));
        // A 60 fps no llega ninguno: los más rápidos (30), al alto pedido.
        assert_eq!(pick_mode(&modes, 1080, 60), Some(mode(1920, 1080, 30, true)));
        // Mejor de sobra que corto.
        assert_eq!(pick_mode(&modes, 1440, 30), Some(mode(3840, 2160, 30, true)));
        assert_eq!(pick_mode(&[], 1080, 30), None);
    }

    /// Abre cada cámara y captura unos frames
    /// (`cargo test -p midulive-platform camera -- --ignored --nocapture`).
    #[test]
    #[ignore = "necesita una cámara"]
    fn captures_from_every_camera() {
        let cameras = list();
        assert!(!cameras.is_empty(), "ninguna cámara");
        for camera in &cameras {
            println!("{camera:?}: {} modos", modes(camera).unwrap().len());
            let (mode, frames) = grab(camera, 1080, 30, 30, Duration::from_secs(10)).unwrap();
            let first = &frames[0];
            assert_eq!((first.width() as i32, first.height() as i32), (mode.width, mode.height));
            let lock = first.lock_read().unwrap();
            let luma = lock.plane(0).unwrap();
            let mean = luma.data.iter().map(|v| *v as u64).sum::<u64>() / luma.data.len() as u64;
            println!("  {mode:?}: {} frames, luma media {mean}", frames.len());
        }
    }
}
