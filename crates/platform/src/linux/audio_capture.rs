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
use std::time::Duration;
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

/// Una aplicación que reproduce audio, para capturarla aparte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppStream {
    /// Linux: el `object.serial` del flujo de PipeWire (una app puede tener
    /// varios: uno por pestaña o reproductor). Windows: el proceso de la app.
    pub id: u32,
    /// La app, para reconocerla al volver a abrirse («firefox», «chrome»…).
    pub app: String,
    /// Su nombre para mostrar («Firefox», «Google Chrome»…).
    pub name: String,
}

/// Los flujos de audio que reproducen ahora las aplicaciones (salvo esta).
/// Una app aparece en cuanto empieza a sonar.
#[cfg(target_os = "linux")]
pub fn app_streams() -> Vec<AppStream> {
    let output = std::process::Command::new("pw-dump").stderr(std::process::Stdio::null()).output();
    let json = match output {
        Ok(out) if out.status.success() => out.stdout,
        Ok(_) => return Vec::new(),
        Err(e) => {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| log::warn!("No se pudo listar el audio de las apps (pw-dump: {e}): instala pipewire-bin"));
            return Vec::new();
        }
    };
    parse_pw_dump(&json, std::process::id(), browser_profile)
}

/// La carpeta de datos de un navegador abierto con otro perfil
/// (`--user-data-dir`, Chrome y los basados en Chromium). El audio sale de un
/// proceso hijo (`--type=utility`): se sube hasta el navegador, que es quien
/// lleva la carpeta. Sin ella, el perfil de siempre (`None`).
#[cfg(target_os = "linux")]
fn browser_profile(pid: u32) -> Option<String> {
    let mut pid = pid;
    for _ in 0..4 {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let args: Vec<String> = raw.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        if let Some(dir) = user_data_dir(&args) {
            return Some(dir);
        }
        // El navegador mismo (sin `--type=`) y sin carpeta: el perfil de siempre.
        if !args.iter().any(|a| a.starts_with("--type=")) {
            return None;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // «pid (nombre) estado ppid …»: el nombre puede llevar espacios.
        pid = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()?;
    }
    None
}

/// El nombre de la carpeta de `--user-data-dir` (sólo el último tramo: es lo
/// que se muestra en el mezclador).
#[cfg(target_os = "linux")]
fn user_data_dir(args: &[String]) -> Option<String> {
    let value = args.iter().enumerate().find_map(|(i, arg)| match arg.strip_prefix("--user-data-dir") {
        Some(rest) if rest.starts_with('=') => Some(rest[1..].to_string()),
        Some("") => args.get(i + 1).cloned(),
        _ => None,
    })?;
    std::path::Path::new(value.trim_end_matches('/')).file_name()?.to_str().map(str::to_string).filter(|n| !n.is_empty())
}

/// Los flujos de salida de audio de `pw-dump` (sin los del proceso `own_pid`).
#[cfg(target_os = "linux")]
fn parse_pw_dump(json: &[u8], own_pid: u32, profile: impl Fn(u32) -> Option<String>) -> Vec<AppStream> {
    let Ok(serde_json::Value::Array(objects)) = serde_json::from_slice::<serde_json::Value>(json) else { return Vec::new() };
    let props = |object: &serde_json::Value| object.get("info")?.get("props")?.as_object().cloned();
    // Los flujos de ALSA (Chrome, por ejemplo) no dicen su ejecutable; su cliente sí.
    let clients: std::collections::HashMap<u64, serde_json::Map<String, serde_json::Value>> = objects
        .iter()
        .filter(|o| o.get("type").and_then(|t| t.as_str()) == Some("PipeWire:Interface:Client"))
        .filter_map(|o| Some((o.get("id")?.as_u64()?, props(o)?)))
        .collect();
    let mut streams: Vec<AppStream> = objects
        .iter()
        .filter_map(|object| {
            let props = props(object)?;
            let client = props.get("client.id").and_then(|v| v.as_u64()).and_then(|id| clients.get(&id));
            let value = |key: &str| props.get(key).or_else(|| client?.get(key));
            let text = |key: &str| value(key).and_then(|v| v.as_str()).map(str::to_string).filter(|s| !s.is_empty());
            let number = |key: &str| value(key).and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()));
            if props.get("media.class").and_then(|v| v.as_str()) != Some("Stream/Output/Audio") {
                return None;
            }
            if number("application.process.id") == Some(u64::from(own_pid)) {
                return None;
            }
            let binary = text("application.process.binary");
            let name = match text("application.name") {
                // «PipeWire ALSA [chrome]»: el nombre de verdad va entre corchetes.
                Some(name) if name.starts_with("PipeWire ALSA [") && name.ends_with(']') => {
                    capitalized(&name["PipeWire ALSA [".len()..name.len() - 1])
                }
                Some(name) => name,
                None => capitalized(binary.as_deref().or(text("node.name").as_deref())?),
            };
            let app = binary.unwrap_or_else(|| name.clone()).to_lowercase();
            // Otro perfil del navegador, otro canal: «chrome@directo», «Google Chrome (directo)».
            let profile = number("application.process.id").and_then(|pid| u32::try_from(pid).ok()).and_then(&profile);
            let (app, name) = match profile {
                Some(profile) => (format!("{app}@{}", profile.to_lowercase()), format!("{name} ({profile})")),
                None => (app, name),
            };
            Some(AppStream { id: u32::try_from(number("object.serial")?).ok()?, app, name })
        })
        .collect();
    streams.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
    streams
}

/// «chrome» → «Chrome».
#[cfg(target_os = "linux")]
fn capitalized(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// Las aplicaciones con ventana (una vez cada una): en Windows se captura el
/// audio por proceso, aunque todavía no esté sonando.
#[cfg(windows)]
pub fn app_streams() -> Vec<AppStream> {
    let own = std::process::id();
    let mut streams: Vec<AppStream> = Vec::new();
    for window in super::screencast::windows() {
        if window.pid == own || window.app.is_empty() || streams.iter().any(|s| s.app == window.app.to_lowercase()) {
            continue;
        }
        streams.push(AppStream { id: window.pid, app: window.app.to_lowercase(), name: window.app.clone() });
    }
    streams.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    streams
}

/// Una captura de WASAPI con el período normal del motor de audio (10 ms).
/// Sin `low-latency`: en modo compartido pide el período mínimo del
/// dispositivo (unos 3 ms) y Windows lo aplica a todo el motor de ese
/// dispositivo, también a lo que reproducen las demás apps. Con los picos de
/// los drivers de un portátil, Chrome o un juego no llegaban a tiempo y el
/// sonido del ordenador chasqueaba mientras la app estaba abierta. El
/// mezclador espera 50 ms (`INPUT_LATENCY`): 10 ms caben de sobra.
#[cfg(windows)]
fn wasapi2src<'a>() -> gst::element_factory::ElementBuilder<'a> {
    gst::ElementFactory::make("wasapi2src")
}

impl AudioCapture {
    /// Abre el micrófono `id` (o el predeterminado) y entrega bloques de
    /// muestras (f32 estéreo intercalado, 48 kHz) a `on_samples`.
    #[cfg(target_os = "linux")]
    pub fn microphone(id: Option<&str>, on_samples: impl Fn(&[f32], Option<Duration>) + Send + Sync + 'static) -> Result<Self, String> {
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
    pub fn system(on_samples: impl Fn(&[f32], Option<Duration>) + Send + Sync + 'static) -> Result<Self, String> {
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
    pub fn microphone(id: Option<&str>, on_samples: impl Fn(&[f32], Option<Duration>) + Send + Sync + 'static) -> Result<Self, String> {
        gst_util::init()?;
        let mut src = wasapi2src();
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            src = src.property("device", id);
        }
        let src = src.build().map_err(|_| "falta el elemento wasapi2src de GStreamer (plugins-bad)".to_string())?;
        Self::start(src, "Micrófono", on_samples)
    }

    /// Lo que suena en la salida predeterminada (captura en *loopback*).
    #[cfg(windows)]
    pub fn system(on_samples: impl Fn(&[f32], Option<Duration>) + Send + Sync + 'static) -> Result<Self, String> {
        gst_util::init()?;
        let src = wasapi2src()
            .property("loopback", true)
            .build()
            .map_err(|_| "falta el elemento wasapi2src de GStreamer (plugins-bad)".to_string())?;
        Self::start(src, "Audio del sistema", on_samples)
    }

    /// Sólo el audio de una aplicación (ver [`app_streams`]).
    #[cfg(target_os = "linux")]
    pub fn app(stream: &AppStream, on_samples: impl Fn(&[f32], Option<Duration>) + Send + Sync + 'static) -> Result<Self, String> {
        gst_util::init()?;
        // Un flujo de salida como destino: PipeWire conecta sólo esa app a la captura.
        let src = gst::ElementFactory::make("pipewiresrc")
            .property("client-name", client_name())
            .property("target-object", stream.id.to_string())
            .build()
            .map_err(|_| "falta el elemento pipewiresrc: instala gstreamer1.0-pipewire".to_string())?;
        Self::start(src, &format!("Audio de {}", stream.name), on_samples)
    }

    /// Sólo el audio de una aplicación y de los procesos que abre (el
    /// navegador reproduce en un proceso hijo): *process loopback* de WASAPI,
    /// Windows 10 2004 o posterior.
    #[cfg(windows)]
    pub fn app(stream: &AppStream, on_samples: impl Fn(&[f32], Option<Duration>) + Send + Sync + 'static) -> Result<Self, String> {
        Self::process_loopback(Some(stream.id), "include-process-tree", &format!("Audio de {}", stream.name), on_samples)
    }

    /// Todo lo que suena salvo una aplicación (y sus procesos hijos). Windows
    /// sólo deja excluir una.
    #[cfg(windows)]
    pub fn system_except(pid: u32, on_samples: impl Fn(&[f32], Option<Duration>) + Send + Sync + 'static) -> Result<Self, String> {
        Self::process_loopback(Some(pid), "exclude-process-tree", "Audio del sistema", on_samples)
    }

    #[cfg(windows)]
    fn process_loopback(pid: Option<u32>, mode: &str, what: &str, on_samples: impl Fn(&[f32], Option<Duration>) + Send + Sync + 'static) -> Result<Self, String> {
        gst_util::init()?;
        let on_samples = Arc::new(on_samples);
        // `set_state(Playing)` devuelve antes de que WASAPI inicialice el
        // cliente. En esta máquina esa apertura falla intermitentemente con
        // E_INVALIDARG, incluso esperando 10 s entre intentos. El bus marca
        // el fallo unos milisegundos después: comprobarlo aquí evita que un
        // canal mudo se considere abierto durante el siguiente ciclo de sync.
        for attempt in 0..5 {
            let src = wasapi2src()
                .property("loopback", true)
                .build()
                .map_err(|_| "falta el elemento wasapi2src de GStreamer (plugins-bad)".to_string())?;
            if src.find_property("loopback-target-pid").is_none() {
                return Err("este GStreamer no captura el audio de una sola app (hace falta la 1.22 o posterior)".into());
            }
            src.set_property_from_str("loopback-mode", mode);
            if let Some(pid) = pid {
                src.set_property("loopback-target-pid", pid);
            }
            let sink = on_samples.clone();
            let capture = Self::start(src, what, move |samples, pts| sink(samples, pts))?;
            std::thread::sleep(Duration::from_millis(100));
            if !capture.failed() {
                if attempt > 0 {
                    log::info!("{what} confirmado tras {} intentos", attempt + 1);
                }
                return Ok(capture);
            }
            drop(capture);
        }
        Err(format!("{what}: WASAPI rechazó 5 intentos de apertura"))
    }

    fn start(src: gst::Element, what: &str, on_samples: impl Fn(&[f32], Option<Duration>) + Send + Sync + 'static) -> Result<Self, String> {
        let make = |name: &str| gst::ElementFactory::make(name).build().map_err(|_| format!("falta el elemento {name} de GStreamer"));
        // Estéreo ya desde la fuente: sin esto, PipeWire puede conectar sólo el
        // canal izquierdo de una app.
        let stereo = gst::ElementFactory::make("capsfilter")
            .property("caps", gst::Caps::builder("audio/x-raw").field("channels", 2).build())
            .build()
            .map_err(|_| "falta el elemento capsfilter de GStreamer".to_string())?;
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
                    // La marca de la captura, no la hora de llegada: con el equipo
                    // cargado los bloques llegan a trompicones.
                    on_samples(&samples, buffer.pts().map(|t| Duration::from_nanos(t.nseconds())));
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let chain = [src, stereo, make("audioconvert")?, make("audioresample")?, sink.upcast()];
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

#[cfg(all(test, target_os = "linux"))]
mod app_tests {
    use super::*;

    #[test]
    fn app_streams_come_from_pw_dump() {
        let json = br#"[
            {"id": 30, "type": "PipeWire:Interface:Node", "info": {"props": {"media.class": "Audio/Sink", "object.serial": 31}}},
            {"id": 136, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio", "object.serial": 4187, "application.name": "Firefox",
                "application.process.binary": "firefox", "application.process.id": 900}}},
            {"id": 137, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio", "object.serial": "4190", "application.name": "Streamlet",
                "application.process.id": 42}}},
            {"id": 138, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Input/Audio", "object.serial": 4200, "application.name": "OBS"}}},
            {"id": 139, "type": "PipeWire:Interface:Link", "info": {}},
            {"id": 58, "type": "PipeWire:Interface:Client", "info": {"props": {
                "application.process.binary": "chrome", "application.process.id": 77}}},
            {"id": 140, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio", "object.serial": 4345, "client.id": 58,
                "application.name": "PipeWire ALSA [chrome]", "node.name": "alsa_playback.chrome"}}}
        ]"#;
        let streams = parse_pw_dump(json, 42, |_| None);
        assert_eq!(
            streams,
            [
                AppStream { id: 4345, app: "chrome".into(), name: "Chrome".into() },
                AppStream { id: 4187, app: "firefox".into(), name: "Firefox".into() },
            ]
        );
    }

    /// Un Chrome abierto con otra carpeta de datos (`--user-data-dir`) es otra
    /// app: su propio canal en el mezclador. El de siempre no cambia de nombre.
    #[test]
    fn a_chrome_with_another_profile_is_another_app() {
        let json = br#"[
            {"id": 140, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio", "object.serial": 10, "application.name": "Google Chrome",
                "application.process.binary": "chrome", "application.process.id": 100}}},
            {"id": 141, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Stream/Output/Audio", "object.serial": 11, "application.name": "Google Chrome",
                "application.process.binary": "chrome", "application.process.id": 200}}}
        ]"#;
        let streams = parse_pw_dump(json, 1, |pid| (pid == 200).then(|| "directo".to_string()));
        assert_eq!(
            streams,
            [
                AppStream { id: 10, app: "chrome".into(), name: "Google Chrome".into() },
                AppStream { id: 11, app: "chrome@directo".into(), name: "Google Chrome (directo)".into() },
            ]
        );
    }

    #[test]
    fn reads_the_profile_folder_from_the_command_line() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(user_data_dir(&args(&["chrome", "--user-data-dir=/home/a/.config/chrome-directo/"])).as_deref(), Some("chrome-directo"));
        assert_eq!(user_data_dir(&args(&["chrome", "--user-data-dir", "/tmp/perfil 2"])).as_deref(), Some("perfil 2"));
        assert_eq!(user_data_dir(&args(&["chrome", "--type=utility"])), None);
        assert_eq!(user_data_dir(&args(&["chrome", "--user-data-dir="])), None);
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
        let mic = AudioCapture::microphone(None, |_, _| {}).unwrap();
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
            let system = AudioCapture::system(|_, _| {}).unwrap();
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
            let push = move |s: &[f32], _: Option<Duration>| {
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

#[cfg(all(test, windows))]
mod windows_process_audio_tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicU64};

    /// Captura continua mientras la reproducción se pausa y reanuda fuera del
    /// proceso de prueba. Sólo registra cantidad y pico; nunca guarda audio.
    #[test]
    #[ignore = "requiere Edge y control manual de la reproducción"]
    fn observes_process_loopback_after_pause() {
        let pid: u32 = std::env::var("MIDULIVE_TEST_APP_PID").expect("PID de Edge").parse().expect("PID numérico");
        let stream = AppStream { id: pid, app: "msedge".into(), name: "Edge".into() };
        let _other = if let Ok(other_pid) = std::env::var("MIDULIVE_TEST_OTHER_PID") {
            let other_pid: u32 = other_pid.parse().expect("PID numérico de la otra app");
            let other = AppStream { id: other_pid, app: "other".into(), name: "Other".into() };
            Some((AudioCapture::app(&other, |_, _| {}).expect("otra app"),
                  AudioCapture::system_except(other_pid, |_, _| {}).expect("sistema excluyendo otra app")))
        } else { None };
        let frames = Arc::new(AtomicU64::new(0));
        let peak = Arc::new(AtomicU32::new(0));
        let got_frames = frames.clone();
        let got_peak = peak.clone();
        let capture = AudioCapture::app(&stream, move |samples, _| {
            got_frames.fetch_add((samples.len() / 2) as u64, Ordering::Relaxed);
            for &sample in samples {
                got_peak.fetch_max(sample.abs().to_bits(), Ordering::Relaxed);
            }
        }).expect("captura de Edge");
        let secs: u32 = std::env::var("MIDULIVE_TEST_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(30);
        for second in 0..secs {
            std::thread::sleep(Duration::from_secs(1));
            let n = frames.swap(0, Ordering::Relaxed);
            let level = f32::from_bits(peak.swap(0, Ordering::Relaxed));
            println!("segundo {second}: frames={n}, pico={level:.4}, falló={}", capture.failed());
        }
    }

    /// Diagnóstico manual contra una app local que siga abierta. El fallo de
    /// apertura de Edge ocurre después de `set_state(Playing)`, en el bus.
    #[test]
    #[ignore = "requiere MIDULIVE_TEST_APP_PID y una app Windows abierta"]
    fn repeatedly_opens_process_loopback() {
        let pid: u32 = std::env::var("MIDULIVE_TEST_APP_PID").expect("PID de la app").parse().expect("PID numérico");
        let passes: u32 = std::env::var("MIDULIVE_TEST_PASSES").ok().and_then(|v| v.parse().ok()).unwrap_or(10);
        let gap_ms: u64 = std::env::var("MIDULIVE_TEST_GAP_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(150);
        let mode = std::env::var("MIDULIVE_TEST_AUDIO_MODE").unwrap_or_else(|_| "app".into());
        let stream = AppStream { id: pid, app: "test".into(), name: "test".into() };
        let mut failed = 0;
        for pass in 0..passes {
            let frames = Arc::new(AtomicU64::new(0));
            let count = frames.clone();
            let capture = (if mode == "system" {
                AudioCapture::system(move |samples, _| {
                    count.fetch_add((samples.len() / 2) as u64, Ordering::Relaxed);
                })
            } else if mode == "exclude" {
                AudioCapture::system_except(pid, move |samples, _| {
                    count.fetch_add((samples.len() / 2) as u64, Ordering::Relaxed);
                })
            } else {
                AudioCapture::app(&stream, move |samples, _| {
                    count.fetch_add((samples.len() / 2) as u64, Ordering::Relaxed);
                })
            }).expect("tubería de captura");
            std::thread::sleep(Duration::from_millis(750));
            let broken = capture.failed();
            println!("pasada {pass}: falló={broken}, frames={}", frames.load(Ordering::Relaxed));
            failed += u32::from(broken);
            drop(capture);
            std::thread::sleep(Duration::from_millis(gap_ms));
        }
        assert_eq!(failed, 0, "{failed} aperturas WASAPI fallaron");
    }
}
