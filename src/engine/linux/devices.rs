//! Captura en Linux:
//! - Cámara: V4L2 + GStreamer (ver `platform::camera`).
//! - Pantalla y ventanas: portal ScreenCast + PipeWire (ver
//!   `platform::screencast`). En Wayland no se pueden listar: la app ofrece
//!   una entrada por monitor conectado y otra para elegir una ventana, y el
//!   escritorio muestra su diálogo al abrir la captura. El permiso se guarda
//!   (restore token) por fuente para no volver a preguntar.
//!
//! - Micrófono y audio del sistema: PipeWire (ver `platform::audio_capture`).
//!
//! En Windows este mismo módulo usa Media Foundation para la cámara, WASAPI
//! para el audio y `d3d11screencapturesrc` para pantallas y ventanas, que allí
//! sí se pueden listar: se eligen en la lista de la app, como en macOS.

use super::audio::{AudioInput, CaptureClock};
use super::capture::{DisplayRef, FrameSlot};
use platform::{audio_capture, screencast};
use crate::config::VideoSettings;
use parking_lot::Mutex;
use platform::camera::{self, CameraCapture};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

// ---------- Permisos ----------

/// En Linux el permiso se da al elegir la pantalla en el portal: no hay uno previo.
pub fn screen_permission() -> bool {
    true
}

pub fn request_screen_permission() -> bool {
    true
}

// ---------- Enumeración ----------

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub id: u32,
    pub uuid: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShareableContent {
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
}

/// Prefijo de los UUID de las pantallas de Linux: «portal:<conector>».
const PORTAL_DISPLAY: &str = "portal:";

/// Windows: las pantallas por su nombre de dispositivo (`\\.\DISPLAY1`) y
/// las ventanas abiertas, que se eligen en la lista de la app.
#[cfg(windows)]
pub fn list_shareable() -> ShareableContent {
    let displays = screencast::monitor_list()
        .into_iter()
        .enumerate()
        .map(|(i, m)| DisplayInfo { id: i as u32 + 1, uuid: m.name, width: m.width, height: m.height })
        .collect();
    let windows = screencast::windows()
        .into_iter()
        .map(|w| WindowInfo { id: w.id, title: w.title, app: w.app, width: w.width, height: w.height })
        .collect();
    ShareableContent { displays, windows }
}

#[cfg(not(windows))]
pub fn list_shareable() -> ShareableContent {
    let displays = screencast::monitors()
        .into_iter()
        .enumerate()
        .map(|(i, (connector, width, height))| DisplayInfo {
            id: i as u32 + 1,
            uuid: format!("{PORTAL_DISPLAY}{connector}"),
            width,
            height,
        })
        .collect();
    // Una sola entrada: la ventana se elige en el diálogo del sistema. Su id es
    // nuevo cada vez para que cada fuente de ventana guarde su propio permiso.
    let id = (crate::config::now_ms() / 1000 % u64::from(u32::MAX)) as u32;
    let windows = vec![WindowInfo {
        id,
        title: crate::i18n::tr("Elegir una ventana…", "Choose a window…").into(),
        app: crate::i18n::tr("Se elige en el diálogo del sistema", "Chosen in the system dialog").into(),
        width: 0,
        height: 0,
    }];
    ShareableContent { displays, windows }
}

#[cfg(windows)]
pub fn display_names() -> HashMap<u32, String> {
    screencast::monitor_list()
        .into_iter()
        .enumerate()
        .map(|(i, m)| {
            let n = i + 1;
            let name = if m.primary {
                crate::trf!("Pantalla {n} (principal)", "Display {n} (main)")
            } else {
                crate::trf!("Pantalla {n}", "Display {n}")
            };
            (n as u32, name)
        })
        .collect()
}

#[cfg(not(windows))]
pub fn display_names() -> HashMap<u32, String> {
    screencast::monitors()
        .into_iter()
        .enumerate()
        .map(|(i, (connector, _, _))| {
            let name = if connector.starts_with("eDP") || connector.starts_with("LVDS") || connector.starts_with("DSI") {
                crate::trf!("Pantalla integrada ({connector})", "Built-in display ({connector})")
            } else {
                crate::trf!("Monitor {connector}", "Monitor {connector}")
            };
            (i as u32 + 1, name)
        })
        .collect()
}

pub fn main_display_id() -> u32 {
    1
}

/// Nombres de las cámaras y micros vistos al listarlos, por id.
///
/// `name_from_unique_id` se llama al pintar (el micro elegido que no está
/// conectado), y listar dispositivos arranca GStreamer y pregunta al sistema:
/// la primera vez tarda segundos y congelaba la ventana al abrir la app. Por
/// eso sólo lee lo que ya vieron los listados, que se hacen en segundo plano.
static KNOWN_NAMES: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

fn remember(devices: &[DeviceInfo]) {
    let mut known = KNOWN_NAMES.lock();
    let known = known.get_or_insert_with(HashMap::new);
    for device in devices {
        known.insert(device.id.clone(), device.name.clone());
    }
}

pub fn list_cameras() -> Vec<DeviceInfo> {
    let cameras: Vec<_> = camera::list().into_iter().map(|c| DeviceInfo { id: c.id, name: c.name }).collect();
    remember(&cameras);
    cameras
}

pub fn list_microphones() -> Vec<DeviceInfo> {
    let mics: Vec<_> = audio_capture::microphones().into_iter().map(|m| DeviceInfo { id: m.id, name: m.name }).collect();
    remember(&mics);
    mics
}

pub fn default_microphone() -> Option<DeviceInfo> {
    let mic = audio_capture::microphones().into_iter().find(|m| m.default).map(|m| DeviceInfo { id: m.id, name: m.name });
    remember(mic.as_slice());
    mic
}

/// El nombre de una cámara o micro ya listado (no pregunta al sistema: ver `KNOWN_NAMES`).
pub fn name_from_unique_id(id: &str) -> Option<String> {
    KNOWN_NAMES.lock().as_ref()?.get(id).cloned()
}

/// Ocultar las notificaciones del sistema en la captura (sólo macOS).
pub fn set_hide_notifications(_on: bool) {}

// ---------- Capturas ----------

#[derive(Clone, Debug)]
pub enum ScreenTarget {
    Display { display: DisplayRef, cursor: bool },
    Window(u32),
    SystemAudio,
}

/// Audio que se abre en otro hilo. Abrirlo espera a GStreamer (al arrancar la
/// app, a que termine de cargar los plugins: hasta minutos la primera vez) y a
/// WASAPI, y quien lo pide suele ser la interfaz (`Engine::apply_audio`), que
/// se quedaba congelada mientras tanto.
struct OpeningAudio {
    capture: Arc<Mutex<Option<audio_capture::AudioCapture>>>,
    opening: Arc<AtomicBool>,
}

impl OpeningAudio {
    fn start(open: impl FnOnce() -> Option<audio_capture::AudioCapture> + Send + 'static) -> Self {
        let capture = Arc::new(Mutex::new(None));
        let opening = Arc::new(AtomicBool::new(true));
        let (slot, flag) = (capture.clone(), opening.clone());
        // Si la sesión se suelta antes de abrirse, lo abierto se cierra al
        // terminar el hilo (era su última referencia).
        platform::process::spawn_detached("midulive-audio-open", move || {
            let opened = open();
            *slot.lock() = opened;
            flag.store(false, Ordering::Release);
        });
        Self { capture, opening }
    }

    /// `None` mientras se abre; luego, si se abrió y sigue funcionando.
    fn working(&self) -> Option<bool> {
        if self.opening.load(Ordering::Acquire) {
            return None;
        }
        Some(self.capture.lock().as_ref().is_some_and(|c| !c.failed()))
    }

    /// Se abrió (aunque haya fallado después).
    fn opened(&self) -> bool {
        self.capture.lock().is_some()
    }
}

pub struct ScreenCapture {
    capture: Arc<Mutex<Option<screencast::ScreenCapture>>>,
    cancelled: Arc<AtomicBool>,
    /// Audio del sistema (`ScreenTarget::SystemAudio`).
    audio: Option<OpeningAudio>,
}

impl ScreenCapture {
    pub fn start(
        target: ScreenTarget,
        slot: Option<Arc<FrameSlot>>,
        audio: Option<Arc<AudioInput>>,
        video: &VideoSettings,
        active: Option<Arc<AtomicBool>>,
    ) -> Self {
        let capture = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (kind, cursor, key) = match &target {
            ScreenTarget::Display { display, cursor } => {
                let key = match display {
                    DisplayRef::Uuid(uuid) => format!("display:{uuid}"),
                    DisplayRef::Id(id) => format!("display:{id}"),
                };
                (screencast::Kind::Monitor, *cursor, key)
            }
            ScreenTarget::Window(id) => (screencast::Kind::Window, true, format!("window:{id}")),
            ScreenTarget::SystemAudio => {
                let audio = audio.map(|input| {
                    OpeningAudio::start(move || {
                        audio_capture::AudioCapture::system(timed_push(input))
                            .inspect_err(|e| log::warn!("No se pudo capturar el audio del sistema: {e}"))
                            .ok()
                    })
                });
                return Self { capture, cancelled, audio };
            }
        };
        let Some(slot) = slot else { return Self { capture, cancelled, audio: None } };
        // Los tests nunca abren el diálogo del sistema.
        if cfg!(test) {
            return Self { capture, cancelled, audio: None };
        }
        #[cfg(windows)]
        {
            let _ = (kind, key);
            Self::open_windows(&target, cursor, slot, video.fps, active, capture.clone(), cancelled.clone());
            Self { capture, cancelled, audio: None }
        }
        #[cfg(not(windows))]
        {
            Self::open_portal(kind, cursor, key, slot, video.fps, active, capture.clone(), cancelled.clone());
            Self { capture, cancelled, audio: None }
        }
    }

    /// Windows: abre la pantalla o la ventana elegida en la lista, sin diálogo.
    #[cfg(windows)]
    fn open_windows(
        target: &ScreenTarget,
        cursor: bool,
        slot: Arc<FrameSlot>,
        fps: u32,
        active: Option<Arc<AtomicBool>>,
        capture: Arc<Mutex<Option<screencast::ScreenCapture>>>,
        cancelled: Arc<AtomicBool>,
    ) {
        let open = match target {
            ScreenTarget::Display { display, .. } => {
                let monitors = screencast::monitor_list();
                let name = match display {
                    DisplayRef::Uuid(name) => Some(name.clone()),
                    DisplayRef::Id(id) => monitors.get((*id as usize).saturating_sub(1)).map(|m| m.name.clone()),
                };
                // Si esa pantalla ya no está conectada, la principal.
                name.filter(|n| monitors.iter().any(|m| &m.name == n))
                    .or_else(|| monitors.first().map(|m| m.name.clone()))
                    .map(screencast::Target::Monitor)
            }
            ScreenTarget::Window(id) => Some(screencast::Target::Window(*id)),
            ScreenTarget::SystemAudio => None,
        };
        let Some(open) = open else { return };
        platform::process::spawn_detached("midulive-screen", move || {
            let sink = slot.clone();
            let activity = active.map(|shown| screencast::Activity {
                shown,
                background_only: sink.background_only.clone(),
            });
            match screencast::ScreenCapture::open(open.clone(), cursor, fps, activity, move |frame| sink.publish(frame)) {
                Ok(opened) if !cancelled.load(Ordering::Relaxed) => *capture.lock() = Some(opened),
                Ok(_) => {}
                Err(e) => log::warn!("No se pudo abrir la captura ({open:?}): {e}"),
            }
        });
    }

    /// Linux: abre el diálogo del portal (o reabre lo mismo con el permiso guardado).
    #[cfg(not(windows))]
    fn open_portal(
        kind: screencast::Kind,
        cursor: bool,
        key: String,
        slot: Arc<FrameSlot>,
        fps: u32,
        active: Option<Arc<AtomicBool>>,
        capture: Arc<Mutex<Option<screencast::ScreenCapture>>>,
        cancelled: Arc<AtomicBool>,
    ) {
        let (capture2, cancelled2) = (capture, cancelled);
        // Abrir espera a que el usuario elija en el diálogo del sistema.
        platform::process::spawn_detached("midulive-screen", move || {
            let token = portal_tokens::get(&key);
            let sink = slot.clone();
            match screencast::ScreenCapture::start(kind, cursor, token.as_deref(), fps, active, move |frame| sink.publish(frame)) {
                Ok(opened) => {
                    if let Some(token) = &opened.restore_token {
                        portal_tokens::set(&key, token);
                    }
                    if !cancelled2.load(Ordering::Relaxed) {
                        *capture2.lock() = Some(opened);
                    }
                }
                Err(e) => log::warn!("No se pudo abrir la captura ({key}): {e}"),
            }
        });
    }

    /// La captura se cortó desde el escritorio (dejó de compartirse, se cerró la ventana…).
    pub fn failed(&self) -> bool {
        self.capture.lock().as_ref().is_some_and(screencast::ScreenCapture::failed)
    }

    /// Audio del sistema que no se abrió o se cortó (cambió la salida, se
    /// desconectaron unos auriculares…): hay que abrirlo otra vez.
    pub fn system_audio_failed(&self) -> bool {
        // Mientras se abre, no: se reabriría otra vez antes de terminar.
        self.audio.as_ref().is_none_or(|audio| audio.working() == Some(false))
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        drop(self.capture.lock().take());
        drop(self.audio.take());
    }
}

/// Permisos del portal por fuente («display:portal:eDP-1», «window:123»), junto
/// a la configuración: con ellos el escritorio reabre lo mismo sin preguntar.
#[cfg(not(windows))]
mod portal_tokens {
    use std::collections::HashMap;
    use std::path::PathBuf;

    fn path() -> PathBuf {
        crate::config::Config::path().with_file_name("screencast-tokens.json")
    }

    fn load() -> HashMap<String, String> {
        std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn get(key: &str) -> Option<String> {
        load().remove(key)
    }

    /// Cada apertura da un token nuevo (son de un solo uso).
    pub fn set(key: &str, token: &str) {
        let mut tokens = load();
        tokens.insert(key.to_string(), token.to_string());
        if let Ok(bytes) = serde_json::to_vec_pretty(&tokens) {
            let _ = std::fs::write(path(), bytes);
        }
    }
}

/// Sin nadie que use sus frames durante este tiempo, la cámara se para (y se
/// apaga su piloto); en cuanto vuelven a usarse se reanuda sola.
const CAMERA_IDLE_STOP: Duration = Duration::from_secs(30);

pub struct AvCapture {
    camera: Option<Arc<CameraState>>,
    mic: Option<MicState>,
}

/// Un micrófono abierto (o que se intentó abrir).
struct MicState {
    /// El pedido (`None`: el predeterminado, que PipeWire sigue solo).
    wanted: Option<String>,
    capture: OpeningAudio,
}

/// Una cámara abierta (o que se intentó abrir).
struct CameraState {
    /// El id pedido («» = la primera).
    wanted: String,
    capture: Mutex<Option<CameraCapture>>,
    /// No se pudo abrir: no estaba conectada, otra app la usa…
    open_failed: AtomicBool,
    /// Parada por no usarse (ver `CAMERA_IDLE_STOP`).
    paused: AtomicBool,
    cancelled: AtomicBool,
}

impl AvCapture {
    /// `canvas`: alto y fps del lienzo, para elegir el modo de la cámara.
    pub fn camera(device_id: &str, slot: Arc<FrameSlot>, canvas: (u32, u32), active: Arc<AtomicBool>) -> Self {
        let state = Arc::new(CameraState {
            wanted: device_id.to_string(),
            capture: Mutex::new(None),
            open_failed: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
        });
        let thread_state = state.clone();
        // Abrir la cámara tarda (el dispositivo y GStreamer): fuera del hilo que llama.
        platform::process::spawn_detached("midulive-camera", move || {
            let state = thread_state;
            let Some(device) = camera::find(&state.wanted) else {
                log::warn!("No se encontró la cámara «{}»", state.wanted);
                state.open_failed.store(true, Ordering::Relaxed);
                return;
            };
            let sink = slot.clone();
            match CameraCapture::start(&device, canvas.0, canvas.1, move |frame| sink.publish(frame)) {
                Ok(capture) => {
                    if state.cancelled.load(Ordering::Relaxed) {
                        return;
                    }
                    *state.capture.lock() = Some(capture);
                }
                Err(e) => {
                    log::warn!("No se pudo abrir la cámara «{}»: {e}", device.name);
                    state.open_failed.store(true, Ordering::Relaxed);
                    return;
                }
            }
            follow_consumers(&state, &active);
        });
        Self { camera: Some(state), mic: None }
    }

    pub fn microphone(device_id: Option<&str>, input: Arc<AudioInput>) -> Self {
        let wanted = device_id.filter(|id| !id.is_empty()).map(str::to_string);
        let id = wanted.clone();
        let capture = OpeningAudio::start(move || {
            // Un micro elegido que no está conectado: se espera a que aparezca.
            let present = id.as_ref().is_none_or(|id| audio_capture::microphones().iter().any(|m| &m.id == id));
            present
                .then(|| {
                    audio_capture::AudioCapture::microphone(id.as_deref(), timed_push(input))
                        .inspect_err(|e| log::warn!("No se pudo abrir el micrófono: {e}"))
                        .ok()
                })
                .flatten()
        });
        Self { camera: None, mic: Some(MicState { wanted, capture }) }
    }

    /// Hay que reabrirla: no se pudo abrir y ya está conectada, o falló
    /// (desconectada, otra app se la quedó…).
    pub fn needs_restart(&self, _follow_default: bool) -> bool {
        if let Some(mic) = &self.mic {
            return match mic.capture.working() {
                // Todavía abriéndose.
                None => false,
                Some(working) if mic.capture.opened() => !working,
                // No se pudo abrir: reabrir cuando el elegido esté conectado.
                Some(_) => mic.wanted.as_ref().is_some_and(|id| audio_capture::microphones().iter().any(|m| &m.id == id)),
            };
        }
        let Some(state) = &self.camera else { return false };
        if state.paused.load(Ordering::Relaxed) {
            return false;
        }
        if state.open_failed.load(Ordering::Relaxed) {
            return camera::find(&state.wanted).is_some();
        }
        state.capture.lock().as_ref().is_some_and(CameraCapture::failed)
    }

    pub fn is_camera(&self) -> bool {
        self.camera.is_some()
    }
}

/// Para la cámara tras `CAMERA_IDLE_STOP` sin consumidores y la reanuda cuando vuelven.
fn follow_consumers(state: &CameraState, active: &AtomicBool) {
    let (mut idle_since, mut stopped) = (None::<Instant>, false);
    while !state.cancelled.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
        let in_use = active.load(Ordering::Relaxed);
        if in_use {
            idle_since = None;
        }
        let since = *idle_since.get_or_insert_with(Instant::now);
        let stop = !in_use && !stopped && since.elapsed() >= CAMERA_IDLE_STOP;
        if !(stop || (in_use && stopped)) {
            continue;
        }
        let guard = state.capture.lock();
        let Some(capture) = guard.as_ref() else { break };
        if stop {
            state.paused.store(true, Ordering::Relaxed);
            capture.pause();
        } else {
            if let Err(e) = capture.resume() {
                log::warn!("No se pudo reanudar la cámara: {e}");
            }
            state.paused.store(false, Ordering::Relaxed);
        }
        stopped = stop;
        log::info!("Cámara {}", if stop { "detenida: nadie usa sus frames" } else { "reanudada" });
    }
}

impl Drop for AvCapture {
    fn drop(&mut self) {
        if let Some(state) = &self.camera {
            state.cancelled.store(true, Ordering::Relaxed);
            // Parar el pipeline libera el dispositivo y apaga el piloto.
            drop(state.capture.lock().take());
        }
    }
}


/// Entrega lo capturado al mezclador con la marca de tiempo de la captura (ver
/// `CaptureClock`), no con la hora de llegada.
fn timed_push(input: Arc<AudioInput>) -> impl Fn(&[f32], Option<Duration>) + Send + Sync + 'static {
    let clock = Mutex::new(CaptureClock::default());
    move |samples, pts| {
        let at = clock.lock().stamp(pts, samples.len() / 2, Instant::now());
        input.push_interleaved(samples, 2, Some(at));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La cámara entrega frames al slot por el mismo camino que usa el motor
    /// (`cargo test camera_reaches_the_slot -- --ignored --nocapture`).
    #[test]
    #[ignore = "necesita una cámara"]
    fn camera_reaches_the_slot() {
        let cameras = list_cameras();
        println!("cámaras: {cameras:?}");
        let slot = Arc::new(FrameSlot::default());
        let capture = AvCapture::camera(&cameras.first().expect("ninguna cámara").id, slot.clone(), (1080, 30), Arc::new(AtomicBool::new(true)));
        let mut generation = 0;
        for _ in 0..30 {
            let (frame, newer) = slot.wait_newer(generation, Duration::from_secs(5)).expect("la cámara no entregó frames");
            generation = newer;
            assert!(frame.width() > 0 && frame.height() > 0);
        }
        println!("30 frames de {}x{}", slot.get().unwrap().width(), slot.get().unwrap().height());
        assert!(!capture.needs_restart(true));
        drop(capture);
    }
}
