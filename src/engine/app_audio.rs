//! Canales de aplicación del mezclador: el audio de una sola app (el navegador,
//! un juego…) con su propio volumen, aparte de «Audio del sistema».
//!
//! Un hilo mira cada segundo qué apps suenan (`audio_capture::app_streams`) y
//! abre o cierra sus capturas. Cada captura entra en el mezclador como una
//! entrada propia (`Mixer::add_input`) con el volumen de su canal.
//!
//! Para que esas apps no suenen dos veces, con algún canal de app «Audio del
//! sistema» deja de ser la mezcla de la salida y lo arma este módulo:
//! - Linux: un flujo de PipeWire por cada app que no tiene canal propio.
//! - Windows: todo salvo la primera app con canal (WASAPI sólo deja excluir una).
//!
//! En macOS todavía no existe: no se abre nada.

use super::audio::{AudioInput, Mixer};
use crate::config::{AppAudio, AudioSettings};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Weak};
use std::time::Duration;

#[cfg(not(target_os = "macos"))]
use platform::audio_capture::{self, AppStream, AudioCapture};

/// Cada cuánto se buscan apps que empiezan o dejan de sonar.
const POLL: Duration = Duration::from_secs(1);


/// Nivel de un canal de app para los vúmetros.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AppLevel {
    pub id: u64,
    pub peak: (f32, f32),
    pub live: bool,
}

/// Si los canales de app se quedan con «Audio del sistema» (ver el módulo).
pub fn owns_system(audio: &AudioSettings) -> bool {
    !cfg!(target_os = "macos") && audio.system_enabled && !audio.apps.is_empty()
}

/// Si este sistema admite canales de app.
pub const SUPPORTED: bool = !cfg!(target_os = "macos");

/// Las apps que se pueden añadir ahora, una vez cada una: (app, nombre).
/// En Linux, las que están sonando; en Windows, las que tienen ventana.
pub fn available() -> Vec<(String, String)> {
    #[cfg(not(target_os = "macos"))]
    {
        let mut apps: Vec<(String, String)> = Vec::new();
        for stream in audio_capture::app_streams() {
            if !apps.iter().any(|(app, _)| *app == stream.app) {
                apps.push((stream.app, stream.name));
            }
        }
        apps
    }
    #[cfg(target_os = "macos")]
    Vec::new()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Group {
    App(u64),
    System,
}

/// Lo que piden los ajustes.
#[derive(Clone, Default)]
struct Want {
    apps: Vec<AppAudio>,
    /// Volumen y silencio de «Audio del sistema» cuando lo arma este módulo.
    system: Option<(f32, bool)>,
}

impl Want {
    fn volume(&self, group: Group) -> (f32, bool) {
        match group {
            Group::App(id) => self.apps.iter().find(|a| a.id == id).map_or((1.0, true), |a| (a.volume, a.muted)),
            Group::System => self.system.unwrap_or((1.0, true)),
        }
    }
}

struct Stream {
    input: Arc<AudioInput>,
    #[cfg(not(target_os = "macos"))]
    capture: AudioCapture,
}

struct Shared {
    mixer: Weak<Mixer>,
    want: Mutex<Want>,
    groups: Mutex<HashMap<Group, HashMap<u32, Stream>>>,
    /// Flujos que se están abriendo (ver `sync`).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    opening: Mutex<HashSet<u32>>,
    /// Flujos cuyo fallo ya se anotó en el registro.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    warned: Mutex<HashSet<u32>>,
    stop: AtomicBool,
}

pub struct AppChannels {
    shared: Arc<Shared>,
    wake: Mutex<Option<mpsc::Sender<()>>>,
}

impl AppChannels {
    pub fn start(mixer: &Arc<Mixer>) -> Self {
        let shared = Arc::new(Shared {
            mixer: Arc::downgrade(mixer),
            want: Mutex::default(),
            groups: Mutex::default(),
            opening: Mutex::default(),
            warned: Mutex::default(),
            stop: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::channel::<()>();
        if SUPPORTED && !cfg!(test) {
            let shared = shared.clone();
            let spawned = std::thread::Builder::new().name("midulive-app-audio".into()).spawn(move || {
                // Sin canales no se mira nada: se espera a que cambien los ajustes.
                let mut idle = true;
                loop {
                    let woke = if idle { rx.recv().map_err(|_| ()) } else { rx.recv_timeout(POLL).or_else(|e| match e {
                        mpsc::RecvTimeoutError::Timeout => Ok(()),
                        mpsc::RecvTimeoutError::Disconnected => Err(()),
                    }) };
                    if woke.is_err() || shared.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    idle = sync(&shared);
                }
                shared.groups.lock().clear();
            });
            if let Err(e) = spawned {
                log::warn!("No se pudo arrancar el audio por aplicación: {e}");
            }
        }
        Self { shared, wake: Mutex::new(Some(tx)) }
    }

    /// Aplica los ajustes: volúmenes al momento; las capturas, en el hilo.
    pub fn apply(&self, audio: &AudioSettings) {
        let want = Want {
            apps: audio.apps.clone(),
            system: owns_system(audio).then_some((audio.system_volume, audio.system_muted)),
        };
        for (group, streams) in self.shared.groups.lock().iter() {
            let (volume, muted) = want.volume(*group);
            for stream in streams.values() {
                stream.input.set_volume(volume);
                stream.input.set_muted(muted);
            }
        }
        *self.shared.want.lock() = want;
        if let Some(wake) = self.wake.lock().as_ref() {
            let _ = wake.send(());
        }
    }

    /// Niveles de cada canal de app (en el orden de los ajustes) y, si lo arma
    /// este módulo, el de «Audio del sistema».
    pub fn levels(&self) -> (Vec<AppLevel>, Option<((f32, f32), bool)>) {
        let want = self.shared.want.lock().clone();
        let groups = self.shared.groups.lock();
        let level = |group: Group| {
            let mut peak = (0f32, 0f32);
            let mut live = false;
            for stream in groups.get(&group).into_iter().flat_map(|s| s.values()) {
                let (l, r) = stream.input.take_peak();
                peak = (peak.0.max(l), peak.1.max(r));
                live |= stream.input.is_live();
            }
            (peak, live)
        };
        let apps = want
            .apps
            .iter()
            .map(|app| {
                let (peak, live) = level(Group::App(app.id));
                AppLevel { id: app.id, peak, live }
            })
            .collect();
        (apps, want.system.map(|_| level(Group::System)))
    }
}

impl Drop for AppChannels {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Soltar el emisor despierta al hilo, que cierra las capturas.
        self.wake.lock().take();
    }
}

/// Una pasada: abre lo que empieza a sonar y cierra lo que ya no está.
/// Devuelve si no hay nada que vigilar.
///
/// Abrir no espera: en Linux, `pipewiresrc` no arranca hasta que la app
/// entrega audio, y un navegador en pausa deja su flujo abierto sin entregar
/// nada. Cada captura se abre en su propio hilo y entra en el mezclador cuando
/// arranca; si PipeWire se rinde (a los 30 s), la pasada siguiente lo reintenta,
/// así que en cuanto la app vuelve a sonar se oye.
#[cfg(not(target_os = "macos"))]
fn sync(shared: &Arc<Shared>) -> bool {
    let want = shared.want.lock().clone();
    if want.apps.is_empty() && want.system.is_none() {
        shared.groups.lock().clear();
        return true;
    }
    let streams = audio_capture::app_streams();
    let desired = desired(&want, &streams);
    let Some(mixer) = shared.mixer.upgrade() else { return true };
    shared.warned.lock().retain(|id| streams.iter().any(|s| s.id == *id));
    let mut to_open: Vec<(Group, u32, Open)> = Vec::new();
    {
        let mut groups = shared.groups.lock();
        groups.retain(|group, _| desired.contains_key(group));
        let opening = shared.opening.lock();
        for (group, wanted) in &desired {
            let open = groups.entry(*group).or_default();
            // Fuera las que ya no suenan o se cortaron.
            open.retain(|id, stream| wanted.iter().any(|(w, _)| w == id) && !stream.capture.failed());
            for (id, how) in wanted {
                if !open.contains_key(id) && !opening.contains(id) {
                    to_open.push((*group, *id, how.clone()));
                }
            }
        }
    }
    for (group, id, how) in to_open {
        shared.opening.lock().insert(id);
        let input = Arc::new(AudioInput::default());
        let sink = input.clone();
        let push = move |samples: &[f32]| sink.push_interleaved(samples, 2, Some(std::time::Instant::now()));
        let weak = Arc::downgrade(shared);
        let mixer = Arc::downgrade(&mixer);
        let spawned = std::thread::Builder::new().name("midulive-app-audio-open".into()).spawn(move || {
            let opened = match &how {
                Open::App(stream) => AudioCapture::app(stream, push),
                #[cfg(windows)]
                Open::SystemExcept(Some(pid)) => AudioCapture::system_except(*pid, push),
                #[cfg(windows)]
                Open::SystemExcept(None) => AudioCapture::system(push),
            };
            // Si mientras tanto se cerró todo, la captura se suelta aquí.
            let (Some(shared), Some(mixer)) = (weak.upgrade(), mixer.upgrade()) else { return };
            shared.opening.lock().remove(&id);
            match opened {
                Ok(capture) => {
                    // Con el volumen de ahora, no el de cuando empezó a abrirse.
                    let (volume, muted) = shared.want.lock().volume(group);
                    input.set_volume(volume);
                    input.set_muted(muted);
                    mixer.add_input(&input);
                    shared.groups.lock().entry(group).or_default().insert(id, Stream { input, capture });
                }
                Err(e) if shared.warned.lock().insert(id) => log::warn!("No se pudo abrir el audio de la app ({how:?}): {e}"),
                Err(_) => {}
            }
        });
        if let Err(e) = spawned {
            shared.opening.lock().remove(&id);
            log::warn!("No se pudo abrir el audio de la app: {e}");
        }
    }
    false
}

#[cfg(target_os = "macos")]
fn sync(_shared: &Arc<Shared>) -> bool {
    true
}

/// Cómo abrir una captura.
#[cfg(not(target_os = "macos"))]
#[derive(Clone, Debug)]
enum Open {
    App(AppStream),
    /// Windows: todo salvo el proceso dado (o todo, sin él).
    #[cfg(windows)]
    SystemExcept(Option<u32>),
}

/// Las capturas que deberían estar abiertas en cada canal.
#[cfg(not(target_os = "macos"))]
fn desired(want: &Want, streams: &[AppStream]) -> HashMap<Group, Vec<(u32, Open)>> {
    let mut desired: HashMap<Group, Vec<(u32, Open)>> = HashMap::new();
    for app in &want.apps {
        let matching = streams.iter().filter(|s| s.app == app.app).map(|s| (s.id, Open::App(s.clone())));
        desired.insert(Group::App(app.id), matching.collect());
    }
    if want.system.is_some() {
        #[cfg(target_os = "linux")]
        {
            let claimed: HashSet<&str> = want.apps.iter().map(|a| a.app.as_str()).collect();
            let others = streams.iter().filter(|s| !claimed.contains(s.app.as_str())).map(|s| (s.id, Open::App(s.clone())));
            desired.insert(Group::System, others.collect());
        }
        #[cfg(windows)]
        {
            // La primera app con canal que esté abierta; su proceso es la clave.
            let excluded = want.apps.iter().find_map(|a| streams.iter().find(|s| s.app == a.app)).map(|s| s.id);
            desired.insert(Group::System, vec![(excluded.unwrap_or(0), Open::SystemExcept(excluded))]);
        }
    }
    desired
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn stream(id: u32, app: &str) -> AppStream {
        AppStream { id, app: app.into(), name: app.into() }
    }

    #[test]
    fn apps_get_their_streams_and_the_system_keeps_the_rest() {
        let want = Want {
            apps: vec![AppAudio { id: 7, app: "firefox".into(), name: "Firefox".into(), ..AppAudio::default() }],
            system: Some((1.0, false)),
        };
        let streams = [stream(10, "firefox"), stream(11, "firefox"), stream(12, "spotify")];
        let desired = desired(&want, &streams);
        let ids = |group| {
            let mut ids: Vec<u32> = desired[&group].iter().map(|(id, _)| *id).collect();
            ids.sort();
            ids
        };
        assert_eq!(ids(Group::App(7)), [10, 11], "las dos pestañas del navegador");
        assert_eq!(ids(Group::System), [12], "el sistema sin el navegador");
        // Sin «Audio del sistema» activo, sólo el canal de la app.
        let desired = super::desired(&Want { system: None, ..want }, &streams);
        assert!(!desired.contains_key(&Group::System));
    }
}
