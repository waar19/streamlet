//! Micrófono y audio del sistema con GStreamer: sobre PipeWire en Linux y sobre
//! WASAPI en Windows.
//!
//! - Micrófonos: en Linux, los nodos `Audio/Source` de PipeWire, con su
//!   `node.name` de id; en Windows, las entradas de WASAPI, con el id del
//!   dispositivo. Ninguno cambia entre reinicios. Sin id se usa el
//!   predeterminado del sistema, y la captura lo sigue si cambia.
//! - Audio del sistema: lo que suena en la salida predeterminada (su monitor en
//!   PipeWire, la captura en *loopback* en WASAPI).
//!
//! Las muestras llegan en f32 estéreo intercalado a 48 kHz, lo que usa el mezclador.

use super::gst_util;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};

pub const SAMPLE_RATE: i32 = 48_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Microphone {
    /// `node.name` de PipeWire; en Windows, el id del dispositivo de WASAPI.
    pub id: String,
    pub name: String,
    /// El predeterminado del sistema.
    pub default: bool,
}

/// Un único monitor de dispositivos para toda la app: arranca una vez y sigue
/// las conexiones solo. Crear y parar monitores a la vez desde varios hilos
/// tira el hilo interno del monitor de GStreamer.
fn device_monitor() -> Option<&'static Mutex<gst::DeviceMonitor>> {
    static MONITOR: OnceLock<Option<Mutex<gst::DeviceMonitor>>> = OnceLock::new();
    MONITOR
        .get_or_init(|| {
            gst_util::init().ok()?;
            let monitor = gst::DeviceMonitor::new();
            monitor.add_filter(Some("Audio/Source"), None);
            monitor.start().ok()?;
            wait_until_started(&monitor);
            Some(Mutex::new(monitor))
        })
        .as_ref()
}

/// Los micrófonos conectados.
/// Desde GStreamer 1.28 `start` arranca los proveedores en otro hilo y vuelve
/// enseguida. Pedir la lista antes de que terminen hace que el proveedor de
/// PipeWire ejecute su `probe` a la vez que su `start`: comparten estado, el
/// gancho de la metadata «default» queda corrupto y el siguiente cambio de
/// metadata (p. ej. al abrir el audio del sistema) tira el hilo de PipeWire.
/// Cada proveedor es único por fábrica, así que se pregunta a ese.
fn wait_until_started(monitor: &gst::DeviceMonitor) {
    let providers: Vec<gst::DeviceProvider> =
        monitor.providers().iter().filter_map(|name| gst::DeviceProviderFactory::by_name(name)).collect();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !providers.iter().all(|p| p.is_started()) {
        if std::time::Instant::now() >= until {
            let pending: Vec<_> = providers.iter().filter(|p| !p.is_started()).map(|p| p.name()).collect();
            log::warn!("Los proveedores de dispositivos {pending:?} no terminaron de arrancar");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
pub fn microphones() -> Vec<Microphone> {
    let Some(monitor) = device_monitor() else { return Vec::new() };
    let Ok(monitor) = monitor.lock() else { return Vec::new() };
    let devices = monitor.devices();
    drop(monitor);
    devices
        .iter()
        .filter_map(|device| {
            let props = device.properties()?;
            let id = props.get::<String>("node.name").ok()?;
            // Sólo entradas: los monitores de las salidas (que también aparecen
            // como fuentes) son el audio del sistema. Tampoco el falso de PipeWire.
            let input = props.get::<String>("media.class").is_ok_and(|c| c == "Audio/Source");
            if !input || id.starts_with("dummy_source") || id.ends_with(".monitor") {
                return None;
            }
            let default = props.get::<bool>("is-default").unwrap_or(false);
            Some(Microphone { id, name: device.display_name().to_string(), default })
        })
        .fold(Vec::<Microphone>::new(), |mut out, mic| {
            // PipeWire y PulseAudio anuncian el mismo dispositivo: uno por id.
            match out.iter_mut().find(|m| m.id == mic.id) {
                Some(seen) => seen.default |= mic.default,
                None => out.push(mic),
            }
            out
        })
}

/// Las entradas de WASAPI (sin las capturas en *loopback* de las salidas).
#[cfg(windows)]
pub fn microphones() -> Vec<Microphone> {
    let Some(monitor) = device_monitor() else { return Vec::new() };
    let Ok(monitor) = monitor.lock() else { return Vec::new() };
    let devices = monitor.devices();
    drop(monitor);
    devices
        .iter()
        .filter_map(|device| {
            let props = device.properties()?;
            if props.get::<String>("device.api").ok().as_deref() != Some("wasapi2")
                || props.get::<bool>("wasapi2.device.loopback").unwrap_or(false)
            {
                return None;
            }
            let id = props.get::<String>("device.id").ok()?;
            let default = props.get::<bool>("device.default").unwrap_or(false);
            Some(Microphone { id, name: device.display_name().to_string(), default })
        })
        .collect()
}

/// Captura de audio en marcha; se para al soltarla.
pub struct AudioCapture {
    pipeline: gst::Pipeline,
    failed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

static CLIENT_NAME: OnceLock<&'static str> = OnceLock::new();

/// Nombre con el que la app aparece en PipeWire (y en los ajustes de sonido).
/// La app lo fija al arrancar, con el de su marca.
pub fn set_client_name(name: &'static str) {
    let _ = CLIENT_NAME.set(name);
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn client_name() -> &'static str {
    CLIENT_NAME.get().copied().unwrap_or("Midulive")
}

impl AudioCapture {
    /// Abre el micrófono `id` (o el predeterminado) y entrega bloques de
    /// muestras (f32 estéreo intercalado, 48 kHz) a `on_samples`.
    #[cfg(target_os = "linux")]
    pub fn microphone(id: Option<&str>, on_samples: impl Fn(&[f32]) + Send + Sync + 'static) -> Result<Self, String> {
        gst_util::init()?;
        let mut src = gst::ElementFactory::make("pipewiresrc").property("client-name", client_name());
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            src = src.property("target-object", id);
        }
        let src = src.build().map_err(|_| "falta el elemento pipewiresrc: instala gstreamer1.0-pipewire".to_string())?;
        // Sin `stream.capture.sink` es una captura normal; que PipeWire la trate como micro.
        Self::start(src, "Micrófono", on_samples)
    }

    /// Lo que suena en la salida predeterminada.
    #[cfg(target_os = "linux")]
    pub fn system(on_samples: impl Fn(&[f32]) + Send + Sync + 'static) -> Result<Self, String> {
        gst_util::init()?;
        let src = gst::ElementFactory::make("pulsesrc")
            .property("device", "@DEFAULT_MONITOR@")
            .property("client-name", client_name())
            .build()
            .map_err(|_| "falta el elemento pulsesrc: instala gstreamer1.0-plugins-good".to_string())?;
        Self::start(src, "Audio del sistema", on_samples)
    }

    /// Abre el micrófono `id` (o el predeterminado) y entrega bloques de
    /// muestras (f32 estéreo intercalado, 48 kHz) a `on_samples`.
    #[cfg(windows)]
    pub fn microphone(id: Option<&str>, on_samples: impl Fn(&[f32]) + Send + Sync + 'static) -> Result<Self, String> {
        gst_util::init()?;
        let mut src = gst::ElementFactory::make("wasapi2src").property("low-latency", true);
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            src = src.property("device", id);
        }
        let src = src.build().map_err(|_| "falta el elemento wasapi2src de GStreamer (plugins-bad)".to_string())?;
        Self::start(src, "Micrófono", on_samples)
    }

    /// Lo que suena en la salida predeterminada (captura en *loopback*).
    #[cfg(windows)]
    pub fn system(on_samples: impl Fn(&[f32]) + Send + Sync + 'static) -> Result<Self, String> {
        gst_util::init()?;
        let src = gst::ElementFactory::make("wasapi2src")
            .property("loopback", true)
            .property("low-latency", true)
            .build()
            .map_err(|_| "falta el elemento wasapi2src de GStreamer (plugins-bad)".to_string())?;
        Self::start(src, "Audio del sistema", on_samples)
    }

    fn start(src: gst::Element, what: &str, on_samples: impl Fn(&[f32]) + Send + Sync + 'static) -> Result<Self, String> {
        let make = |name: &str| gst::ElementFactory::make(name).build().map_err(|_| format!("falta el elemento {name} de GStreamer"));
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "F32LE")
            .field("rate", SAMPLE_RATE)
            .field("channels", 2)
            .field("layout", "interleaved")
            .build();
        let sink = gst_app::AppSink::builder().caps(&caps).max_buffers(16).drop(false).sync(false).build();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let Some(buffer) = sample.buffer() else { return Ok(gst::FlowSuccess::Ok) };
                    let Ok(map) = buffer.map_readable() else { return Ok(gst::FlowSuccess::Ok) };
                    let samples: Vec<f32> = map.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
                    on_samples(&samples);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let chain = [src, make("audioconvert")?, make("audioresample")?, sink.upcast()];
        let pipeline = gst::Pipeline::new();
        pipeline.add_many(&chain).map_err(|e| e.to_string())?;
        gst::Element::link_many(&chain).map_err(|e| format!("no se pudo montar la captura de audio: {e}"))?;
        pipeline.set_state(gst::State::Playing).map_err(|_| format!("{what}: no se pudo abrir"))?;
        let failed = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        gst_util::watch_bus(&pipeline, what.to_string(), failed.clone(), stop.clone());
        log::info!("{what} abierto");
        Ok(Self { pipeline, failed, stop })
    }

    /// Se cortó (el dispositivo desapareció…).
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    /// Graba un segundo del micrófono predeterminado y del audio del sistema
    /// (`cargo test -p midulive-platform audio_capture -- --ignored --nocapture`).
    /// GStreamer 1.28 arranca los proveedores en otro hilo: justo después de
    /// `start` todavía no están listos (y pedir la lista haría un `probe` a la
    /// vez). `device_monitor` espera a que lo estén.
    #[test]
    #[ignore = "necesita PipeWire"]
    fn lists_only_after_the_providers_start() {
        gst_util::init().unwrap();
        let raw = gst::DeviceMonitor::new();
        raw.add_filter(Some("Video/Source"), None);
        raw.start().unwrap();
        let names = raw.providers();
        let right_after: Vec<bool> =
            names.iter().filter_map(|n| gst::DeviceProviderFactory::by_name(n)).map(|p| p.is_started()).collect();
        println!("proveedores {names:?}, arrancados justo después de start: {right_after:?}");
        raw.stop();
        let monitor = device_monitor().expect("monitor de audio").lock().unwrap();
        for name in monitor.providers() {
            let provider = gst::DeviceProviderFactory::by_name(&name).unwrap();
            assert!(provider.is_started(), "{name} sin arrancar al listar");
        }
    }

    /// Con el micrófono abierto, abrir y cerrar el audio del sistema muchas
    /// veces mientras otro hilo lista los micrófonos (como la app al activar
    /// «Audio del sistema»). `cargo test -p midulive-platform toggling_system_audio -- --ignored --nocapture`.
    #[test]
    #[ignore = "necesita PipeWire y un micrófono"]
    fn toggling_system_audio_with_the_mic_open() {
        let mic = AudioCapture::microphone(None, |_| {}).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let lister = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut n = 0;
                while !stop.load(Ordering::Relaxed) {
                    n += microphones().len().min(1);
                    std::thread::sleep(Duration::from_millis(5));
                }
                n
            })
        };
        for i in 0..40 {
            let system = AudioCapture::system(|_| {}).unwrap();
            std::thread::sleep(Duration::from_millis(150 + (i % 4) * 50));
            // Como la app: se suelta en otro hilo.
            std::thread::spawn(move || drop(system)).join().unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        println!("listados: {}", lister.join().unwrap());
        assert!(!mic.failed());
    }

    #[test]
    #[ignore = "necesita PipeWire y un micrófono"]
    fn captures_microphone_and_system_audio() {
        println!("micrófonos: {:#?}", microphones());
        for system in [false, true] {
            let got = Arc::new(Mutex::new((0usize, 0f32)));
            let sink = got.clone();
            let push = move |s: &[f32]| {
                let mut g = sink.lock().unwrap();
                g.0 += s.len() / 2;
                g.1 = s.iter().fold(g.1, |m, v| m.max(v.abs()));
            };
            let capture = if system { AudioCapture::system(push) } else { AudioCapture::microphone(None, push) }.unwrap();
            std::thread::sleep(Duration::from_secs(1));
            drop(capture);
            let (frames, peak) = *got.lock().unwrap();
            println!("{}: {frames} muestras en 1 s, pico {peak:.3}", if system { "sistema" } else { "micrófono" });
            assert!(frames > 30_000, "llegaron {frames} muestras");
        }
    }
}
