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

use super::audio::{AudioInput, CHANNEL_FIRST_APP, CHANNEL_SYSTEM, CaptureClock, Mixer};
use crate::config::{AppAudio, AudioSettings, Routes};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::sync::atomic::{AtomicI64, AtomicU64};
use std::sync::mpsc;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

#[cfg(not(target_os = "macos"))]
use platform::audio_capture::{self, AppStream, AudioCapture};

/// Cada cuánto se buscan apps que empiezan o dejan de sonar.
const POLL: Duration = Duration::from_secs(1);
/// Tras los intentos inmediatos, vuelve a abrir un canal WASAPI que haya
/// fallado sin dejar diez segundos de silencio en el directo.
#[cfg(windows)]
const FAILED_RETRY: Duration = Duration::from_secs(2);
#[cfg(not(windows))]
const FAILED_RETRY: Duration = Duration::from_secs(10);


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

/// Etiquetas de canal de las apps (ver `assign_tags`).
#[derive(Default)]
struct Tags {
    by_app: HashMap<u64, u8>,
    /// La siguiente sin estrenar (0 = aún ninguna).
    next: u8,
}

/// Etiqueta de canal de cada app de los ajustes: estable mientras la app siga
/// y nunca reutilizada. Una grabación con pistas separadas fija sus pistas al
/// empezar; si una app nueva heredara la etiqueta de otra quitada, su audio
/// acabaría en la pista con el nombre de aquella. Agotadas, 0 (sin pista propia).
fn assign_tags(tags: &mut Tags, apps: &[AppAudio]) {
    tags.by_app.retain(|id, _| apps.iter().any(|a| a.id == *id));
    for app in apps {
        if !tags.by_app.contains_key(&app.id) {
            let tag = match tags.next.max(CHANNEL_FIRST_APP) {
                u8::MAX => 0,
                tag => {
                    tags.next = tag + 1;
                    tag
                }
            };
            tags.by_app.insert(app.id, tag);
        }
    }
}

/// Lo que piden los ajustes.
#[derive(Clone, Default)]
struct Want {
    apps: Vec<AppAudio>,
    /// Volumen y silencio de «Audio del sistema» cuando lo arma este módulo.
    system: Option<(f32, bool)>,
    system_routes: Routes,
    /// Etiqueta de canal de cada app (ver `assign_tags`).
    tags: HashMap<u64, u8>,
}

impl Want {
    fn new(audio: &AudioSettings, tags: &HashMap<u64, u8>) -> Self {
        Self {
            apps: audio.apps.clone(),
            system: owns_system(audio).then_some((audio.system_volume, audio.system_muted)),
            system_routes: audio.system_routes,
            tags: tags.clone(),
        }
    }

    /// Volumen, silencio, salidas y canal de un flujo del grupo.
    fn configure(&self, group: Group, input: &AudioInput) {
        let (volume, muted) = self.volume(group);
        input.set_volume(volume);
        input.set_muted(muted);
        let (routes, tag) = match group {
            Group::App(id) => (
                self.apps.iter().find(|a| a.id == id).map_or_else(Routes::default, |a| a.routes),
                self.tags.get(&id).copied().unwrap_or(0),
            ),
            Group::System => (self.system_routes, CHANNEL_SYSTEM),
        };
        input.set_routes(routes.stream, routes.record);
        input.set_channel(tag);
    }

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
    #[cfg(windows)]
    raw_signal_ns: Arc<AtomicU64>,
    #[cfg(windows)]
    stamp_lag_ms: Arc<AtomicI64>,
    #[cfg(windows)]
    reanchor: Arc<AtomicBool>,
    #[cfg(windows)]
    trace: AudioTrace,
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignalState {
    Mixed,
    RawNotMixed,
    SilentSamples,
    NoSamples,
}

#[cfg(windows)]
struct AudioTrace {
    opened: Instant,
    last: Option<SignalState>,
    last_log: Option<Instant>,
    raw_without_mix_since: Option<Instant>,
    last_reanchor: Option<Instant>,
}

#[cfg(windows)]
impl AudioTrace {
    fn new() -> Self {
        Self { opened: Instant::now(), last: None, last_log: None, raw_without_mix_since: None, last_reanchor: None }
    }

    fn should_reanchor(&mut self, state: SignalState, now: Instant) -> bool {
        if state != SignalState::RawNotMixed {
            self.raw_without_mix_since = None;
            return false;
        }
        let since = *self.raw_without_mix_since.get_or_insert(now);
        let cooled_down = self.last_reanchor.is_none_or(|at| now.duration_since(at) >= Duration::from_secs(10));
        if now.duration_since(since) < Duration::from_secs(2) || !cooled_down {
            return false;
        }
        self.last_reanchor = Some(now);
        self.raw_without_mix_since = None;
        true
    }

    fn report(&mut self, id: u32, name: &str, input: &AudioInput, raw_signal_ns: &AtomicU64, stamp_lag_ms: &AtomicI64, reanchor: &AtomicBool) {
        let now = Instant::now();
        let now_ns = super::sys::now_ns();
        let last_raw = raw_signal_ns.load(Ordering::Relaxed);
        let raw_signal = last_raw != 0 && now_ns.saturating_sub(last_raw) < 2_000_000_000;
        let state = if input.has_recent_mixed_signal(now_ns) {
            SignalState::Mixed
        } else if raw_signal {
            SignalState::RawNotMixed
        } else if input.is_live() {
            SignalState::SilentSamples
        } else {
            SignalState::NoSamples
        };
        let changed = self.last.is_some_and(|last| last != state);
        let silent_long_enough = self.last.is_none() && state != SignalState::Mixed && now.duration_since(self.opened) >= Duration::from_secs(5);
        let repeat = state != SignalState::Mixed && self.last_log.is_some_and(|at| now.duration_since(at) >= Duration::from_secs(30));
        if changed || silent_long_enough || repeat {
            let (buffered, start_ms, muted, volume) = input.diagnostic_buffer();
            log::info!("Audio de app {name} (PID {id}): {state:?}; muestras={}, señal WASAPI={}, señal mezclada={}, búfer={} muestras, inicio={start_ms:?} ms, sello={} ms, silencio={}, volumen={volume:.2}",
                input.is_live(), raw_signal, input.has_recent_mixed_signal(now_ns), buffered,
                stamp_lag_ms.load(Ordering::Relaxed), muted);
            self.last_log = Some(now);
        }
        // La primera observación de silencio se registra tras cinco segundos;
        // antes de eso no se marca como cambio de estado.
        if self.last.is_some() || state == SignalState::Mixed || silent_long_enough {
            self.last = Some(state);
        }
        // Señal real llega por WASAPI, pero el mezclador no la consume.
        // Reanclar sólo esta entrada tras dos segundos; no reiniciar WASAPI
        // durante pausas normales, donde la fuente entrega silencio.
        if self.should_reanchor(state, now) {
            let (buffered, start_ms, _, _) = input.diagnostic_buffer();
            log::warn!("Audio de app {name} (PID {id}): señal sin mezclar durante 2 s; reanclando reloj y búfer ({} muestras, inicio={start_ms:?} ms, sello={} ms)",
                buffered, stamp_lag_ms.load(Ordering::Relaxed));
            reanchor.store(true, Ordering::Release);
        }
    }
}

struct Shared {
    mixer: Weak<Mixer>,
    want: Mutex<Want>,
    groups: Mutex<HashMap<Group, HashMap<u32, Stream>>>,
    tags: Mutex<Tags>,
    /// Flujos que se están abriendo (ver `sync`).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    opening: Mutex<HashSet<u32>>,
    /// Flujos cuyo fallo ya se anotó en el registro.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    warned: Mutex<HashSet<u32>>,
    /// Último fallo de cada flujo: limita los reintentos de apertura.
    failed_at: Mutex<HashMap<u32, Instant>>,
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
            tags: Mutex::default(),
            opening: Mutex::default(),
            warned: Mutex::default(),
            failed_at: Mutex::default(),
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
        let want = {
            let mut tags = self.shared.tags.lock();
            assign_tags(&mut tags, &audio.apps);
            Want::new(audio, &tags.by_app)
        };
        for (group, streams) in self.shared.groups.lock().iter() {
            for stream in streams.values() {
                want.configure(*group, &stream.input);
            }
        }
        *self.shared.want.lock() = want;
        if let Some(wake) = self.wake.lock().as_ref() {
            let _ = wake.send(());
        }
    }

    /// Etiqueta de canal de una app de los ajustes (0 si no tiene canal).
    pub fn channel_tag(&self, app_id: u64) -> u8 {
        self.shared.tags.lock().by_app.get(&app_id).copied().unwrap_or(0)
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
    shared.failed_at.lock().retain(|id, _| *id == 0 || streams.iter().any(|s| s.id == *id));
    let mut to_open: Vec<(Group, u32, Open)> = Vec::new();
    {
        let mut groups = shared.groups.lock();
        groups.retain(|group, _| desired.contains_key(group));
        let opening = shared.opening.lock();
        for (group, wanted) in &desired {
            let open = groups.entry(*group).or_default();
            // Fuera las que ya no suenan o se cortaron.
            open.retain(|id, stream| {
                if stream.capture.failed() {
                    shared.failed_at.lock().insert(*id, Instant::now());
                    return false;
                }
                wanted.iter().any(|(w, _)| w == id)
            });
            #[cfg(windows)]
            if let Group::App(app_id) = group {
                if let Some(app) = want.apps.iter().find(|app| app.id == *app_id && !app.muted) {
                    for (id, stream) in open.iter_mut() {
                        stream.trace.report(*id, &app.app, &stream.input, &stream.raw_signal_ns, &stream.stamp_lag_ms, &stream.reanchor);
                    }
                }
            }
            for (id, how) in wanted {
                let cooling_down = shared.failed_at.lock().get(id).is_some_and(|at| at.elapsed() < FAILED_RETRY);
                if !open.contains_key(id) && !opening.contains(id) && !cooling_down {
                    to_open.push((*group, *id, how.clone()));
                }
            }
        }
    }
    for (group, id, how) in to_open {
        shared.opening.lock().insert(id);
        let input = Arc::new(AudioInput::default());
        let sink = input.clone();
        let clock = Mutex::new(CaptureClock::default());
        #[cfg(windows)]
        let raw_signal_ns = Arc::new(AtomicU64::new(0));
        #[cfg(windows)]
        let raw_signal_for_callback = raw_signal_ns.clone();
        #[cfg(windows)]
        let stamp_lag_ms = Arc::new(AtomicI64::new(0));
        #[cfg(windows)]
        let stamp_lag_for_callback = stamp_lag_ms.clone();
        #[cfg(windows)]
        let reanchor = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        let reanchor_for_callback = reanchor.clone();
        let push = move |samples: &[f32], pts: Option<Duration>| {
            #[cfg(windows)]
            if reanchor_for_callback.swap(false, Ordering::AcqRel) {
                *clock.lock() = CaptureClock::default();
                sink.clear();
            }
            #[cfg(windows)]
            if samples.iter().any(|sample| sample.abs() > 0.001) {
                raw_signal_for_callback.store(super::sys::now_ns(), Ordering::Relaxed);
            }
            let arrival = Instant::now();
            let at = clock.lock().stamp(pts, samples.len() / 2, arrival);
            #[cfg(windows)]
            {
                let frames = samples.len() as u64 / 2;
                let expected = arrival.checked_sub(Duration::from_nanos(frames * 1_000_000_000 / 48_000)).unwrap_or(arrival);
                let lag = if expected >= at { expected.duration_since(at).as_millis() as i64 } else { -(at.duration_since(expected).as_millis() as i64) };
                stamp_lag_for_callback.store(lag, Ordering::Relaxed);
            }
            sink.push_interleaved(samples, 2, Some(at));
        };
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
                    shared.failed_at.lock().remove(&id);
                    // Con el volumen de ahora, no el de cuando empezó a abrirse.
                    shared.want.lock().configure(group, &input);
                    mixer.add_input(&input);
                    shared.groups.lock().entry(group).or_default().insert(id, Stream {
                        input,
                        capture,
                        #[cfg(windows)]
                        raw_signal_ns,
                        #[cfg(windows)]
                        stamp_lag_ms,
                        #[cfg(windows)]
                        reanchor,
                        #[cfg(windows)]
                        trace: AudioTrace::new(),
                    });
                }
                Err(e) => {
                    shared.failed_at.lock().insert(id, Instant::now());
                    if shared.warned.lock().insert(id) {
                        log::warn!("No se pudo abrir el audio de la app ({how:?}): {e}");
                    }
                }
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
    for app in want.apps.iter().filter(|app| !app.muted) {
        let matching = streams.iter().filter(|s| s.app == app.app).map(|s| (s.id, Open::App(s.clone())));
        desired.insert(Group::App(app.id), matching.collect());
    }
    if want.system.is_some_and(|(_, muted)| !muted) {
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

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn muted_channels_do_not_open_wasapi_captures() {
        let want = Want {
            apps: vec![
                AppAudio { id: 1, app: "chrome".into(), muted: true, ..AppAudio::default() },
                AppAudio { id: 2, app: "msedge".into(), muted: false, ..AppAudio::default() },
            ],
            system: Some((1.0, true)),
            ..Want::default()
        };
        let streams = [
            AppStream { id: 10, app: "chrome".into(), name: "Chrome".into() },
            AppStream { id: 20, app: "msedge".into(), name: "Edge".into() },
        ];
        let wanted = desired(&want, &streams);
        assert_eq!(wanted.len(), 1);
        assert_eq!(wanted[&Group::App(2)][0].0, 20);
    }

    #[test]
    fn reanchors_only_persistent_signal_that_does_not_reach_the_mix() {
        let mut trace = AudioTrace::new();
        let t = Instant::now();
        assert!(!trace.should_reanchor(SignalState::SilentSamples, t));
        assert!(!trace.should_reanchor(SignalState::RawNotMixed, t + Duration::from_secs(1)));
        assert!(!trace.should_reanchor(SignalState::RawNotMixed, t + Duration::from_secs(2)));
        assert!(trace.should_reanchor(SignalState::RawNotMixed, t + Duration::from_secs(3)));
        assert!(!trace.should_reanchor(SignalState::RawNotMixed, t + Duration::from_secs(6)));
        assert!(!trace.should_reanchor(SignalState::Mixed, t + Duration::from_secs(7)));
        assert!(!trace.should_reanchor(SignalState::RawNotMixed, t + Duration::from_secs(12)));
        assert!(trace.should_reanchor(SignalState::RawNotMixed, t + Duration::from_secs(14)));
    }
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
            ..Want::default()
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

    #[test]
    fn routes_reach_every_stream_of_a_channel() {
        let mut audio = AudioSettings { system_enabled: true, ..AudioSettings::default() };
        audio.apps.push(AppAudio { id: 7, app: "spotify".into(), name: "Spotify".into(), ..AppAudio::default() });
        audio.apps[0].routes.record = false;
        audio.apps[0].volume = 0.5;
        let mut tags = Tags::default();
        assign_tags(&mut tags, &audio.apps);
        let want = Want::new(&audio, &tags.by_app);
        let (a, b, c) = (AudioInput::default(), AudioInput::default(), AudioInput::default());
        want.configure(Group::App(7), &a);
        want.configure(Group::App(7), &b);
        want.configure(Group::System, &c);
        for input in [&a, &b] {
            assert_eq!(input.routes(), (true, false), "todo el canal sale sólo en el directo");
            assert_eq!(input.channel(), CHANNEL_FIRST_APP);
            assert_eq!(input.volume(), 0.5);
        }
        assert_eq!(c.routes(), (true, true));
        assert_eq!(c.channel(), CHANNEL_SYSTEM);
    }

    #[test]
    fn channel_tags_survive_removing_another_app() {
        let app = |id| AppAudio { id, app: format!("app{id}"), ..AppAudio::default() };
        let mut tags = Tags::default();
        assign_tags(&mut tags, &[app(7), app(9)]);
        assert_eq!((tags.by_app[&7], tags.by_app[&9]), (CHANNEL_FIRST_APP, CHANNEL_FIRST_APP + 1));
        assign_tags(&mut tags, &[app(9)]);
        assert_eq!(tags.by_app.get(&7), None);
        assert_eq!(tags.by_app[&9], CHANNEL_FIRST_APP + 1, "la otra app conserva su pista");
        // En mitad de una grabación, la pista de la app quitada sigue en el
        // archivo: una app nueva nunca hereda su etiqueta.
        assign_tags(&mut tags, &[app(9), app(11)]);
        assert_eq!(tags.by_app[&11], CHANNEL_FIRST_APP + 2, "una etiqueta no se reutiliza");
    }
}
