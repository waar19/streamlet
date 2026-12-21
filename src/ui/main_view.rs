//! Ventana principal: barra superior, preview interactivo y paneles inferiores.
//!
//! El preview vive en su propia vista: sólo ella se repinta a 30/60 fps; el
//! resto de la ventana queda cacheado y no consume CPU mientras no cambie.

use super::clipboard::{self, Clip};
use super::dialogs;
use super::history::{self, History};
use super::palette;
use super::settings;
use super::chat::Chat;
use super::live_panel::LivePanel;
use super::meters::{self, Meters};
use super::twitch::Twitch;
use super::youtube::YouTube;
use super::kick::Kick;
use super::{CopyItem, PasteItem, Redo, SaveClip, SaveShort, StudioGoLive, Undo};
use super::{
    AppIcon, BringForward, BringToFront, DeleteSelected, FitToCanvas, SendBackward, SendToBack, NudgeDown, NudgeLeft, NudgeRight, NudgeUp, OpenSettings, ShowAbout, ToggleRecord,
    ToggleStream, ToggleMic, ToggleChatPanel, ChatZoomIn, ChatZoomOut, format_bytes, format_clock, steady,
};
use super::{Scene1, Scene2, Scene3, Scene4, Scene5, Scene6, Scene7, Scene8, Scene9};
use crate::config::{
    AppAudio, Routes, Arrange, Canvas, Config, Countdown, CountdownState, CountdownStyle, Crop, Destination, MouseAction, MouseBinding, Platform,
    Rect, Scene, Source,
    FRAME_RATES, SourceKind, TRANSITION_DURATIONS, TransitionKind, now_ms,
};
use crate::engine::clip::{ClipKind, TAKE_SECONDS, clip_file_name};
use crate::engine::compositor;
use crate::engine::devices::{self, DeviceInfo, ShareableContent};
use crate::engine::enhanced::EnhancedState;
use crate::engine::{ClipState, DestState, DestStats, Engine, FrameHealth, Stats};
use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{
    ResizablePanel, ResizablePanelEvent, ResizableState, h_resizable, resizable_panel, resize_handle,
};
use gpui_kit::base::{InteractiveElementExt as _, ResizeHandleRenderer, ResizeHandleState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, TitleBar,
    WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use arrayvec::ArrayVec;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// `MIDULIVE_DEBUG_UI`: traza ticks y repintados del preview. Se lee una vez
/// (consultar el entorno en cada frame toma un cerrojo global y reserva memoria).
fn debug_ui() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("MIDULIVE_DEBUG_UI").is_some());
    *ON
}

/// Altura por defecto del panel inferior (sin la barra de estado).
const DOCK_HEIGHT: f32 = 268.;
const DOCK_MIN_HEIGHT: f32 = 160.;
/// Lo mínimo que se deja al preview al agrandar el panel inferior.
const PREVIEW_MIN_HEIGHT: f32 = 140.;
const STATUS_HEIGHT: f32 = 28.;
pub(crate) const TOP_HEIGHT: f32 = 40.;
const STAGE_PADDING: f32 = 18.;
const HANDLE: f32 = 9.;

// Bordes que mueve un tirador (máscara de bits).
pub(super) const LEFT: u8 = 1;
pub(super) const TOP: u8 = 2;
pub(super) const RIGHT: u8 = 4;
pub(super) const BOTTOM: u8 = 8;

/// Recorte y caja resultantes de arrastrar los bordes `edges` de una fuente de
/// tamaño original `native` un desplazamiento `delta` en píxeles de lienzo.
pub(super) fn drag_crop(edges: u8, delta: (f32, f32), native: (f32, f32), rect: Rect, crop: Crop) -> (Rect, Crop) {
    // El recorte va en píxeles originales: se convierte con la escala de la fuente.
    let (_, scale) = crate::config::contain(rect, crop.visible(native));
    let (ux, uy) = (delta.0 / scale.max(1e-6), delta.1 / scale.max(1e-6));
    let start = crop.clamped(native);
    let mut next = start;
    // Cada borde arrastrado choca contra el opuesto, que no se mueve.
    let room = |fixed: f32, size: f32| (size - fixed - crate::config::MIN_VISIBLE).max(0.);
    if edges & LEFT != 0 {
        next.left = (start.left + ux).clamp(0., room(start.right, native.0));
    }
    if edges & RIGHT != 0 {
        next.right = (start.right - ux).clamp(0., room(start.left, native.0));
    }
    if edges & TOP != 0 {
        next.top = (start.top + uy).clamp(0., room(start.bottom, native.1));
    }
    if edges & BOTTOM != 0 {
        next.bottom = (start.bottom - uy).clamp(0., room(start.top, native.1));
    }
    let next = next.clamped(native);
    (start.recrop_rect(next, rect, native), next)
}

/// Tiradores de la caja de selección: posición y bordes que arrastran.
/// Las esquinas van primero para que ganen si se solapan con un lateral.
fn handles((x, y, w, h): Rect) -> [((f32, f32), u8); 8] {
    [
        ((x, y), LEFT | TOP),
        ((x + w, y), RIGHT | TOP),
        ((x, y + h), LEFT | BOTTOM),
        ((x + w, y + h), RIGHT | BOTTOM),
        ((x + w / 2., y), TOP),
        ((x + w / 2., y + h), BOTTOM),
        ((x, y + h / 2.), LEFT),
        ((x + w, y + h / 2.), RIGHT),
    ]
}

/// La zona de los tiradores en píxeles de pantalla, relativa al origen del
/// lienzo `rect`: el escenario `container` menos medio tirador por lado.
struct HandleArea(Rect);

impl HandleArea {
    fn map_scale(self, scale: f32) -> Rect {
        let (x, y, w, h) = self.0;
        (x * scale, y * scale, w * scale, h * scale)
    }
}

fn handle_area_px(container: Bounds<Pixels>, rect: Bounds<Pixels>) -> HandleArea {
    let inset = HANDLE;
    let x: f32 = (container.origin.x - rect.origin.x).into();
    let y: f32 = (container.origin.y - rect.origin.y).into();
    let (w, h): (f32, f32) = (container.size.width.into(), container.size.height.into());
    HandleArea((x + inset, y + inset, (w - 2. * inset).max(0.), (h - 2. * inset).max(0.)))
}

/// Los tiradores de `rect`, sin salirse de `area` (la parte del preview que se
/// ve): los de una fuente mucho mayor que el lienzo quedan en su borde, donde
/// se pueden agarrar. Arrastrarlos mueve el lado de verdad.
pub(super) fn handles_within(rect: Rect, area: Option<Rect>) -> [((f32, f32), u8); 8] {
    let mut all = handles(rect);
    if let Some((ax, ay, aw, ah)) = area {
        for ((hx, hy), _) in &mut all {
            *hx = hx.clamp(ax, ax + aw.max(0.));
            *hy = hy.clamp(ay, ay + ah.max(0.));
        }
    }
    all
}

#[derive(Clone, Copy, PartialEq)]
enum DragKind {
    Move,
    /// Escala la fuente desde los bordes indicados.
    Resize(u8),
    /// Recorta la fuente (de tamaño original conocido) por los bordes indicados.
    Crop(u8, (f32, f32)),
}

struct Drag {
    id: u64,
    kind: DragKind,
    start_mouse: (f32, f32),
    start_rect: Rect,
    start_crop: Crop,
}

/// La comprobación de que Kick te ve en directo.
struct KickWatch {
    live: crate::kick::live::LiveWatch,
    next: Instant,
    busy: bool,
}

/// Estado de la aplicación y toda la lógica de edición. No es una vista.
pub struct MainView {
    pub config: Config,
    pub engine: Engine,
    pub selected: Option<u64>,
    pub stats: Stats,
    /// Micrófonos conectados y el predeterminado del sistema (se refrescan cada segundo).
    pub mics: Vec<DeviceInfo>,
    pub default_mic: Option<DeviceInfo>,
    /// Ya llegó el primer sondeo de dispositivos (fuera de macOS tarda unos
    /// segundos al abrir la app: GStreamer se prepara).
    pub devices_ready: bool,
    drag: Option<Drag>,
    dirty: bool,
    /// Ya se avisó en el chat de que falta el canal de Kick (hasta que se ponga
    /// o se desactive Kick).
    kick_channel_hint: bool,
    /// En directo a Kick: comprueba que Kick te ve en directo.
    kick_watch: Option<KickWatch>,
    /// La calidad con la que salió el directo en curso.
    live_plan: Option<crate::setup::recommend::StreamPlan>,
    /// Ya se avisó de que la subida no da para esa calidad.
    link_hint: bool,
    /// «Subir calidad» o «Bajar calidad» que se ofrece en Controles (se
    /// recalcula cada segundo de directo).
    quality_offer: Option<QualityChange>,
    /// Versiones nuevas en GitHub (Windows): avisa y actualiza.
    updater: super::updates::Updater,
    /// Subida guardada al empezar el directo: lo aprendido en él la baja
    /// como mucho a la mitad de esta (ver `upload_to_save`).
    upload_at_start: Option<u32>,
    upload_route_at_start: Vec<u64>,
    /// «Medir subida» en Ajustes → Salida → Red.
    upload_test: UploadTest,
    /// Para la medición en curso (al empezar a emitir o al pedir otra).
    upload_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Hay un guardado en segundo plano en curso: el siguiente espera a que
    /// acabe, para que uno antiguo nunca quede escrito encima de otro más nuevo.
    saving: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Micros y predeterminado leídos en segundo plano (ver `tick`), y si hay
    /// una lectura en curso.
    device_probe: std::sync::Arc<parking_lot::Mutex<Option<(Vec<DeviceInfo>, Option<DeviceInfo>)>>>,
    probing: std::sync::Arc<std::sync::atomic::AtomicBool>,
    save_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    save_ok: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Guardados fallidos seguidos (se avisa en el primero).
    save_failures: u32,
    pub(super) enumerating_devices: bool,
    mic_slider: Entity<SliderState>,
    system_slider: Entity<SliderState>,
    /// Volumen de cada canal de app del mezclador (ver `sync_app_sliders`).
    pub(crate) app_sliders: HashMap<u64, (Entity<SliderState>, Subscription)>,
    /// La grabación en curso la empezó el directo («Grabar también cada directo»):
    /// se guarda al terminarlo.
    record_by_stream: bool,
    /// Ventana principal: avisos que no nacen de un clic (botones del ratón).
    pub(super) window: Option<AnyWindowHandle>,
    history: History,
    /// Pantallas conectadas en la última comprobación (`sync_displays`).
    displays_seen: Vec<u32>,
    pub(crate) clipboard: Option<Clip>,
    /// Panel con el que se interactuó por última vez: decide qué copia ⌘C.
    target: EditTarget,
    /// Cuentas atrás de todas las escenas y si se ven ahora mismo.
    countdowns_shown: HashMap<u64, bool>,
    /// Chat combinado de Twitch y YouTube.
    pub chat: Entity<Chat>,
    /// Sesión de Twitch: inicio de sesión, chat e información del canal.
    pub twitch: Entity<Twitch>,
    /// Sesión de YouTube: inicio de sesión y chat.
    pub youtube: Entity<YouTube>,
    pub kick: Entity<Kick>,
    /// Mensaje del chat que se muestra ahora en el directo.
    pub chat_highlight: Option<crate::config::ChatHighlight>,
    /// Lienzo que se edita en el preview (ver `editing_canvas`).
    pub editing: Canvas,
    /// Espectadores en directo según cada plataforma (`None`: sin dato).
    pub viewers: Viewers,
    /// Se notifica cada segundo (CPU, memoria y fps de la barra de estado). El
    /// resto de vistas sólo se repinta si cambia algo más (ver `tick`).
    pub ticker: Entity<Ticker>,
    /// Se notifica al arrastrar en el preview: sólo cambia el recuadro de la
    /// selección, así que no hace falta reconstruir el resto de la ventana.
    pub preview_signal: Entity<Ticker>,
    /// En directo, cada segundo: reloj, kbps y estado de los destinos. Sólo la
    /// observan las vistas que los muestran; el resto de la ventana no se rehace.
    pub live_signal: Entity<Ticker>,
    /// Al arrastrar el volumen del mezclador: sólo repinta la columna del mezclador.
    pub audio_signal: Entity<Ticker>,
    /// Cuentas atrás en marcha en el último tick: al terminar una cambia su botón.
    running_countdowns: Vec<u64>,
    /// Por qué se pierden imágenes en directo (ver `strain`).
    strain: super::strain::StrainWatch,
    /// Captura de los botones extra del ratón; se crea al asignar el primero.
    mouse_hook: Option<::platform::input::MouseButtonHook>,
    /// Modo estudio: la escena en directo (programa). La activa
    /// (`config.active_scene`) es la que se prepara y edita en el preview.
    pub studio_program: Option<u64>,
    /// Atajos con la app en segundo plano (Ajustes → General), si están activados.
    global_shortcuts: Option<::platform::global_shortcuts::GlobalShortcuts>,
    /// Por qué no se pudieron poner los atajos globales.
    pub global_shortcuts_error: Option<String>,
    /// Ajustes → Ratón espera a que se pulse el botón que se va a asignar.
    pub mouse_learning: bool,
    /// Clip y short empezados a mano: desde cuándo, y la tarea que cada
    /// segundo repinta su contador y los para a los `TAKE_SECONDS`.
    takes: [Option<(Instant, Task<()>)>; 2],
    /// Escena en pantalla y la anterior, para «volver a la escena de antes».
    scene_now: u64,
    scene_before: Option<u64>,
    _subs: Vec<Subscription>,
}

/// Señal sin estado: de un segundo para la barra de estado o de arrastre para el preview.
pub struct Ticker;

/// Espectadores en directo que informan Twitch y YouTube.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Viewers {
    pub twitch: Option<u64>,
    pub youtube: Option<u64>,
}


#[derive(Clone, Copy, PartialEq, Eq)]
enum EditTarget {
    Scenes,
    Sources,
}

impl MainView {
    fn new(config: Config, engine: Engine, cx: &mut Context<Self>) -> Self {
        let mic_slider =
            cx.new(|_| SliderState::new().min(0.).max(1.5).step(0.01).default_value(config.audio.mic_volume));
        let system_slider =
            cx.new(|_| SliderState::new().min(0.).max(1.5).step(0.01).default_value(config.audio.system_volume));
        let subs = vec![
            cx.subscribe(&mic_slider, |this: &mut Self, _, ev: &SliderEvent, cx| match ev {
                SliderEvent::Change(v) => {
                    this.config.audio.mic_volume = v.start();
                    this.audio_volume_dragging(cx);
                }
                SliderEvent::Release(v) => {
                    this.config.audio.mic_volume = v.start();
                    this.audio_changed(cx);
                }
            }),
            cx.subscribe(&system_slider, |this: &mut Self, _, ev: &SliderEvent, cx| match ev {
                SliderEvent::Change(v) => {
                    this.config.audio.system_volume = v.start();
                    this.audio_volume_dragging(cx);
                }
                SliderEvent::Release(v) => {
                    this.config.audio.system_volume = v.start();
                    this.audio_changed(cx);
                }
            }),
        ];

        // Estadísticas, dispositivos de audio y guardado (1 Hz). Los vúmetros van aparte (`meters`).
        cx.spawn(async move |this, cx| {
            let mut tick = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                tick += 1;
                if debug_ui() {
                    eprintln!("[ui] tick {tick}");
                }
                if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        let active_scene = config.active_scene;
        let history = History::new(&config.scenes, config.active_scene);
        let countdowns_shown = countdowns_shown(&config);
        let weak = cx.weak_entity();
        let chat = cx.new(|cx| Chat::new(weak.clone(), engine.clone(), &config.ui, cx));
        let twitch = cx.new(|_| Twitch::new(weak.clone(), chat.clone()));
        let youtube = cx.new(|_| YouTube::new(weak.clone(), chat.clone()));
        let kick = cx.new(|_| Kick::new(weak, chat.clone()));
        let ticker = cx.new(|_| Ticker);
        let preview_signal = cx.new(|_| Ticker);
        let live_signal = cx.new(|_| Ticker);
        let audio_signal = cx.new(|_| Ticker);
        let mut this = Self {
            config,
            engine,
            selected: None,
            stats: Stats::default(),
            // Fuera de macOS, listar micrófonos inicia GStreamer: la primera vez
            // escanea todos sus plugins (minutos en Windows con el antivirus) y la
            // ventana se quedaba transparente hasta entonces. La lista llega del
            // sondeo en segundo plano que se lanza al final de `new`.
            #[cfg(target_os = "macos")]
            mics: devices::list_microphones(),
            #[cfg(target_os = "macos")]
            default_mic: devices::default_microphone(),
            #[cfg(not(target_os = "macos"))]
            mics: Vec::new(),
            #[cfg(not(target_os = "macos"))]
            default_mic: None,
            devices_ready: cfg!(target_os = "macos"),
            drag: None,
            dirty: false,
            kick_channel_hint: false,
            kick_watch: None,
            live_plan: None,
            link_hint: false,
            upload_at_start: None,
            upload_route_at_start: Vec::new(),
            quality_offer: None,
            updater: super::updates::Updater::start(),
            upload_test: UploadTest::Idle,
            upload_stop: None,
            saving: Default::default(),
            device_probe: Default::default(),
            probing: Default::default(),
            save_failed: Default::default(),
            save_ok: Default::default(),
            save_failures: 0,
            enumerating_devices: false,
            mic_slider,
            system_slider,
            app_sliders: HashMap::new(),
            record_by_stream: false,
            window: None,
            history,
            displays_seen: Vec::new(),
            clipboard: None,
            target: EditTarget::Sources,
            countdowns_shown,
            chat,
            twitch,
            youtube,
            kick,
            chat_highlight: None,
            editing: Canvas::Main,
            viewers: Viewers::default(),
            ticker,
            preview_signal,
            live_signal,
            audio_signal,
            running_countdowns: Vec::new(),
            strain: Default::default(),
            mouse_hook: None,
            studio_program: None,
            global_shortcuts: None,
            global_shortcuts_error: None,
            mouse_learning: false,
            takes: [None, None],
            scene_now: active_scene,
            scene_before: None,
            _subs: subs,
        };
        this.engine.set_preview_canvases(this.shown_canvases());
        this.apply_mouse_buttons(cx);
        this.sync_app_sliders(cx);
        #[cfg(not(target_os = "macos"))]
        this.probe_devices(cx);
        this
    }

    /// Consulta los dispositivos de audio en segundo plano: AVFoundation puede
    /// tardar mientras se conecta uno (Bluetooth, USB) y GStreamer, la primera
    /// vez, mientras escanea sus plugins; en el hilo de la interfaz congelarían
    /// la ventana. Lo leído llega en el siguiente tick.
    fn probe_devices(&self, cx: &mut Context<Self>) {
        if self.probing.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let (engine, slot, probing) = (self.engine.clone(), self.device_probe.clone(), self.probing.clone());
        cx.background_spawn(async move {
            ::platform::autoreleasepool(|| {
                // Sigue al micro elegido cuando se enchufa y vuelve al predeterminado si se desenchufa.
                engine.check_audio_devices();
                *slot.lock() = Some((devices::list_microphones(), devices::default_microphone()));
            });
            probing.store(false, std::sync::atomic::Ordering::Release);
        })
        .detach();
    }

    pub(super) fn tick(&mut self, cx: &mut Context<Self>) {
        self.sync_displays(cx);
        let stats = self.engine.stats();
        let probed = self.device_probe.lock().take();
        let first_probe = probed.is_some() && !self.devices_ready;
        self.devices_ready |= probed.is_some();
        let (mics, default_mic) = probed.unwrap_or_else(|| (self.mics.clone(), self.default_mic.clone()));
        self.probe_devices(cx);
        let running = self.running_countdowns();
        // En directo cambian cada segundo el reloj, los kbps y el estado de los
        // destinos: sólo se rehacen las vistas que los muestran (`live_signal`).
        // La barra de estado (CPU, memoria, fps) sigue a `ticker`. El resto de
        // la ventana sólo al empezar o terminar el directo o si cambia otra cosa.
        let live = stats.streaming || stats.recording || self.stats.streaming || self.stats.recording;
        for (id, alert) in dest_alerts(&self.stats.dests, &stats.dests) {
            let name = self.config.destinations.iter().find(|d| d.id == id).map_or_else(|| tr("Un destino", "A destination").to_string(), |d| d.name.clone());
            self.toast(dest_alert_notification(&name, alert), cx);
        }
        for (cause, loss) in self.strain.update(Instant::now(), &stats) {
            log::warn!("Se pierden imágenes: {cause:?} ({} de {} en {} s)", loss.lost, loss.of, loss.secs);
            self.toast(strain_notification(cause, loss, &stats), cx);
        }
        if stats.streaming {
            self.learn_link(cx);
            self.update_quality_offer();
        }
        if let Some(notification) = self.updater.tick(live) {
            self.toast(notification, cx);
        }
        let changed = first_probe
            || stats.streaming != self.stats.streaming
            || stats.recording != self.stats.recording
            || stats.frames_failed != self.stats.frames_failed
            || mics != self.mics
            || default_mic != self.default_mic
            || running != self.running_countdowns;
        self.stats = stats;
        self.mics = mics;
        self.default_mic = default_mic;
        self.running_countdowns = running;
        if self.save_failed.swap(false, std::sync::atomic::Ordering::AcqRel) {
            self.save_failures += 1;
            // Se reintenta un par de veces; después, sólo con el siguiente cambio.
            self.dirty |= self.save_failures < 3;
            if self.save_failures == 1 {
                self.toast(
                    Notification::error(tr(
                        "Los cambios no se están guardando: revisa que haya espacio y permiso de escritura en la carpeta de ajustes.",
                        "Changes aren't being saved: check there's free space and write permission in the settings folder.",
                    ))
                    .title(tr("No se pudieron guardar los ajustes", "Couldn't save the settings"))
                    .autohide(false),
                    cx,
                );
            }
        } else if self.save_ok.swap(false, std::sync::atomic::Ordering::AcqRel) {
            self.save_failures = 0;
        }
        if self.dirty && !self.saving.swap(true, std::sync::atomic::Ordering::AcqRel) {
            self.dirty = false;
            let config = self.config.clone();
            let seq = crate::config::next_save_seq();
            let saving = self.saving.clone();
            let save_failed = self.save_failed.clone();
            let save_ok = self.save_ok.clone();
            cx.background_spawn(async move {
                if let Err(e) = config.save_seq(seq) {
                    log::warn!("No se pudo guardar la configuración: {e}");
                    save_failed.store(true, std::sync::atomic::Ordering::Release);
                } else {
                    save_ok.store(true, std::sync::atomic::Ordering::Release);
                }
                saving.store(false, std::sync::atomic::Ordering::Release);
            })
            .detach();
        }
        self.sync_chats(cx);
        self.watch_kick(cx);
        if changed {
            cx.notify();
        } else if live {
            self.live_signal.update(cx, |_, cx| cx.notify());
        }
        self.ticker.update(cx, |_, cx| cx.notify());
    }

    /// Ids de las cuentas atrás que siguen en marcha (en todas las escenas).
    fn running_countdowns(&self) -> Vec<u64> {
        let now = now_ms();
        self.config
            .scenes
            .iter()
            .flat_map(|scene| &scene.sources)
            .filter(|s| matches!(&s.kind, SourceKind::Countdown(c) if c.is_running(now)))
            .map(|s| s.id)
            .collect()
    }

    /// Tamaño del lienzo que se edita.
    pub fn canvas(&self) -> (u32, u32) {
        self.config.canvas_size(self.editing_canvas())
    }

    /// Lienzo que se edita: uno de los que se ven en el preview.
    pub fn editing_canvas(&self) -> Canvas {
        let shown = self.shown_canvases();
        if shown.contains(&self.editing) { self.editing } else { shown[0] }
    }

    /// Lienzos que se ven en el preview, en orden: el vertical sólo si está
    /// activado, y nunca ninguno.
    pub fn shown_canvases(&self) -> &'static [Canvas] {
        let hidden = &self.config.ui.hidden_canvases;
        if !self.config.vertical.enabled {
            return &[Canvas::Main];
        }
        match (hidden.contains(&Canvas::Main), hidden.contains(&Canvas::Vertical)) {
            (true, false) => &[Canvas::Vertical],
            (false, true) => &[Canvas::Main],
            _ => &Canvas::ALL,
        }
    }

    /// Lienzos visibles con su tamaño, tal como los reparte el preview.
    fn shown_canvas_sizes(&self) -> ArrayVec<(Canvas, (u32, u32)), 2> {
        self.shown_canvases().iter().map(|&c| (c, self.config.canvas_size(c))).collect()
    }

    /// Cambia el lienzo que se edita (sólo entre los que se ven).
    pub fn set_editing(&mut self, canvas: Canvas, cx: &mut Context<Self>) {
        if self.editing_canvas() != canvas && self.shown_canvases().contains(&canvas) {
            self.editing = canvas;
            self.drag = None;
            cx.notify();
        }
    }

    /// Muestra u oculta un lienzo en el preview. Siempre queda al menos uno y
    /// el que se muestra pasa a ser el que se edita.
    pub fn toggle_canvas_shown(&mut self, canvas: Canvas, cx: &mut Context<Self>) {
        if !self.config.vertical.enabled {
            return;
        }
        let shown = self.shown_canvases();
        let hidden = &mut self.config.ui.hidden_canvases;
        if shown.contains(&canvas) {
            if shown.len() == 1 {
                return;
            }
            hidden.push(canvas);
        } else {
            hidden.retain(|c| *c != canvas);
            self.editing = canvas;
        }
        self.drag = None;
        self.engine.set_preview_canvases(self.shown_canvases());
        self.settings_changed(cx);
    }

    /// Tras cambiar los ajustes del lienzo vertical: da posición vertical a las
    /// fuentes que no la tengan y avisa al motor.
    pub fn vertical_changed(&mut self, cx: &mut Context<Self>) {
        // Antes que `set_vertical`: con su búfer de shorts abierto, el lienzo sigue en uso.
        self.engine.sync_clip_buffers(&self.config);
        let vertical = &self.config.vertical;
        self.engine.set_vertical(vertical.enabled.then_some((vertical.width, vertical.height)));
        if vertical.enabled {
            self.config.ensure_vertical_layouts();
            self.send_scene();
        }
        self.engine.set_preview_canvases(self.shown_canvases());
        self.drag = None;
        self.dirty = true;
        cx.notify();
    }

    /// Enciende o apaga el lienzo vertical. Al encenderlo, Instagram y TikTok
    /// pasan a él; al apagarlo, se desactivan los destinos que sólo tienen
    /// sentido en vertical (como una segunda señal de YouTube).
    pub fn set_vertical_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.vertical.enabled = on;
        for dest in self.config.destinations.iter_mut() {
            if on && dest.platform.is_vertical() {
                dest.canvas = Canvas::Vertical;
            }
            if !on && dest.needs_vertical() {
                dest.enabled = false;
            }
        }
        self.vertical_changed(cx);
    }

    /// Activa o desactiva un destino, también en pleno directo: se suma al
    /// momento y, para quitarlo, se pide confirmación. Un destino del lienzo
    /// vertical enciende ese lienzo.
    pub fn set_destination_enabled(&mut self, id: u64, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dest) = self.config.destinations.iter().find(|d| d.id == id).cloned() else { return };
        let streaming = self.engine.is_streaming();
        if on {
            if !dest.is_configured() {
                // Sin clave no se puede activar: se abre su configuración, desplegada.
                settings::open_destination(self, id, window, cx);
                return;
            }
            if dest.needs_vertical() && !self.config.vertical.enabled {
                self.set_vertical_enabled(true, cx);
            }
            self.set_dest_flag(id, true);
            if streaming && let Err(error) = self.engine.add_destination(&dest, &self.config) {
                self.set_dest_flag(id, false);
                window.push_notification(
                    Notification::error(format!("{error:#}"))
                        .title(trf!("No se pudo emitir a {}", "Couldn't stream to {}", dest.name)),
                    cx,
                );
            }
            self.engine.sync_clip_buffers(&self.config);
            self.stats = self.engine.stats();
            self.settings_changed(cx);
            return;
        }
        // Un destino que ya se dio por perdido no emite: se quita sin preguntar.
        let sending: Vec<u64> = if streaming {
            self.engine.stats().dests.iter().filter(|d| !matches!(d.state, Some(DestState::Failed(_)))).map(|d| d.id).collect()
        } else {
            Vec::new()
        };
        if !sending.contains(&id) {
            if streaming {
                self.engine.remove_destination(id);
                self.engine.sync_clip_buffers(&self.config);
                self.stats = self.engine.stats();
            }
            self.set_dest_flag(id, false);
            self.settings_changed(cx);
            return;
        }
        let last = sending.iter().all(|other| *other == id);
        let (title, detail, confirm) = if last {
            (
                tr("¿Detener la transmisión?", "Stop streaming?").to_string(),
                trf!("{} es el único destino en directo.", "{} is the only live destination.", dest.name),
                tr("Detener", "Stop"),
            )
        } else {
            (
                trf!("¿Dejar de emitir a {}?", "Stop streaming to {}?", dest.name),
                tr("El resto de destinos sigue en directo.", "The other destinations stay live.").to_string(),
                tr("Dejar de emitir", "Stop streaming"),
            )
        };
        let answer =
            window.prompt(PromptLevel::Warning, &title, Some(&detail), &[confirm, tr("Cancelar", "Cancel")], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update_in(cx, |m, window, cx| {
                m.set_dest_flag(id, false);
                if last && m.engine.is_streaming() {
                    m.toggle_stream(window, cx);
                } else {
                    m.engine.remove_destination(id);
                    m.engine.sync_clip_buffers(&m.config);
                    m.stats = m.engine.stats();
                }
                m.settings_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Si la grabación tuvo que pasar de HEVC a H.264, se dice una vez.
    fn warn_record_fallback(&self, cx: &mut App) {
        if self.engine.take_record_fallback() {
            self.toast(
                Notification::warning(tr(
                    "Este equipo no puede codificar HEVC: se graba en H.264. Puedes elegirlo en Ajustes → Grabación.",
                    "This computer can't encode HEVC: recording in H.264. You can pick it in Settings → Recording.",
                ))
                .title(tr("Grabando en H.264", "Recording in H.264")),
                cx,
            );
        }
        if self.engine.take_record_shared() {
            self.toast(
                Notification::info(tr(
                    "Sin codificador por hardware, una segunda codificación cargaría el procesador y podría cortar el directo: se graba lo mismo que se emite.",
                    "Without a hardware encoder, a second encode would load the processor and could stutter the stream: the recording is what you stream.",
                ))
                .title(tr("Grabando con la calidad del directo", "Recording at stream quality")),
                cx,
            );
        }
    }

    /// Vuelve a intentar un destino que se dio por perdido, sin parar el resto.
    pub fn retry_destination(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dest) = self.config.destinations.iter().find(|d| d.id == id).cloned() else { return };
        if !self.engine.is_streaming() {
            return;
        }
        self.engine.remove_destination(id);
        if let Err(error) = self.engine.add_destination(&dest, &self.config) {
            window.push_notification(
                Notification::error(format!("{error:#}")).title(trf!("No se pudo emitir a {}", "Couldn't stream to {}", dest.name)),
                cx,
            );
        }
        self.engine.sync_clip_buffers(&self.config);
        self.stats = self.engine.stats();
        cx.notify();
    }

    fn set_dest_flag(&mut self, id: u64, enabled: bool) {
        if let Some(dest) = self.config.destinations.iter_mut().find(|d| d.id == id) {
            dest.enabled = enabled && dest.is_configured();
        }
    }

    pub fn set_transition(&mut self, kind: Option<TransitionKind>, duration_ms: Option<u32>, cx: &mut Context<Self>) {
        if let Some(kind) = kind {
            self.config.transition.kind = kind;
        }
        if let Some(ms) = duration_ms {
            self.config.transition.duration_ms = ms;
        }
        self.engine.set_transition(self.config.transition);
        self.dirty = true;
        cx.notify();
    }

    pub fn set_viewers(&mut self, platform: Platform, count: Option<u64>, cx: &mut Context<Self>) {
        let slot = match platform {
            Platform::Twitch => &mut self.viewers.twitch,
            Platform::YouTube => &mut self.viewers.youtube,
            _ => return,
        };
        if *slot != count {
            *slot = count;
            cx.notify();
        }
    }

    pub fn is_live(&self) -> bool {
        self.engine.is_streaming() || self.engine.is_recording()
    }

    pub fn has_chat_accounts(&self) -> bool {
        self.config.twitch.is_some() || self.config.youtube.is_some() || self.config.kick_reading_channel().is_some()
    }

    pub fn toggle_chat_panel(&mut self, cx: &mut Context<Self>) {
        if self.has_chat_accounts() {
            self.config.ui.twitch_panel = !self.config.ui.twitch_panel;
            self.settings_changed(cx);
        }
    }

    /// Agranda (o reduce) la letra del chat.
    pub fn zoom_chat(&mut self, steps: i32, cx: &mut Context<Self>) {
        self.config.ui.chat_zoom = (self.config.ui.chat_zoom + steps).clamp(-3, 10);
        self.chat_look_changed(cx);
    }

    /// Tras cambiar el aspecto del chat en `config.ui`.
    pub fn chat_look_changed(&mut self, cx: &mut Context<Self>) {
        self.chat.update(cx, |c, cx| c.set_look(&self.config.ui, cx));
        self.settings_changed(cx);
    }

    /// Muestra (o quita) un mensaje del chat en el directo. Si la escena activa
    /// no tiene fuente «Chat individual», se añade una abajo a la izquierda.
    pub fn show_chat_highlight(&mut self, highlight: Option<crate::config::ChatHighlight>, cx: &mut Context<Self>) {
        self.engine.set_chat_highlight(highlight.clone());
        let missing =
            highlight.is_some() && !self.config.active_scene().sources.iter().any(|s| matches!(s.kind, SourceKind::Chat(_)));
        self.chat_highlight = highlight;
        if missing {
            let selected = self.selected;
            self.add_source(tr("Chat individual", "Chat message").into(), SourceKind::Chat(Default::default()), cx);
            // Que aparezca no debe quitar la selección con la que se estaba trabajando.
            self.selected = selected;
        }
        cx.notify();
    }

    // ----- cambios -----

    /// Tras modificar la escena activa: actualiza el motor, lo apunta en el
    /// historial de deshacer y marca para guardar.
    pub fn scene_changed(&mut self, cx: &mut Context<Self>) {
        self.note_scene_switch();
        self.countdowns_on_shown();
        self.history.record(&self.config.scenes, self.config.active_scene, true);
        self.engine.set_scenes(&self.config.scenes);
        self.send_scene();
        self.dirty = true;
        cx.notify();
    }

    /// Lleva al motor la escena en directo y, en modo estudio, la que se prepara.
    fn send_scene(&self) {
        let program = self.studio_program.and_then(|id| self.config.scenes.iter().find(|s| s.id == id));
        let Some(program) = program else {
            self.engine.set_scene(self.config.active_scene());
            self.engine.set_preview_scene(None);
            return;
        };
        self.engine.set_scene(program);
        let edited = self.config.active_scene();
        self.engine.set_preview_scene((edited.id != program.id).then_some(edited));
    }

    /// Activa o quita el modo estudio. Al quitarlo se queda la escena que
    /// está en directo.
    pub fn toggle_studio(&mut self, cx: &mut Context<Self>) {
        match self.studio_program.take() {
            None => self.studio_program = Some(self.config.active_scene),
            Some(program) if self.config.scenes.iter().any(|s| s.id == program) => {
                self.config.active_scene = program;
                self.selected = None;
            }
            Some(_) => {}
        }
        self.send_scene();
        self.dirty = true;
        cx.notify();
    }

    /// Modo estudio: la escena preparada pasa a directo, con la transición.
    pub fn studio_go_live(&mut self, cx: &mut Context<Self>) {
        if self.studio_program.is_some() {
            self.studio_program = Some(self.config.active_scene);
            self.send_scene();
            cx.notify();
        }
    }

    /// Al cambiar las pantallas conectadas, pone al día las capturas: macOS da
    /// otro id a la que se apaga y vuelve, y se reconoce por su UUID. Las de
    /// antes, sin UUID, lo toman de la pantalla que tienen si está conectada.
    /// No es una edición: no deja paso de deshacer.
    fn sync_displays(&mut self, cx: &mut Context<Self>) {
        let ids = ::platform::cg::active_displays();
        if ids == self.displays_seen {
            return;
        }
        let displays: Vec<(u32, String)> = ids.iter().map(|&id| (id, ::platform::cg::display_uuid(id))).collect();
        self.displays_seen = ids;
        let mut changed = false;
        for source in self.config.scenes.iter_mut().flat_map(|s| &mut s.sources) {
            changed |= source.sync_display(&displays);
        }
        if !changed {
            return;
        }
        self.history.patch(|source| source.sync_display(&displays));
        self.engine.set_scenes(&self.config.scenes);
        self.send_scene();
        self.dirty = true;
        cx.notify();
    }

    // ----- deshacer, rehacer, copiar y pegar -----

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        self.drag = None;
        // Lo que aún no se hubiera registrado (p. ej. un arrastre a medias) es el último paso.
        self.history.record(&self.config.scenes, self.config.active_scene, false);
        if let Some(step) = self.history.undo() {
            self.restore(step, cx);
        }
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) {
        self.drag = None;
        self.history.record(&self.config.scenes, self.config.active_scene, false);
        if let Some(step) = self.history.redo() {
            self.restore(step, cx);
        }
    }

    fn restore(&mut self, step: history::Step, cx: &mut Context<Self>) {
        let mut scenes = step.scenes;
        history::keep_countdown_state(&mut scenes, &self.config.scenes);
        let prev = std::mem::replace(&mut self.config.scenes, scenes);
        // Un paso anterior a activar el lienzo vertical no tiene sus posiciones.
        self.config.ensure_vertical_layouts();
        let current = (self.config.active_scene, self.selected);
        (self.config.active_scene, self.selected) =
            history::focus_after(&prev, &self.config.scenes, current, step.active_scene, self.engine.is_streaming());
        self.scene_changed(cx);
    }

    pub fn has_clip(&self) -> bool {
        self.clipboard.is_some()
    }

    /// ⌘C: la fuente seleccionada si se estaba trabajando con fuentes; si no, la escena activa.
    fn copy_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected.filter(|_| self.target == EditTarget::Sources) {
            Some(id) => self.copy_source(id, window, cx),
            None => self.copy_scene(self.config.active_scene, window, cx),
        }
    }

    pub fn copy_scene(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.config.scenes.iter().find(|s| s.id == id) else { return };
        self.set_clip(Clip::Scene(scene.clone()), window, cx);
    }

    pub fn copy_source(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        // La fuente completa, con su posición en cada lienzo.
        let Some(source) = self.config.active_scene().sources.iter().find(|s| s.id == id) else { return };
        self.set_clip(Clip::Source(source.clone()), window, cx);
    }

    fn set_clip(&mut self, clip: Clip, window: &mut Window, cx: &mut Context<Self>) {
        window.push_notification(Notification::info(trf!("{} copiada", "{} copied", clip.label())), cx);
        self.clipboard = Some(clip);
        cx.notify();
    }

    /// ⌘V: una escena se pega tras la activa; una fuente, encima de todo en la escena activa.
    pub fn paste(&mut self, cx: &mut Context<Self>) {
        match self.clipboard.clone() {
            Some(Clip::Scene(scene)) => self.paste_scene(&scene, cx),
            Some(Clip::Source(source)) => self.paste_source(&source, cx),
            None => {}
        }
    }

    fn paste_scene(&mut self, scene: &Scene, cx: &mut Context<Self>) {
        let copy = clipboard::scene_for(&self.config.scenes, scene);
        let at = self.config.scenes.iter().position(|s| s.id == self.config.active_scene).map_or(0, |ix| ix + 1);
        self.config.active_scene = copy.id;
        self.config.scenes.insert(at.min(self.config.scenes.len()), copy);
        self.selected = None;
        self.target = EditTarget::Scenes;
        self.scene_changed(cx);
    }

    fn paste_source(&mut self, source: &Source, cx: &mut Context<Self>) {
        let copy = clipboard::source_for(self.config.active_scene(), source);
        self.selected = Some(copy.id);
        self.config.active_scene_mut().sources.push(copy);
        self.target = EditTarget::Sources;
        self.scene_changed(cx);
    }

    /// Clic en una fila de escena: la activa y hace que ⌘C copie escenas.
    pub(crate) fn focus_scene(&mut self, id: u64, cx: &mut Context<Self>) {
        self.target = EditTarget::Scenes;
        self.select_scene(id, cx);
        cx.notify();
    }

    /// Clic en una fila de fuente: la selecciona y hace que ⌘C copie fuentes.
    pub(crate) fn focus_source(&mut self, id: u64, cx: &mut Context<Self>) {
        self.target = EditTarget::Sources;
        self.selected = Some(id);
        cx.notify();
    }

    pub fn audio_changed(&mut self, cx: &mut Context<Self>) {
        self.engine.apply_audio(&self.config.audio);
        self.dirty = true;
        cx.notify();
    }

    /// Añade un canal del mezclador con el audio de la app `app`.
    pub fn add_app_audio(&mut self, app: String, name: String, cx: &mut Context<Self>) {
        let apps = &mut self.config.audio.apps;
        if apps.len() >= crate::config::MAX_APP_CHANNELS || apps.iter().any(|a| a.app == app) {
            return;
        }
        apps.push(AppAudio { id: crate::config::new_id(), app, name, ..AppAudio::default() });
        self.sync_app_sliders(cx);
        self.audio_changed(cx);
    }

    pub fn remove_app_audio(&mut self, id: u64, cx: &mut Context<Self>) {
        self.config.audio.apps.retain(|a| a.id != id);
        self.sync_app_sliders(cx);
        self.audio_changed(cx);
    }

    /// Cambia el mezclador entre filas y columnas.
    pub fn toggle_mixer_layout(&mut self, cx: &mut Context<Self>) {
        self.config.ui.mixer_vertical = !self.config.ui.mixer_vertical;
        self.settings_changed(cx);
        cx.notify();
    }

    /// Enciende o apaga una salida (directo o grabación) de un canal del mezclador.
    pub fn toggle_route(&mut self, channel: RouteChannel, output: Output, cx: &mut Context<Self>) {
        let audio = &mut self.config.audio;
        let routes = match channel {
            RouteChannel::Mic => &mut audio.mic_routes,
            RouteChannel::System => &mut audio.system_routes,
            RouteChannel::App(id) => match audio.apps.iter_mut().find(|a| a.id == id) {
                Some(app) => &mut app.routes,
                None => return,
            },
        };
        let on = match output {
            Output::Stream => &mut routes.stream,
            Output::Record => &mut routes.record,
        };
        *on = !*on;
        self.audio_changed(cx);
    }

    pub fn toggle_app_muted(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(app) = self.config.audio.apps.iter_mut().find(|a| a.id == id) {
            app.muted = !app.muted;
            self.audio_changed(cx);
        }
    }

    /// Un deslizador de volumen por canal de app, ni más ni menos.
    fn sync_app_sliders(&mut self, cx: &mut Context<Self>) {
        let apps = self.config.audio.apps.clone();
        self.app_sliders.retain(|id, _| apps.iter().any(|a| a.id == *id));
        for app in apps {
            if self.app_sliders.contains_key(&app.id) {
                continue;
            }
            let id = app.id;
            let slider = cx.new(|_| SliderState::new().min(0.).max(1.5).step(0.01).default_value(app.volume));
            let sub = cx.subscribe(&slider, move |this: &mut Self, _, ev: &SliderEvent, cx| {
                let (volume, done) = match ev {
                    SliderEvent::Change(v) => (v.start(), false),
                    SliderEvent::Release(v) => (v.start(), true),
                };
                if let Some(app) = this.config.audio.apps.iter_mut().find(|a| a.id == id) {
                    app.volume = volume;
                }
                if done {
                    this.audio_changed(cx);
                } else {
                    this.audio_volume_dragging(cx);
                }
            });
            self.app_sliders.insert(id, (slider, sub));
        }
    }

    fn audio_volume_dragging(&mut self, cx: &mut Context<Self>) {
        self.engine.apply_audio(&self.config.audio);
        self.dirty = true;
        self.audio_signal.update(cx, |_, cx| cx.notify());
    }

    pub fn video_changed(&mut self, cx: &mut Context<Self>) {
        self.engine.set_video(&self.config.video);
        self.dirty = true;
        cx.notify();
    }

    /// Cambia los fps del lienzo. Como en Ajustes → Vídeo, no mientras se
    /// emite o se graba: el motor no los aplicaría y la configuración mentiría.
    pub fn set_fps(&mut self, fps: u32, cx: &mut Context<Self>) {
        if self.is_live() || self.config.video.fps == fps {
            return;
        }
        self.config.video.fps = fps;
        self.video_changed(cx);
    }

    pub fn toggle_eco_preview(&mut self, cx: &mut Context<Self>) {
        self.config.video.eco_preview = !self.config.video.eco_preview;
        self.video_changed(cx);
    }

    /// Emitiendo, los chats de plataformas sin destino activo dejan de recibir
    /// mensajes nuevos, y Kick sólo lee si su chat se muestra.
    pub(super) fn sync_chats(&mut self, cx: &mut Context<Self>) {
        let streaming = self.stats.streaming;
        let active: Vec<Platform> = self.config.destinations.iter().filter(|d| d.enabled).map(|d| d.platform).collect();
        let hidden = super::live_panel::hidden_chats(streaming, &active);
        let kick_channel = self.config.kick_reading_channel().filter(|_| !hidden.contains(&Platform::Kick));
        let mentions: Vec<String> = self.twitch.read(cx).user.iter().map(|u| u.login.clone())
            .chain(Some(self.config.kick_channel.trim().to_string()).filter(|c| !c.is_empty()))
            .collect();
        self.chat.update(cx, |c, cx| {
            c.set_mentions(mentions);
            c.set_hidden(hidden, cx);
        });
        let account = self.config.kick.as_ref().map(|a| a.slug.clone());
        self.kick.update(cx, |k, cx| k.want_reading(kick_channel, account.as_deref(), cx));
        // Se emite a Kick con su clave, pero sin canal no hay chat que leer.
        let kick_unread = active.contains(&Platform::Kick) && self.config.kick_reading_channel().is_none();
        if kick_unread && !self.kick_channel_hint {
            self.chat.update(cx, |c, cx| {
                c.push(
                    super::chat::Line::Notice(
                        tr(
                            "Para ver aquí el chat de Kick, escribe el nombre de tu canal de Kick en Ajustes → Emisión → Kick → Canal (o conecta tu cuenta).",
                            "To see the Kick chat here, type your Kick channel name in Settings → Stream → Kick → Channel (or connect your account).",
                        )
                        .into(),
                    ),
                    cx,
                )
            });
        }
        self.kick_channel_hint = kick_unread;
    }

    pub fn settings_changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        cx.notify();
    }

    pub fn save_now(&mut self) {
        self.dirty = false;
        if let Err(e) = self.config.save() {
            log::warn!("No se pudo guardar la configuración: {e}");
        }
    }

    // ----- escenas -----

    fn select_scene(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.config.active_scene != id {
            self.config.active_scene = id;
            self.selected = None;
            self.scene_changed(cx);
        }
    }

    /// La siguiente de la lista (o la anterior, con `step` -1), dando la vuelta.
    pub(super) fn step_scene(&mut self, step: isize, cx: &mut Context<Self>) {
        let scenes = &self.config.scenes;
        let current = scenes.iter().position(|s| s.id == self.config.active_scene);
        if let Some(i) = current {
            let next = (i as isize + step).rem_euclid(scenes.len() as isize) as usize;
            self.select_scene(scenes[next].id, cx);
        }
    }

    /// Apunta qué escena había antes si la activa ha cambiado (por cualquier
    /// camino: clic, atajo, deshacer, borrar…).
    fn note_scene_switch(&mut self) {
        if self.config.active_scene != self.scene_now {
            self.scene_before = Some(self.scene_now);
            self.scene_now = self.config.active_scene;
        }
    }

    /// Vuelve a la escena que estaba antes; otra vez, a la de ahora.
    pub(super) fn last_scene(&mut self, cx: &mut Context<Self>) {
        self.note_scene_switch();
        let before = self.scene_before.filter(|id| self.config.scenes.iter().any(|s| s.id == *id));
        if let Some(id) = before {
            self.select_scene(id, cx);
        }
    }

    /// Inicia las cuentas atrás de la escena activa o, si alguna corre, las pausa.
    fn toggle_countdowns(&mut self, cx: &mut Context<Self>) {
        let now = now_ms();
        let countdowns: Vec<(u64, bool)> = self
            .config
            .active_scene()
            .sources
            .iter()
            .filter_map(|s| match &s.kind {
                SourceKind::Countdown(c) => Some((s.id, c.is_running(now))),
                _ => None,
            })
            .collect();
        let pause = countdowns.iter().any(|(_, running)| *running);
        for (id, running) in countdowns {
            if running == pause {
                self.edit_countdown(id, |c| c.toggle(now), cx);
            }
        }
    }

    pub fn run_mouse_action(&mut self, action: MouseAction, cx: &mut Context<Self>) {
        match action {
            MouseAction::NextScene => self.step_scene(1, cx),
            MouseAction::PreviousScene => self.step_scene(-1, cx),
            MouseAction::LastScene => self.last_scene(cx),
            MouseAction::Scene(id) => {
                if self.config.scenes.iter().any(|s| s.id == id) {
                    self.select_scene(id, cx);
                }
            }
            MouseAction::ToggleMic => {
                self.config.audio.mic_muted = !self.config.audio.mic_muted;
                self.audio_changed(cx);
            }
            MouseAction::ToggleSystemAudio => {
                self.config.audio.system_muted = !self.config.audio.system_muted;
                self.audio_changed(cx);
            }
            MouseAction::ToggleCountdowns => self.toggle_countdowns(cx),
            MouseAction::ClearChatHighlight => {
                if self.chat_highlight.is_some() {
                    self.show_chat_highlight(None, cx);
                }
            }
            MouseAction::SaveClip => self.save_clip(ClipKind::Clip, cx),
            MouseAction::SaveShort => self.save_clip(ClipKind::Short, cx),
        }
    }

    /// Guarda el último minuto de un lienzo (en directo) junto a las
    /// grabaciones, con el título del directo de Twitch en el nombre.
    pub fn save_clip(&mut self, kind: ClipKind, cx: &mut Context<Self>) {
        if self.start_shorts_on_demand(kind, cx) {
            return;
        }
        let failed = match kind {
            ClipKind::Clip => tr("No se pudo guardar el clip", "Couldn't save the clip"),
            ClipKind::Short => tr("No se pudo guardar el short", "Couldn't save the short"),
        };
        match self.engine.take_clip(kind) {
            Ok(clip) => self.write_clip(kind, clip, cx),
            Err(error) => self.toast(Notification::error(format!("{error:#}")).title(failed), cx),
        }
    }

    /// El primer «Short» de un directo arranca el búfer vertical (que no corre
    /// sin pedirlo): aún no hay nada que guardar, así que lo dice y vuelve.
    fn start_shorts_on_demand(&mut self, kind: ClipKind, cx: &mut Context<Self>) -> bool {
        if kind != ClipKind::Short || !self.engine.shorts_on_demand() {
            return false;
        }
        self.engine.request_shorts(&self.config);
        self.toast(
            Notification::info(tr(
                "Desde ahora se guarda lo último en vertical. Vuelve a pulsar «Short» cuando quieras guardarlo.",
                "From now on the last minutes are kept in vertical. Press «Short» again when you want to save it.",
            ))
            .title(tr("Shorts activados", "Shorts on")),
            cx,
        );
        cx.notify();
        true
    }

    /// Hay un clip (o short) empezado a mano.
    pub fn taking(&self, kind: ClipKind) -> bool {
        self.takes[take_slot(kind)].is_some()
    }

    /// Lo que lleva el clip empezado a mano (`now`: el reloj de la app).
    pub fn take_elapsed(&self, kind: ClipKind, now: Instant) -> Option<Duration> {
        self.takes[take_slot(kind)].as_ref().map(|(since, _)| now.saturating_duration_since(*since))
    }

    /// El botón «Clip»/«Short» (mantenido): empieza un clip o, si ya hay uno,
    /// lo para y lo guarda.
    pub fn toggle_take(&mut self, kind: ClipKind, cx: &mut Context<Self>) {
        if self.start_shorts_on_demand(kind, cx) {
            return;
        }
        let failed = match kind {
            ClipKind::Clip => tr("No se pudo guardar el clip", "Couldn't save the clip"),
            ClipKind::Short => tr("No se pudo guardar el short", "Couldn't save the short"),
        };
        let slot = take_slot(kind);
        if self.takes[slot].take().is_some() {
            match self.engine.finish_take(kind) {
                Ok(clip) => self.write_clip(kind, clip, cx),
                Err(error) => self.toast(Notification::error(format!("{error:#}")).title(failed), cx),
            }
            cx.notify();
            return;
        }
        if let Err(error) = self.engine.start_take(kind) {
            self.toast(Notification::error(format!("{error:#}")).title(failed), cx);
            return;
        }
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let go_on = this
                    .update(cx, |m, cx| {
                        if !m.engine.is_streaming() {
                            m.takes[slot] = None;
                        } else if m
                            .take_elapsed(kind, cx.background_executor().now())
                            .is_some_and(|t| t.as_secs() >= u64::from(TAKE_SECONDS))
                        {
                            m.toggle_take(kind, cx);
                        }
                        cx.notify();
                        m.takes[slot].is_some()
                    })
                    .unwrap_or(false);
                if !go_on {
                    break;
                }
            }
        });
        self.takes[slot] = Some((cx.background_executor().now(), ticker));
        cx.notify();
    }

    /// Escribe un clip junto a las grabaciones y avisa al terminar.
    fn write_clip(&mut self, kind: ClipKind, clip: crate::engine::clip::Clip, cx: &mut Context<Self>) {
        let failed = match kind {
            ClipKind::Clip => tr("No se pudo guardar el clip", "Couldn't save the clip"),
            ClipKind::Short => tr("No se pudo guardar el short", "Couldn't save the short"),
        };
        // Sin la mezcla de la grabación el clip sale mudo: se avisa.
        let silent = clip.audio.is_empty();
        let title = self.twitch.read(cx).channel.as_ref().map(|c| c.title.clone());
        let name = clip_file_name(title.as_deref(), kind, chrono::Local::now().naive_local());
        let dir = std::path::PathBuf::from(&self.config.output.record_dir);
        // El hilo del clip lo espera el cierre de la app; aquí sólo se
        // aguarda su resultado (en segundo plano, sin despertar la UI desde
        // otro hilo).
        let done = self.engine.save_clip(dir, name, clip);
        let write = cx.background_spawn(async move {
            done.recv_blocking()
                .unwrap_or_else(|_| Err(anyhow::anyhow!(tr("No se pudo empezar a guardar", "Couldn't start saving"))))
        });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |m, cx| {
                let notification = match result {
                    Ok(path) => clip_saved_notification(kind, silent, path),
                    Err(error) => {
                        log::error!("{failed}: {error:#}");
                        Notification::error(format!("{error:#}")).title(failed)
                    }
                };
                m.toast(notification, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Un aviso en la ventana principal sin tener `Window` a mano. Diferido:
    /// desde un atajo o un clic la ventana está ocupada y no se podría abrir.
    fn toast(&self, notification: Notification, cx: &mut App) {
        let Some(window) = self.window else { return };
        cx.defer(move |cx| {
            if window.update(cx, |_, window, cx| window.push_notification(notification, cx)).is_err() {
                log::warn!("No se pudo mostrar el aviso");
            }
        });
    }

    /// Pulsación de un botón extra del ratón (llega del hilo del event tap).
    pub(super) fn mouse_button_pressed(&mut self, button: i64, cx: &mut Context<Self>) {
        if self.mouse_learning {
            self.mouse_learning = false;
            if !self.config.mouse_buttons.iter().any(|b| b.button == button) {
                self.config.mouse_buttons.push(MouseBinding { button, action: MouseAction::NextScene });
            }
            self.apply_mouse_buttons(cx);
            self.settings_changed(cx);
            return;
        }
        if let Some(binding) = self.config.mouse_buttons.iter().find(|b| b.button == button).copied() {
            self.run_mouse_action(binding.action, cx);
        }
    }

    /// Ajustes → Ratón: el siguiente botón extra que se pulse se asigna.
    pub fn learn_mouse_button(&mut self, on: bool, cx: &mut Context<Self>) {
        self.mouse_learning = on;
        self.apply_mouse_buttons(cx);
        cx.notify();
    }

    /// Ajustes → General: cambia (o quita, con `None`) el atajo de `action`.
    /// Vale en el momento, también fuera de la ventana si están activados.
    pub fn set_shortcut(
        &mut self,
        action: crate::shortcuts::ShortcutAction,
        keys: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.config.ui.shortcuts.set(action, keys)?;
        self.shortcuts_changed(cx);
        Ok(())
    }

    /// Los atajos cambiaron: teclas de la app, menús y atajos globales.
    pub fn shortcuts_changed(&mut self, cx: &mut Context<Self>) {
        super::rebind_shortcuts(cx, &self.config.ui.shortcuts);
        super::set_menus(cx);
        self.apply_global_shortcuts(cx);
        self.settings_changed(cx);
    }

    /// Ajustes → General: que los atajos funcionen también fuera de la app.
    pub fn set_global_shortcuts(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.ui.shortcuts.global = on;
        self.apply_global_shortcuts(cx);
        self.settings_changed(cx);
    }

    /// Pone (o quita) los atajos globales según la configuración.
    pub fn apply_global_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.global_shortcuts = None;
        self.global_shortcuts_error = None;
        // En los tests no se tocan los atajos del sistema.
        if !self.config.ui.shortcuts.global || cfg!(test) {
            return;
        }
        let shortcuts: Vec<::platform::global_shortcuts::Shortcut> = self
            .config
            .ui
            .shortcuts
            .active()
            .into_iter()
            .map(|(action, keys)| ::platform::global_shortcuts::Shortcut {
                id: action.id().into(),
                description: action.label().into(),
                keys,
            })
            .collect();
        enum Global {
            Pressed(String),
            Failed(String),
        }
        let (tx, rx) = async_channel::unbounded::<Global>();
        let failed = tx.clone();
        self.global_shortcuts = Some(::platform::global_shortcuts::GlobalShortcuts::start(
            crate::APP_ID,
            shortcuts,
            move |id| {
                let _ = tx.try_send(Global::Pressed(id.to_string()));
            },
            move |e| {
                let _ = failed.try_send(Global::Failed(e));
            },
        ));
        cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let ok = match event {
                    Global::Pressed(id) => {
                        let Some(action) = crate::shortcuts::ShortcutAction::from_id(&id) else { continue };
                        let Ok(Some(handle)) = this.read_with(cx, |m, _| m.window) else { break };
                        let this = this.clone();
                        cx.update_window(handle, |_, window, cx| {
                            this.update(cx, |m, cx| m.run_shortcut(action, window, cx)).is_ok()
                        })
                        .unwrap_or(false)
                    }
                    Global::Failed(e) => {
                        log::warn!("Atajos globales: {e}");
                        this.update(cx, |m, cx| {
                            m.global_shortcuts_error = Some(e);
                            cx.notify();
                        })
                        .is_ok()
                    }
                };
                if !ok {
                    break;
                }
            }
        })
        .detach();
    }

    /// Lo que hace un atajo (de la app o global).
    pub fn run_shortcut(&mut self, action: crate::shortcuts::ShortcutAction, window: &mut Window, cx: &mut Context<Self>) {
        use crate::shortcuts::ShortcutAction as A;
        match action {
            A::ToggleStream => self.stream_shortcut(window, cx),
            A::ToggleRecord => self.toggle_record(window, cx),
            A::ToggleMic => self.run_mouse_action(MouseAction::ToggleMic, cx),
            A::SaveClip => self.save_clip(ClipKind::Clip, cx),
            A::SaveShort => self.save_clip(ClipKind::Short, cx),
            A::StudioGoLive => self.studio_go_live(cx),
        }
    }

    /// Cambia el idioma de la interfaz: menús y ventanas salen ya en el nuevo.
    pub fn set_language(&mut self, language: crate::i18n::Language, cx: &mut Context<Self>) {
        self.config.ui.language = language;
        crate::i18n::apply(language);
        super::set_menus(cx);
        self.settings_changed(cx);
        cx.refresh_windows();
    }

    /// Ajustes → General: tamaño de toda la interfaz (ver `UiSettings::zoom`).
    pub fn set_zoom(&mut self, zoom: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.config.ui.zoom = zoom;
        super::apply_zoom(&self.config.ui, window, cx);
        self.settings_changed(cx);
    }

    /// Ajustes → General: los avisos de macOS no salen en las capturas.
    pub fn set_hide_notifications(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.hide_notifications = on;
        self.engine.set_hide_notifications(on);
        self.settings_changed(cx);
    }

    pub fn set_mouse_action(&mut self, button: i64, action: MouseAction, cx: &mut Context<Self>) {
        if let Some(binding) = self.config.mouse_buttons.iter_mut().find(|b| b.button == button) {
            binding.action = action;
            self.settings_changed(cx);
        }
    }

    pub fn remove_mouse_button(&mut self, button: i64, cx: &mut Context<Self>) {
        self.config.mouse_buttons.retain(|b| b.button != button);
        self.apply_mouse_buttons(cx);
        self.settings_changed(cx);
    }

    /// El tap se crea al asignar el primer botón (y entonces macOS pide el
    /// permiso de Accesibilidad); después sólo cambia qué botones captura.
    fn apply_mouse_buttons(&mut self, cx: &mut Context<Self>) {
        let wanted = self.mouse_learning || !self.config.mouse_buttons.is_empty();
        // En los tests no se toca el ratón del sistema.
        if self.mouse_hook.is_none() && wanted && !cfg!(test) {
            let (tx, rx) = async_channel::unbounded::<i64>();
            self.mouse_hook = Some(::platform::input::MouseButtonHook::start(move |button| {
                let _ = tx.try_send(button);
            }));
            cx.spawn(async move |this, cx| {
                while let Ok(button) = rx.recv().await {
                    if this.update(cx, |this, cx| this.mouse_button_pressed(button, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        if let Some(hook) = &self.mouse_hook {
            hook.set_buttons(self.config.mouse_buttons.iter().map(|b| b.button));
            hook.set_learning(self.mouse_learning);
        }
    }

    /// Atajos ⌘1…⌘9.
    fn select_scene_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(id) = self.config.scenes.get(index).map(|s| s.id) {
            self.select_scene(id, cx);
        }
    }

    pub fn add_scene(&mut self, cx: &mut Context<Self>) {
        let scene = Scene::new(trf!("Escena {}", "Scene {}", self.config.scenes.len() + 1));
        self.config.active_scene = scene.id;
        self.config.scenes.push(scene);
        self.selected = None;
        self.scene_changed(cx);
    }

    fn duplicate_scene(&mut self, cx: &mut Context<Self>) {
        let mut copy = self.config.active_scene().clone();
        copy.id = crate::config::new_id();
        copy.name = trf!("{} (copia)", "{} (copy)", copy.name);
        for source in &mut copy.sources {
            source.id = crate::config::new_id();
        }
        self.config.active_scene = copy.id;
        self.config.scenes.push(copy);
        self.selected = None;
        self.scene_changed(cx);
    }

    /// Borra una escena. En directo se pregunta antes: si es la que se emite,
    /// el directo pasa a otra.
    pub fn delete_scene(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.config.scenes.len() <= 1 {
            return;
        }
        let Some(scene) = self.config.scenes.iter().find(|s| s.id == id) else { return };
        if !self.engine.is_streaming() {
            self.remove_scene(id, cx);
            return;
        }
        let name = scene.name.clone();
        let detail = if id == self.config.active_scene {
            let next = self.config.scenes.iter().find(|s| s.id != id).map(|s| s.name.clone()).unwrap_or_default();
            trf!("Es la escena en directo: pasarás a «{next}».", "It's the live scene: you'll switch to “{next}”.")
        } else {
            tr("Se puede deshacer con Ctrl+Z.", "You can undo it with Ctrl+Z.").to_string()
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &trf!("¿Eliminar «{name}»?", "Delete “{name}”?"),
            Some(&detail),
            &[tr("Eliminar", "Delete"), tr("Cancelar", "Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |m, cx| m.remove_scene(id, cx)).ok();
            }
        })
        .detach();
    }

    fn remove_scene(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.config.scenes.len() <= 1 {
            return;
        }
        let Some(ix) = self.config.scenes.iter().position(|s| s.id == id) else { return };
        self.config.scenes.remove(ix);
        if self.config.active_scene == id {
            // La siguiente, o la anterior si era la última.
            let next = self.config.scenes.get(ix).or(self.config.scenes.last()).map(|s| s.id);
            if let Some(next) = next {
                self.config.active_scene = next;
            }
            self.selected = None;
        }
        self.scene_changed(cx);
    }

    #[cfg(test)]
    pub fn rename_scene(&mut self, name: String, cx: &mut Context<Self>) {
        self.rename_scene_by_id(self.config.active_scene, name, cx);
    }

    pub fn rename_scene_by_id(&mut self, scene_id: u64, name: String, cx: &mut Context<Self>) {
        let name = name.trim();
        if !name.is_empty()
            && let Some(scene) = self.config.scenes.iter_mut().find(|s| s.id == scene_id)
        {
            scene.name = name.to_string();
            self.scene_changed(cx);
        }
    }

    // ----- fuentes -----

    /// La fuente tal como está en el lienzo que se edita (posición, recorte y
    /// visibilidad de ese lienzo).
    pub fn source(&self, id: u64) -> Option<Source> {
        let canvas = self.editing_canvas();
        self.config.active_scene().sources.iter().find(|s| s.id == id).map(|s| s.view(canvas))
    }

    /// La fuente tal como está guardada (posición del lienzo principal).
    pub fn source_mut(&mut self, id: u64) -> Option<&mut Source> {
        self.config.active_scene_mut().sources.iter_mut().find(|s| s.id == id)
    }

    /// Edita la fuente tal como está en el lienzo que se edita: los cambios de
    /// posición, recorte y visibilidad van a ese lienzo; el resto, a la fuente.
    pub fn edit_source<R>(&mut self, id: u64, edit: impl FnOnce(&mut Source) -> R) -> Option<R> {
        let canvas = self.editing_canvas();
        let source = self.source_mut(id)?;
        if canvas == Canvas::Main {
            return Some(edit(source));
        }
        let mut view = source.view(canvas);
        let result = edit(&mut view);
        source.apply_view(canvas, view);
        Some(result)
    }

    /// Vuelve a abrir la captura de una fuente (p. ej. recargar una página web).
    pub fn reload_source(&mut self, id: u64) {
        if let Some(source) = self.config.active_scene().sources.iter().find(|s| s.id == id) {
            self.engine.restart_capture(&source.kind);
        }
    }

    pub fn add_source(&mut self, name: String, kind: SourceKind, cx: &mut Context<Self>) -> u64 {
        let source = self.config.new_source(name, kind);
        let id = source.id;
        self.config.active_scene_mut().sources.push(source);
        self.selected = Some(id);
        self.scene_changed(cx);
        id
    }

    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected.take() {
            self.config.active_scene_mut().sources.retain(|s| s.id != id);
            self.scene_changed(cx);
        }
    }

    /// `delta` > 0 sube la fuente hacia el frente.
    /// Suelta la fuente arrastrada `id` en el sitio de `onto` en la lista.
    fn drop_source(&mut self, id: u64, onto: u64, cx: &mut Context<Self>) {
        self.focus_source(id, cx);
        if self.config.active_scene_mut().move_source(id, onto) {
            self.scene_changed(cx);
        }
    }

    /// Sube o baja la fuente `id` en el orden de capas (y la selecciona).
    pub fn arrange_source(&mut self, id: u64, how: Arrange, cx: &mut Context<Self>) {
        self.focus_source(id, cx);
        if self.config.active_scene_mut().arrange(id, how) {
            self.scene_changed(cx);
        }
    }

    fn arrange_selected(&mut self, how: Arrange, cx: &mut Context<Self>) {
        if let Some(id) = self.selected {
            self.arrange_source(id, how, cx);
        }
    }

    /// Muestra u oculta la fuente en un lienzo concreto, se esté editando o no.
    pub fn set_visible_on(&mut self, id: u64, canvas: Canvas, visible: bool, cx: &mut Context<Self>) {
        let Some(source) = self.source_mut(id) else { return };
        let mut layout = source.layout(canvas);
        if layout.visible == visible {
            return;
        }
        layout.visible = visible;
        source.set_layout(canvas, layout);
        self.scene_changed(cx);
    }

    /// Lo que el menú de una fuente necesita saber de ella.
    fn source_menu_info(&self, id: u64) -> Option<SourceMenuInfo> {
        let scene = self.config.active_scene();
        let source = scene.sources.iter().find(|s| s.id == id)?;
        let arrange = [Arrange::ToFront, Arrange::Forward, Arrange::Backward, Arrange::ToBack].map(|how| scene.can_arrange(id, how));
        Some(SourceMenuInfo {
            can_paste: matches!(self.clipboard, Some(Clip::Source(_))),
            arrange,
            visible: Canvas::ALL.map(|c| source.layout(c).visible),
            vertical: self.config.vertical.enabled,
            editing: self.editing_canvas(),
        })
    }

    /// Clic derecho en el preview: selecciona la fuente que hay debajo (o
    /// ninguna), sin empezar a arrastrar.
    fn select_at(&mut self, pos: (f32, f32), cx: &mut Context<Self>) {
        self.target = EditTarget::Sources;
        let canvas = self.editing_canvas();
        self.selected = self.config.active_scene().sources.iter().rev().find_map(|source| {
            let l = source.layout(canvas);
            (l.visible && pos.0 >= l.x && pos.0 <= l.x + l.w && pos.1 >= l.y && pos.1 <= l.y + l.h).then_some(source.id)
        });
        cx.notify();
    }

    fn nudge(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let moved = self.edit_source(id, |source| {
            if !source.locked {
                source.x += dx;
                source.y += dy;
            }
            !source.locked
        });
        if moved == Some(true) {
            self.scene_changed(cx);
        }
    }

    /// Ajusta la fuente al lienzo respetando su proporción nativa: entera, con
    /// franjas si su forma no es la del lienzo.
    pub fn fit_to_canvas(&mut self, id: u64, cx: &mut Context<Self>) {
        self.scale_to_canvas(id, false, cx);
    }

    /// Rellena el lienzo con la fuente sin deformarla: lo que sobra queda fuera.
    pub fn fill_canvas(&mut self, id: u64, cx: &mut Context<Self>) {
        self.scale_to_canvas(id, true, cx);
    }

    fn scale_to_canvas(&mut self, id: u64, cover: bool, cx: &mut Context<Self>) {
        let (cw, ch) = (self.canvas().0 as f32, self.canvas().1 as f32);
        let native = self.engine.native_size(id);
        let fitted = self.edit_source(id, |source| {
            // Con recorte se ajusta la parte visible, no la imagen completa.
            let (nw, nh) = native.map(|n| source.crop.visible(n)).unwrap_or((source.w.max(1.), source.h.max(1.)));
            let scale = if cover { (cw / nw).max(ch / nh) } else { (cw / nw).min(ch / nh) };
            source.w = (nw * scale).round();
            source.h = (nh * scale).round();
            source.x = ((cw - source.w) / 2.).round();
            source.y = ((ch - source.h) / 2.).round();
        });
        if fitted.is_some() {
            self.scene_changed(cx);
        }
    }

    pub fn center_source(&mut self, id: u64, cx: &mut Context<Self>) {
        let (cw, ch) = (self.canvas().0 as f32, self.canvas().1 as f32);
        let centered = self.edit_source(id, |source| {
            source.x = ((cw - source.w) / 2.).round();
            source.y = ((ch - source.h) / 2.).round();
        });
        if centered.is_some() {
            self.scene_changed(cx);
        }
    }

    // ----- cuenta atrás -----

    /// Modifica una cuenta atrás sin notificar todavía (`(cambió, redimensionó)`).
    pub(super) fn edit_countdown_silent(&mut self, id: u64, edit: impl FnOnce(&mut Countdown)) -> (bool, bool) {
        let editing_canvas = self.editing_canvas();
        let Some(source) = self.source_mut(id) else { return (false, false) };
        let SourceKind::Countdown(countdown) = &mut source.kind else { return (false, false) };
        let before = countdown.clone();
        edit(countdown);
        if *countdown == before {
            return (false, false);
        }
        let after = countdown.clone();
        // La caja se reajusta en cada lienzo que tenga su propia posición.
        let mut resized = relayout_countdown(source, &before, &after);
        if source.vertical.is_some() {
            let mut view = source.view(Canvas::Vertical);
            if relayout_countdown(&mut view, &before, &after) {
                source.apply_view(Canvas::Vertical, view);
                resized |= editing_canvas == Canvas::Vertical;
            }
        }
        (true, resized)
    }

    /// Modifica una cuenta atrás. Si cambia el tamaño de su texto, la caja se
    /// redimensiona alrededor de su centro conservando la escala que tuviera.
    /// Devuelve `true` si la caja ha cambiado.
    pub fn edit_countdown(&mut self, id: u64, edit: impl FnOnce(&mut Countdown), cx: &mut Context<Self>) -> bool {
        let (changed, resized) = self.edit_countdown_silent(id, edit);
        if changed {
            self.scene_changed(cx);
        }
        resized
    }

    /// Inicia, pausa o reanuda (y, si había terminado, vuelve a empezar).
    pub fn countdown_toggle(&mut self, id: u64, cx: &mut Context<Self>) {
        let now = now_ms();
        self.edit_countdown(id, |c| c.toggle(now), cx);
    }

    /// Para la cuenta atrás y la devuelve a la duración completa.
    pub fn countdown_reset(&mut self, id: u64, cx: &mut Context<Self>) {
        self.edit_countdown(id, Countdown::reset, cx);
    }

    /// Aplica «al mostrar» a las cuentas atrás que acaban de pasar a verse
    /// (mostrada con el ojo o al cambiar a su escena). Las recién creadas o
    /// pegadas no cuentan: antes no existían.
    fn countdowns_on_shown(&mut self) {
        let now = now_ms();
        for source in &mut self.config.active_scene_mut().sources {
            if let SourceKind::Countdown(c) = &mut source.kind
                && source.visible
                && self.countdowns_shown.get(&source.id) == Some(&false)
            {
                c.on_shown(now);
            }
        }
        self.countdowns_shown = countdowns_shown(&self.config);
    }

    /// Devuelve la caja de la cuenta atrás a su tamaño real (1:1), sin moverle el centro.
    pub fn countdown_actual_size(&mut self, id: u64, cx: &mut Context<Self>) {
        let resized = self.edit_source(id, |source| {
            let SourceKind::Countdown(countdown) = &source.kind else { return false };
            let Some((w, h)) = compositor::countdown_size(countdown) else { return false };
            let (cx_, cy_) = (source.x + source.w / 2., source.y + source.h / 2.);
            source.set_rect(((cx_ - w / 2.).round(), (cy_ - h / 2.).round(), w, h));
            true
        });
        if resized == Some(true) {
            self.scene_changed(cx);
        }
    }

    /// Recorta una fuente manteniendo en su sitio lo que ya se veía.
    pub fn set_crop(&mut self, id: u64, crop: Crop, cx: &mut Context<Self>) {
        let native = self.engine.native_size(id);
        let changed = self.edit_source(id, |source| {
            let changed = source.kind.supports_crop() && source.crop != crop;
            if changed {
                source.set_crop(crop, native);
            }
            changed
        });
        if changed == Some(true) {
            self.scene_changed(cx);
        }
    }

    // ----- interacción con el preview (coordenadas de lienzo) -----

    /// `crop_modifier` (⌥): las esquinas recortan en vez de escalar. Los
    /// tiradores laterales siempre recortan las fuentes que lo admiten.
    /// El tirador de la fuente seleccionada bajo `pos` (coordenadas del lienzo
    /// que se edita), con los tiradores dentro de `area` (ver `handles_within`).
    pub(super) fn handle_at(&self, pos: (f32, f32), handle_radius: f32, area: Option<Rect>) -> Option<u8> {
        let source = self.selected.and_then(|id| self.source(id)).filter(|s| !s.locked && s.visible)?;
        handles_within(source.rect(), area)
            .into_iter()
            .find(|((hx, hy), _)| (pos.0 - hx).abs() <= handle_radius && (pos.1 - hy).abs() <= handle_radius)
            .map(|(_, edges)| edges)
    }

    fn preview_mouse_down(&mut self, pos: (f32, f32), handle_radius: f32, area: Option<Rect>, crop_modifier: bool, cx: &mut Context<Self>) {
        self.target = EditTarget::Sources;
        // 1) Tiradores de la fuente seleccionada.
        if let Some(source) = self.selected.and_then(|id| self.source(id)).filter(|s| !s.locked && s.visible)
            && let Some(edges) = self.handle_at(pos, handle_radius, area) {
                let corner = edges.count_ones() == 2;
                // Sin un frame todavía no se conoce el tamaño original y no se puede recortar.
                let native = self.engine.native_size(source.id).filter(|_| source.kind.supports_crop());
                let kind = match native {
                    Some(native) if !corner || crop_modifier => DragKind::Crop(edges, native),
                    _ => DragKind::Resize(edges),
                };
                self.drag = Some(Drag {
                    id: source.id,
                    kind,
                    start_mouse: pos,
                    start_rect: source.rect(),
                    start_crop: source.crop,
                });
                return;
            }
        // 2) Fuente bajo el cursor, de delante hacia atrás.
        let canvas = self.editing_canvas();
        let hit = self.config.active_scene().sources.iter().rev().find_map(|source| {
            let l = source.layout(canvas);
            (l.visible && pos.0 >= l.x && pos.0 <= l.x + l.w && pos.1 >= l.y && pos.1 <= l.y + l.h)
                .then_some((source.id, source.locked, (l.x, l.y, l.w, l.h), l.crop))
        });
        match hit {
            Some((id, locked, rect, crop)) => {
                self.selected = Some(id);
                self.drag = (!locked).then_some(Drag {
                    id,
                    kind: DragKind::Move,
                    start_mouse: pos,
                    start_rect: rect,
                    start_crop: crop,
                });
            }
            None => {
                self.selected = None;
                self.drag = None;
            }
        }
        cx.notify();
    }

    fn preview_mouse_move(&mut self, pos: (f32, f32), free: bool, snap: f32, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else { return };
        let (dx, dy) = (pos.0 - drag.start_mouse.0, pos.1 - drag.start_mouse.1);
        let (sx, sy, sw, sh) = drag.start_rect;
        let (cw, ch) = (self.canvas().0 as f32, self.canvas().1 as f32);
        let mut crop = drag.start_crop;
        let rect = match drag.kind {
            DragKind::Move => {
                let snap_axis = |value: f32, size: f32, canvas: f32| {
                    [0., canvas - size, (canvas - size) / 2.]
                        .into_iter()
                        .find(|target| (value - target).abs() <= snap)
                        .unwrap_or(value)
                };
                let (x, y) = (sx + dx, sy + dy);
                let (x, y) = if free { (x, y) } else { (snap_axis(x, sw, cw), snap_axis(y, sh, ch)) };
                (x.round(), y.round(), sw, sh)
            }
            DragKind::Resize(edges) if edges.count_ones() == 1 => {
                // Lateral: cambia un solo eje.
                let (mut x, mut y, mut w, mut h) = (sx, sy, sw, sh);
                match edges {
                    LEFT => (x, w) = (sx + dx.min(sw - 16.), (sw - dx).max(16.)),
                    RIGHT => w = (sw + dx).max(16.),
                    TOP => (y, h) = (sy + dy.min(sh - 16.), (sh - dy).max(16.)),
                    _ => h = (sh + dy).max(16.),
                }
                (x.round(), y.round(), w.round(), h.round())
            }
            DragKind::Resize(edges) => {
                let right = edges & RIGHT != 0;
                let bottom = edges & BOTTOM != 0;
                let w = (sw + if right { dx } else { -dx }).max(16.);
                let h = if free { (sh + if bottom { dy } else { -dy }).max(16.) } else { w * sh / sw.max(1.) };
                let x = if right { sx } else { sx + sw - w };
                let y = if bottom { sy } else { sy + sh - h };
                (x.round(), y.round(), w.round(), h.round())
            }
            DragKind::Crop(edges, native) => {
                let (rect, new_crop) = drag_crop(edges, (dx, dy), native, drag.start_rect, drag.start_crop);
                crop = new_crop;
                rect
            }
        };
        let id = drag.id;
        let canvas = self.editing_canvas();
        if self.source_mut(id).is_some_and(|source| source.set_geometry(canvas, rect, crop)) {
            self.engine.set_source_geometry(id, canvas, rect, crop);
            // Al soltar (`preview_mouse_up`) se notifica a toda la ventana.
            self.preview_signal.update(cx, |_, cx| cx.notify());
        }
    }

    fn preview_mouse_up(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            // Cada arrastre es un paso propio de deshacer.
            self.history.record(&self.config.scenes, self.config.active_scene, false);
            self.dirty = true;
            cx.notify();
        }
    }

    // ----- emisión y grabación -----

    /// Botón y atajo de emisión: al iniciar, antes revisa que todo esté en
    /// orden y, si algo no lo está, pregunta si emitir igualmente.
    pub fn toggle_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.engine.is_streaming() {
            // Un clip empezado a mano se guarda antes de cortar.
            for kind in [ClipKind::Clip, ClipKind::Short] {
                if self.taking(kind) {
                    self.toggle_take(kind, cx);
                }
            }
            self.engine.stop_stream();
            self.learn_link(cx);
            self.live_plan = None;
            self.quality_offer = None;
            if std::mem::take(&mut self.record_by_stream) {
                self.stop_recording(window, cx);
            }
            self.stats = self.engine.stats();
            self.viewers = Viewers::default();
            cx.notify();
            return;
        }
        // Instagram y TikTok: si su clave ya se usó, antes la nueva.
        let stale = self.config.stale_session_keys();
        if !stale.is_empty() {
            let targets = super::session_keys::targets(&self.config, &stale);
            super::session_keys::open(cx.entity().downgrade(), targets, window, cx);
            return;
        }
        self.check_and_start_stream(window, cx);
    }

    /// Atajo de teclado o menú: el botón se mantiene pulsado para parar; aquí,
    /// para no cortar el directo con una tecla suelta, se pregunta antes.
    pub fn stream_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.engine.is_streaming() {
            self.toggle_stream(window, cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            tr("¿Detener la transmisión?", "Stop streaming?"),
            None,
            &[tr("Detener", "Stop"), tr("Cancelar", "Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |m, window, cx| {
                    if m.engine.is_streaming() {
                        m.toggle_stream(window, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    /// Revisa que todo esté en orden y emite; si algo no lo está, pregunta.
    pub fn check_and_start_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let problems = self.preflight();
        if problems.is_empty() {
            self.start_stream(window, cx);
            return;
        }
        let detail = problems.iter().map(|p| format!("• {p}")).collect::<Vec<_>>().join("\n");
        let answer = window.prompt(
            PromptLevel::Warning,
            tr("Revisa esto antes de emitir", "Check this before streaming"),
            Some(&detail),
            &[tr("Emitir igualmente", "Stream anyway"), tr("Cancelar", "Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |m, window, cx| m.start_stream(window, cx)).ok();
            }
        })
        .detach();
    }

    /// Inicia la emisión sin más comprobaciones.
    pub fn start_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Una medición de la subida competiría con el directo.
        self.stop_upload_test();
        if let Err(error) = self.engine.start_stream(&self.config) {
            window.push_notification(
                Notification::error(format!("{error:#}"))
                    .title(tr("No se pudo iniciar la transmisión", "Couldn't start streaming")),
                cx,
            );
        } else {
            self.config.mark_session_keys_used();
            self.dirty = true;
            self.started_with_plan(cx);
            self.youtube.read(cx).stream_started();
            if self.config.output.record_with_stream && !self.engine.is_recording() {
                match self.engine.start_record(&self.config) {
                    Ok(_) => {
                        self.record_by_stream = true;
                        self.warn_record_fallback(cx);
                    }
                    Err(error) => window.push_notification(
                        Notification::error(format!("{error:#}"))
                            .title(tr("No se pudo iniciar la grabación", "Couldn't start recording")),
                        cx,
                    ),
                }
            }
        }
        self.stats = self.engine.stats();
        cx.notify();
    }

    /// Recuerda con qué calidad salió el directo y, si la calidad automática
    /// la bajó, lo dice en el chat.
    fn started_with_plan(&mut self, cx: &mut Context<Self>) {
        self.upload_route_at_start = self.config.upload_destinations();
        self.upload_at_start = self.config.saved_upload();
        let plan = self.config.stream_plan();
        self.live_plan = Some(plan);
        self.link_hint = false;
        if !plan.lowered {
            return;
        }
        let upload = self.upload_at_start.unwrap_or(0) as f64 / 1000.0;
        let copies = self.config.destinations.iter().filter(|d| d.enabled && d.is_configured()).count();
        self.chat_notice(
            trf!(
                "La calidad automática eligió {}p{} a {} kbps con un presupuesto de {:.1} Mbps para {} destino(s). Revisa la estimación y la última medición en {}.",
                "Automatic quality chose {}p{} at {} kbps using a budget of {:.1} Mbps for {} destination(s). Review the estimate and last test in {}.",
                plan.height, plan.fps, plan.video_kbps, upload, copies, super::settings::auto_quality_place()
            ),
            cx,
        );
    }

    /// Mientras se emite a Kick, pregunta cada minuto si Kick te ve en directo.
    /// Kick puede dar el directo por terminado sin cerrar la conexión (le pasó
    /// a uno de casi 6 h): Streamlet no ve ningún error, así que se reconecta
    /// sólo la emisión a Kick.
    fn watch_kick(&mut self, cx: &mut Context<Self>) {
        let dest = self
            .engine
            .is_streaming()
            .then(|| self.config.destinations.iter().find(|d| d.enabled && d.platform == Platform::Kick && d.is_configured()))
            .flatten()
            .cloned();
        let (Some(dest), Some(slug)) = (dest, self.config.kick_reading_channel()) else {
            self.kick_watch = None;
            return;
        };
        let now = Instant::now();
        let watch = self.kick_watch.get_or_insert_with(|| KickWatch {
            live: crate::kick::live::LiveWatch::new(now),
            next: now + crate::kick::live::CHECK_EVERY,
            busy: false,
        });
        if watch.busy || now < watch.next {
            return;
        }
        watch.busy = true;
        watch.next = now + crate::kick::live::CHECK_EVERY;
        cx.spawn(async move |this, cx| {
            let live = cx
                .background_executor()
                .spawn(async move {
                    crate::kick::live::is_live(&slug)
                        .map_err(|e| log::debug!("Kick: no se pudo comprobar el directo: {e:#}"))
                        .ok()
                })
                .await;
            this.update(cx, |m, cx| m.kick_checked(live, dest, cx)).ok();
        })
        .detach();
    }

    fn kick_checked(&mut self, live: Option<bool>, dest: Destination, cx: &mut Context<Self>) {
        let Some(watch) = self.kick_watch.as_mut() else { return };
        watch.busy = false;
        if !watch.live.observe(live, Instant::now()) {
            return;
        }
        log::warn!("Kick dice que el canal no está en directo aunque se le envía vídeo: se reconecta la emisión a Kick");
        self.chat_notice(
            tr(
                "Kick dio tu directo por terminado aunque le seguía llegando el vídeo. Streamlet reconecta la emisión a Kick (unos segundos sin imagen allí); los demás destinos siguen igual.",
                "Kick ended your stream even though the video was still arriving. Streamlet reconnects the stream to Kick (a few seconds without picture there); the other destinations carry on.",
            )
            .to_string(),
            cx,
        );
        let (engine, config) = (self.engine.clone(), self.config.clone());
        cx.background_spawn(async move {
            if let Err(e) = engine.restart_destination(&dest, &config) {
                log::warn!("No se pudo reconectar a Kick: {e:#}");
            }
        })
        .detach();
    }

    fn chat_notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.chat.update(cx, |c, cx| c.push(super::chat::Line::Notice(text), cx));
    }

    pub fn live_plan(&self) -> Option<crate::setup::recommend::StreamPlan> {
        self.live_plan
    }

    pub fn quality_offer(&self) -> Option<QualityChange> {
        self.quality_offer
    }

    fn update_quality_offer(&mut self) {
        let Some(live) = self.live_plan.filter(|_| self.config.output.auto_quality) else {
            self.quality_offer = None;
            return;
        };
        let calm = matches!(self.engine.link_for(&self.config.upload_destinations()), Some(crate::engine::LinkEstimate::AtLeast(_)));
        let config = &self.config;
        self.quality_offer = quality_change(live, config.saved_upload(), calm, |upload| config.stream_plan_with(upload));
    }

    /// Reconecta el directo con otra calidad (corte de unos segundos). La
    /// grabación sigue. Subir olvida la subida guardada: se vuelve a aprender
    /// en este directo, con la calidad elegida.
    pub fn change_quality(&mut self, change: QualityChange, window: &mut Window, cx: &mut Context<Self>) {
        if !self.engine.is_streaming() || self.engine.recording_shares_stream() {
            return;
        }
        // Un clip empezado a mano se guarda antes de cortar.
        for kind in [ClipKind::Clip, ClipKind::Short] {
            if self.taking(kind) {
                self.toggle_take(kind, cx);
            }
        }
        self.learn_link(cx);
        if let QualityChange::Up { upload, .. } = change {
            let ids = self.config.upload_destinations();
            let route = self.config.network.set_budget(ids, upload);
            route.calm_since_ms = None;
            route.incident = None;
            self.dirty = true;
        }
        log::info!("Cambio de calidad en directo: {change:?}");
        self.engine.stop_stream();
        self.live_plan = None;
        self.quality_offer = None;
        cx.notify();
        // Reconectar sólo cuando la publicación anterior haya cerrado: con la
        // misma clave aún abierta, Twitch y Kick se quedan con la vieja y el
        // directo nuevo no se ve aunque conecte y envíe.
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let closed = cx.background_executor().spawn(async move { engine.wait_stream_closed() }).await;
            if !closed {
                log::warn!("La emisión anterior no terminó de cerrar a tiempo; se reconecta igualmente");
            }
            this.update_in(cx, |m, window, cx| {
                if !m.engine.is_streaming() {
                    m.start_stream(window, cx);
                    m.stats = m.engine.stats();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn upload_test(&self) -> &UploadTest {
        &self.upload_test
    }

    /// Mide la subida (la misma prueba que el asistente, alrededor de un
    /// minuto) y guarda sólo la que se sostuvo, para la calidad automática.
    /// En directo no: la prueba competiría con él por la subida.
    pub fn measure_upload(&mut self, cx: &mut Context<Self>) {
        if self.is_live() {
            return;
        }
        self.stop_upload_test();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.upload_stop = Some(stop.clone());
        self.upload_test = UploadTest::Running(crate::setup::speed::Progress::Ping);
        let (tx, rx) = async_channel::bounded(64);
        let probe = self
            .config
            .destinations
            .iter()
            .filter(|d| d.enabled)
            .find_map(|d| crate::engine::rtmp::parse_url(d.server.trim()).ok())
            .map(|url| (url.host, url.port));
        // Las pruebas no abren conexiones: el avance llega por `on_upload_progress`.
        #[cfg(not(test))]
        if let Err(e) = std::thread::Builder::new()
            .name("upload-test".into())
            .spawn(move || crate::setup::speed::run(tx, stop, probe))
        {
            self.upload_test = UploadTest::Failed(e.to_string());
        }
        #[cfg(test)]
        drop((tx, stop, probe));
        cx.spawn(async move |this, cx| {
            while let Ok(progress) = rx.recv().await {
                if this.update(cx, |this, cx| this.on_upload_progress(progress, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub fn on_upload_progress(&mut self, progress: crate::setup::speed::Progress, cx: &mut Context<Self>) {
        use crate::setup::speed::Progress;
        if !matches!(self.upload_test, UploadTest::Running(_)) {
            return;
        }
        self.upload_test = match progress {
            Progress::Done(speed) => {
                let kbps = crate::setup::recommend::sustained_upload_kbps(&speed);
                log::info!("Subida medida en Ajustes: {kbps} kbps");
                self.config.network.record_measurement(kbps, crate::setup::recommend::share_percent(&speed));
                self.dirty = true;
                self.upload_stop = None;
                UploadTest::Done(kbps)
            }
            Progress::Failed(error) => {
                self.upload_stop = None;
                UploadTest::Failed(error)
            }
            other => UploadTest::Running(other),
        };
        cx.notify();
    }

    fn stop_upload_test(&mut self) {
        if let Some(stop) = self.upload_stop.take() {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if matches!(self.upload_test, UploadTest::Running(_)) {
            self.upload_test = UploadTest::Idle;
        }
    }

    /// Guarda la subida que se aprende en directo. Si con ella la calidad
    /// automática habría elegido menos de lo que sale ahora, lo dice una vez:
    /// el siguiente directo ya sale ajustado.
    fn learn_link(&mut self, cx: &mut Context<Self>) {
        use crate::engine::LinkEstimate;
        let ids = self.config.upload_destinations();
        let Some(estimate) = self.engine.link_for(&ids) else { return };
        let saved = self.config.network.budget(&ids);
        if self.upload_route_at_start != ids {
            // Agregar o quitar destinos en directo cambia la ruta de subida.
            self.upload_at_start = saved;
            self.upload_route_at_start = ids.clone();
            self.link_hint = false;
        }
        let route = self.config.network.route(&ids);
        let at_ms = crate::config::now_ms();
        let start = route.and_then(|r| r.incident_start(at_ms)).or(self.upload_at_start);
        let update = upload_to_save(estimate, start, saved);
        let (observed, previous) = match estimate {
            LinkEstimate::Measured(k) => (k, route.and_then(|r| r.congestion)),
            LinkEstimate::AtLeast(k) => (k, route.and_then(|r| r.carried)),
        };
        let interrupted = matches!(estimate, LinkEstimate::Measured(_)) && route.is_some_and(|r| r.calm_since_ms.is_some());
        if observed < 300 || (!interrupted && update.is_none() && previous.is_some_and(|p| at_ms.saturating_sub(p.at_ms) < 60_000)) {
            return;
        }
        let route = self.config.network.set_budget(ids, update.or(saved));
        let observation = crate::config::UploadObservation { kbps: observed, at_ms };
        match estimate {
            LinkEstimate::Measured(_) => route.observe_congestion(observation, self.upload_at_start),
            LinkEstimate::AtLeast(_) => route.observe_calm(observation),
        }
        self.dirty = true;
        let Some(kbps) = update else { return };
        log::info!("Red {estimate:?}, presupuesto para la próxima emisión {kbps} kbps");
        if matches!(estimate, LinkEstimate::AtLeast(_)) { return; }
        let (Some(live), false, true) = (self.live_plan, self.link_hint, self.config.output.auto_quality) else { return };
        let next = self.config.stream_plan();
        let less = next.height * next.fps < live.height * live.fps || next.video_kbps * 10 < live.video_kbps * 8;
        if !less {
            return;
        }
        self.link_hint = true;
        self.chat_notice(
            trf!(
                "Detectamos congestión. Con un presupuesto de {:.1} Mbps podría haber saltos a {}p{} y {} kbps. «Bajar calidad» en Controles reconecta el directo a {}p{} con {} kbps.",
                "We detected congestion. With an estimated budget of {:.1} Mbps, {}p{} at {} kbps may stutter. “Lower quality” in Controls reconnects at {}p{} with {} kbps.",
                kbps as f64 / 1000.0, live.height, live.fps, live.video_kbps, next.height, next.fps, next.video_kbps
            ),
            cx,
        );
    }

    /// Páginas donde se prepara el directo de los destinos activos, sin repetir
    /// (YouTube puede tener dos señales).
    fn live_pages(&self, cx: &App) -> Vec<String> {
        let mut pages = Vec::new();
        for dest in self.config.destinations.iter().filter(|d| d.enabled) {
            let page = match (dest.platform, &self.twitch.read(cx).user, &self.config.youtube) {
                (Platform::Twitch, Some(user), _) => Some(user.edit_stream_info_url()),
                (Platform::YouTube, _, Some(account)) => {
                    account.live_page().or_else(|| Platform::YouTube.live_page().map(String::from))
                }
                (platform, _, _) => platform.live_page().map(String::from),
            };
            pages.extend(page.filter(|p| !pages.contains(p)));
        }
        pages
    }

    /// Abre `live_pages` en el navegador predeterminado.
    fn open_live_pages(&self, _window: &mut Window, cx: &mut Context<Self>) {
        for page in self.live_pages(cx) {
            cx.open_url(&page);
        }
    }

    /// Lo que conviene revisar antes de emitir: micrófono silenciado o sin
    /// señal, fuentes en negro o sin imagen y destinos activos sin clave.
    pub fn preflight(&self) -> Vec<String> {
        let mic_live = self.engine.mixer().mic.is_live();
        let health = self.engine.frame_health(self.config.active_scene());
        let mut problems = preflight_problems(&self.config, mic_live, &health);
        let enhanced = self.config.destinations.iter().filter(|d| d.enabled && d.uses_enhanced(&self.config));
        for dest in enhanced {
            if !crate::engine::enhanced_supported() {
                problems.push(trf!(
                    "{}: Enhanced Broadcasting necesita un codificador por hardware. Sin él varias calidades cargarían el procesador: se emitirá de la forma normal.",
                    "{}: Enhanced Broadcasting needs a hardware encoder. Without one, several qualities would load the processor: it will stream the normal way.",
                    dest.name
                ));
            }
        }
        problems
    }

    /// Para la grabación y avisa de dónde quedó.
    fn stop_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.engine.stop_record() {
            let reveal = path.clone();
            window.push_notification(
                Notification::success(path.file_name().unwrap_or_default().to_string_lossy().to_string())
                    .title(tr("Grabación guardada", "Recording saved"))
                    .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
                cx,
            );
        }
    }

    pub fn toggle_record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.engine.is_recording() {
            self.record_by_stream = false;
            self.stop_recording(window, cx);
        } else if let Err(error) = self.engine.start_record(&self.config) {
            window.push_notification(
                Notification::error(format!("{error:#}"))
                    .title(tr("No se pudo iniciar la grabación", "Couldn't start recording")),
                cx,
            );
        }
        self.warn_record_fallback(cx);
        self.stats = self.engine.stats();
        cx.notify();
    }

    /// Simula un arrastre completo en el preview (coordenadas de lienzo).
    #[cfg(test)]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    #[cfg(test)]
    pub fn test_drag(&mut self, from: (f32, f32), to: (f32, f32), free: bool, cx: &mut Context<Self>) {
        self.preview_mouse_down(from, 12., None, false, cx);
        self.preview_mouse_move(to, free, 10., cx);
        self.preview_mouse_up(cx);
    }

    /// Cada paso de un arrastre en el preview por separado: pulsar, mover (`Some`) o soltar (`None`).
    #[cfg(test)]
    pub fn test_drag_step(&mut self, step: Option<(f32, f32)>, pressed: bool, cx: &mut Context<Self>) {
        match (step, pressed) {
            (Some(pos), true) => self.preview_mouse_down(pos, 12., None, false, cx),
            (Some(pos), false) => self.preview_mouse_move(pos, true, 0., cx),
            (None, _) => self.preview_mouse_up(cx),
        }
    }

    fn dest_stats(&self, id: u64) -> Option<&DestStats> {
        self.stats.dests.iter().find(|d| d.id == id)
    }
}

/// Crea un manejador de eventos que actúa sobre `MainView`.
pub fn on<E: 'static>(
    main: &Entity<MainView>,
    f: impl Fn(&mut MainView, &E, &mut Window, &mut Context<MainView>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let main = main.clone();
    move |event, window, cx| main.update(cx, |m, cx| f(m, event, window, cx))
}

// =====================================================================
// Shell: raíz de la ventana
// =====================================================================

#[derive(PartialEq, Eq)]
enum CloseState {
    Open,
    Confirming,
    Stopping,
}

pub struct Shell {
    close_state: CloseState,
    main: Entity<MainView>,
    top: Entity<TopBar>,
    preview: Entity<PreviewView>,
    dock: Entity<Dock>,
    status: Entity<StatusBar>,
    /// Vúmetros (~60 Hz): su nivel lo pinta `Shell` encima del panel inferior.
    meters: Entity<Meters>,
    meter_slots: MeterSlots,
    chat_panel: Entity<LivePanel>,
    /// Panel de chat a la derecha del preview (alguna cuenta conectada y panel no oculto).
    show_chat: bool,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

/// Texto bajo el botón de emitir: qué pasará al pulsarlo.
fn stream_hint(active: usize, streaming: bool, hold_hint: bool) -> String {
    match active {
        _ if hold_hint && streaming => tr("Mantén pulsado para detener", "Hold to stop").to_string(),
        _ if hold_hint => tr("Mantén pulsado para iniciar", "Hold to start").to_string(),
        0 => tr("Ningún destino activo", "No active destinations").to_string(),
        1 if streaming => tr("Al parar, terminarás en 1 destino", "Stopping ends the stream on 1 destination").to_string(),
        n if streaming => trf!("Al parar, terminarás en {n} destinos", "Stopping ends the stream on {n} destinations"),
        1 => tr("Emitirás a 1 destino", "You'll stream to 1 destination").to_string(),
        n => trf!("Emitirás a {n} destinos a la vez", "You'll stream to {n} destinations at once"),
    }
}

fn chat_panel_visible(main: &Entity<MainView>, cx: &App) -> bool {
    let m = main.read(cx);
    m.config.ui.twitch_panel && m.has_chat_accounts()
}

impl Shell {
    pub fn new(config: Config, window: &mut Window, cx: &mut Context<Self>) -> Self {
        super::apply_zoom(&config.ui, window, cx);
        // Al cambiar el tamaño de la ventana, el zoom vuelve a ajustarse
        // (después, no dentro del aviso de tamaño, que el zoom también dispara).
        cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
            let main = this.main.clone();
            window.defer(cx, move |window, cx| {
                let ui = main.read(cx).config.ui.clone();
                super::apply_zoom(&ui, window, cx);
            });
        })
        .detach();
        let (engine, preview_rx) = Engine::new(&config);
        let main = cx.new(|cx| MainView::new(config, engine.clone(), cx));
        let top = cx.new(|cx| TopBar::new(main.clone(), cx));
        let meters = cx.new(|cx| Meters::new(engine.clone(), cx));
        let meter_slots = MeterSlots::default();
        let dock = cx.new(|cx| Dock::new(main.clone(), meters.clone(), meter_slots.clone(), cx));
        let status = cx.new(|cx| StatusBar::new(main.clone(), cx));
        let preview = cx.new(|cx| PreviewView::new(main.clone(), engine, preview_rx, meters.clone(), cx));
        let focus = cx.focus_handle();
        focus.focus(window, cx);

        // Twitch y YouTube: retoman las sesiones guardadas y se prepara el panel de chat.
        let (chat, twitch, youtube) = {
            let m = main.read(cx);
            (m.chat.clone(), m.twitch.clone(), m.youtube.clone())
        };
        let (twitch_account, youtube_account, kick_account) = {
            let config = &main.read(cx).config;
            (config.twitch.clone(), config.youtube.clone(), config.kick.clone())
        };
        let handle = window.window_handle();
        main.update(cx, |m, cx| {
            m.window = Some(handle);
            m.apply_global_shortcuts(cx);
        });
        twitch.update(cx, |t, cx| t.start(twitch_account, handle, cx));
        youtube.update(cx, |y, cx| y.start(youtube_account, handle, cx));
        let kick = main.read(cx).kick.clone();
        kick.update(cx, |k, cx| k.start(kick_account, handle, cx));
        main.update(cx, |m, cx| m.sync_chats(cx));
        let chat_panel = cx.new(|cx| LivePanel::new(main.clone(), chat, twitch, youtube, window, cx));
        let show_chat = chat_panel_visible(&main, cx);
        let _subs = vec![
            cx.observe(&main, |this: &mut Self, main, cx| {
                let show = chat_panel_visible(&main, cx);
                if show != this.show_chat {
                    this.show_chat = show;
                    cx.notify();
                }
            }),
            cx.observe(&meters, |_, _, cx| cx.notify()),
        ];
        // Al cambiar de app con ⌘ pulsado no llega la suelta de la tecla.
        cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if !window.is_window_active() {
                this.dock.update(cx, |dock, cx| dock.set_scene_hints(false, cx));
            }
            // Modo juego: mientras juegas (Streamlet en segundo plano), el preview
            // baja de ritmo y deja la gráfica al juego.
            let main = this.main.read(cx);
            let playing = !window.is_window_active() && main.config.output.content == crate::config::Content::Game;
            main.engine.set_background_preview(playing);
        })
        .detach();

        // El archivo de ajustes no se leyó entero: se dice qué se recuperó y dónde está la copia.
        if let Some(problem) = main.update(cx, |m, _| m.config.load_problem.take()) {
            window.defer(cx, move |window, cx| {
                window.push_notification(
                    Notification::warning(problem)
                        .title(tr("No se pudieron leer todos tus ajustes", "Some of your settings couldn't be read"))
                        .autohide(false),
                    cx,
                );
            });
        }

        // Instalación nueva: el asistente de configuración (y no las novedades).
        let seen = main.read(cx).config.ui.seen_version.clone();
        if main.read(cx).config.fresh {
            main.update(cx, |m, _| {
                m.config.fresh = false;
                m.config.ui.seen_version = env!("CARGO_PKG_VERSION").into();
                m.dirty = true;
            });
            let weak = main.downgrade();
            window.defer(cx, move |window, cx| {
                super::setup_wizard::open(weak, window, cx);
            });
        } else if super::whats_new::pending(&seen) {
            // Novedades, la primera vez que arranca una versión nueva.
            main.update(cx, |m, _| {
                m.config.ui.seen_version = env!("CARGO_PKG_VERSION").into();
                m.dirty = true;
            });
            window.defer(cx, move |window, cx| super::whats_new::open(Some(&seen), window, cx));
        } else if seen != env!("CARGO_PKG_VERSION") {
            main.update(cx, |m, _| {
                m.config.ui.seen_version = env!("CARGO_PKG_VERSION").into();
                m.dirty = true;
            });
        }

        let shell = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            shell.update(cx, |s, cx| s.request_close(window, cx)).ok();
            false
        });
        // El menú y ⌘Q también funcionan con el foco en un diálogo de ajustes.
        let shell = cx.weak_entity();
        App::on_action(cx, move |_: &super::Quit, cx| {
            let shell = shell.clone();
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, cx| {
                        shell.update(cx, |s, cx| s.request_close(window, cx)).ok();
                    })
                    .ok();
            });
        });
        cx.on_app_quit(|shell, cx| {
            let engine = shell.shutdown(cx);
            cx.background_spawn(async move { engine.wait_for_outputs() })
        })
        .detach();

        // Flags de depuración: --settings[=N], --stream, --record (se ejecutan tras abrir la ventana).
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a.starts_with("--settings") || a == "--stream" || a == "--record") {
            let main = main.clone();
            cx.spawn_in(window, async move |_, cx| {
                cx.background_executor().timer(Duration::from_millis(1200)).await;
                main.update_in(cx, |m, window, cx| {
                    if args.iter().any(|a| a == "--stream") {
                        m.toggle_stream(window, cx);
                    }
                    if args.iter().any(|a| a == "--record") {
                        m.toggle_record(window, cx);
                    }
                    if let Some(arg) = args.iter().find(|a| a.starts_with("--settings")) {
                        let tab = arg.split('=').nth(1).and_then(|t| t.parse().ok()).unwrap_or(0);
                        settings::open_tab(m, tab, window, cx);
                    }
                })
                .ok();
            })
            .detach();
        }

        Self {
            close_state: CloseState::Open, main, top, preview, dock, status, meters, meter_slots,
            chat_panel, show_chat, focus, _subs,
        }
    }
}

impl Shell {
    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_state != CloseState::Open {
            return;
        }
        let engine = &self.main.read(cx).engine;
        let detail = match (engine.is_streaming(), engine.is_recording()) {
            (true, true) => tr(
                "Se detendrá la retransmisión y se guardará la grabación antes de salir.",
                "The stream will stop and the recording will be saved before quitting.",
            ),
            (true, false) => tr(
                "Se detendrá la retransmisión antes de salir.",
                "The stream will stop before quitting.",
            ),
            (false, true) => tr(
                "Se guardará la grabación antes de salir.",
                "The recording will be saved before quitting.",
            ),
            (false, false) => return self.finish_close(window, cx),
        };
        self.close_state = CloseState::Confirming;
        let answer = window.prompt(
            PromptLevel::Warning,
            tr(concat!("¿Quieres salir de ", app_name!(), "?"), concat!("Quit ", app_name!(), "?")),
            Some(detail),
            &[
                PromptButton::cancel(tr("Cancelar", "Cancel")),
                PromptButton::new(tr("Detener y salir", "Stop and quit")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |shell, cx| {
            let confirmed = answer.await == Ok(1);
            shell
                .update_in(cx, |shell, window, cx| {
                    if confirmed {
                        shell.finish_close(window, cx);
                    } else {
                        shell.close_state = CloseState::Open;
                    }
                })
                .ok();
        })
        .detach();
    }

    fn shutdown(&mut self, cx: &mut Context<Self>) -> Engine {
        if self.close_state != CloseState::Stopping {
            self.close_state = CloseState::Stopping;
            // Los tokens renovados en segundo plano, antes del último guardado.
            let (twitch, youtube) = self.main.read_with(cx, |m, _| (m.twitch.clone(), m.youtube.clone()));
            twitch.update(cx, |t, cx| t.sync_tokens(cx));
            youtube.update(cx, |y, cx| y.sync_tokens(cx));
            self.main.update(cx, |m, _| {
                m.save_now();
                m.engine.shutdown();
            });
        }
        self.main.read(cx).engine.clone()
    }

    fn finish_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.shutdown(cx);
        window.close_all_dialogs(cx);
        cx.notify();
        let stopped = cx.background_spawn(async move { engine.wait_for_outputs() });
        window
            .spawn(cx, async move |cx| {
                stopped.await;
                cx.update(|window, _| window.remove_window()).ok();
            })
            .detach();
    }

    #[cfg(test)]
    pub fn main(&self) -> &Entity<MainView> {
        &self.main
    }

    /// Rectángulo del vídeo en pantalla tal como lo registró el último frame pintado.
    #[cfg(test)]
    pub fn preview_video_rect(&self, cx: &App) -> Option<Bounds<Pixels>> {
        self.preview_canvas_rect(self.main.read(cx).editing_canvas(), cx)
    }

    /// Rectángulo en pantalla de un lienzo visible en el preview.
    #[cfg(test)]
    pub fn preview_canvas_rect(&self, canvas: Canvas, cx: &App) -> Option<Bounds<Pixels>> {
        self.preview.read(cx).rects(cx).into_iter().find(|(c, _)| *c == canvas).map(|(_, r)| r)
    }

    #[cfg(test)]
    pub fn chat_panel(&self) -> Option<&Entity<LivePanel>> {
        self.show_chat.then_some(&self.chat_panel)
    }

    /// Estado de las columnas redimensionables del panel inferior.
    #[cfg(test)]
    pub fn dock_columns(&self, cx: &App) -> Entity<ResizableState> {
        self.dock.read(cx).columns.clone()
    }

    /// Veces que se han construido el panel inferior y la barra de estado.
    #[cfg(test)]
    pub fn dock_renders(&self, cx: &App) -> (usize, usize) {
        (self.dock.read(cx).renders, self.status.read(cx).renders)
    }

    #[cfg(test)]
    pub fn notify_dock(&self, cx: &mut App) {
        self.dock.update(cx, |_, cx| cx.notify());
    }

    /// Veces que se ha construido cada columna del panel inferior (escenas,
    /// fuentes, mezclador, destinos y controles).
    #[cfg(test)]
    pub fn dock_panel_renders(&self, cx: &App) -> [usize; 5] {
        self.dock.read(cx).panels.each_ref().map(|panel| panel.read(cx).renders)
    }

    /// Veces que se ha construido el preview.
    #[cfg(test)]
    pub fn preview_renders(&self, cx: &App) -> usize {
        self.preview.read(cx).renders
    }

    /// Dónde se pintan las barras de los vúmetros.
    #[cfg(test)]
    pub fn meter_slots(&self) -> [Option<(Bounds<Pixels>, Bounds<Pixels>)>; meters::BARS] {
        *self.meter_slots.borrow()
    }

    /// Simula un frame nuevo del preview (lo que hace el motor 30-60 veces por segundo).
    #[cfg(test)]
    pub fn notify_preview(&self, cx: &mut App) {
        self.preview.update(cx, |_, cx| cx.notify());
    }

    /// Vúmetros del mezclador.
    #[cfg(test)]
    pub fn dock_meters(&self) -> Entity<Meters> {
        self.meters.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.close_state == CloseState::Stopping {
            return v_flex().size_full().bg(cx.theme().background).items_center().justify_center()
                .child(tr(concat!("Cerrando ", app_name!(), "…"), concat!("Closing ", app_name!(), "…"))).into_any_element();
        }
        let main = &self.main;
        let top_style = StyleRefinement::default().w_full().h(px(TOP_HEIGHT)).flex_none();
        let dock_height = clamp_dock_height(main.read(cx).config.ui.dock_height, window.viewport_size().height.into());
        let radii = gpui_kit::component::window_corner_radii(window, cx);
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            // El fondo sigue las esquinas redondeadas de la ventana (Linux).
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .key_context("Midulive")
            .track_focus(&self.focus)
            // Arrastre del borde superior del panel inferior: cambia su altura.
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<DockResize>, _, cx| {
                let bottom: f32 = ev.bounds.bottom().into();
                let wanted = bottom - f32::from(ev.event.position.y) - STATUS_HEIGHT;
                let height = clamp_dock_height(wanted.max(DOCK_MIN_HEIGHT), ev.bounds.size.height.into()).round();
                this.main.update(cx, |m, _| {
                    if m.config.ui.dock_height != height {
                        m.config.ui.dock_height = height;
                        m.dirty = true;
                    }
                });
                cx.notify();
            }))
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| {
                let m = ev.modifiers;
                let only_cmd = m.platform && !(m.shift || m.alt || m.control);
                this.dock.update(cx, |dock, cx| dock.set_scene_hints(only_cmd, cx));
            }))
            .on_action(on(main, |m, _: &OpenSettings, window, cx| settings::open(m, window, cx)))
            .on_action(on(main, |_, _: &ShowAbout, window, cx| super::about::open(window, cx)))
            .on_action(on(main, |m, _: &ToggleStream, window, cx| m.stream_shortcut(window, cx)))
            .on_action(on(main, |m, _: &ToggleMic, _, cx| m.run_mouse_action(MouseAction::ToggleMic, cx)))
            .on_action(on(main, |m, _: &ToggleRecord, window, cx| m.toggle_record(window, cx)))
            .on_action(on(main, |m, _: &SaveClip, _, cx| m.save_clip(ClipKind::Clip, cx)))
            .on_action(on(main, |m, _: &SaveShort, _, cx| m.save_clip(ClipKind::Short, cx)))
            .on_action(on(main, |m, _: &StudioGoLive, _, cx| m.studio_go_live(cx)))
            .on_action(on(main, |m, _: &DeleteSelected, _, cx| m.delete_selected(cx)))
            .on_action(on(main, |m, _: &BringToFront, _, cx| m.arrange_selected(Arrange::ToFront, cx)))
            .on_action(on(main, |m, _: &BringForward, _, cx| m.arrange_selected(Arrange::Forward, cx)))
            .on_action(on(main, |m, _: &SendBackward, _, cx| m.arrange_selected(Arrange::Backward, cx)))
            .on_action(on(main, |m, _: &SendToBack, _, cx| m.arrange_selected(Arrange::ToBack, cx)))
            .on_action(on(main, |m, _: &FitToCanvas, _, cx| {
                if let Some(id) = m.selected {
                    m.fit_to_canvas(id, cx);
                }
            }))
            .on_action(on(main, |m, _: &Undo, _, cx| m.undo(cx)))
            .on_action(on(main, |m, _: &Redo, _, cx| m.redo(cx)))
            .on_action(on(main, |m, _: &CopyItem, window, cx| m.copy_selection(window, cx)))
            .on_action(on(main, |m, _: &PasteItem, _, cx| m.paste(cx)))
            .on_action(on(main, |m, _: &ToggleChatPanel, _, cx| m.toggle_chat_panel(cx)))
            .on_action(on(main, |m, _: &ChatZoomIn, _, cx| m.zoom_chat(1, cx)))
            .on_action(on(main, |m, _: &ChatZoomOut, _, cx| m.zoom_chat(-1, cx)))
            .on_action(on(main, |m, _: &NudgeLeft, _, cx| m.nudge(-1., 0., cx)))
            .on_action(on(main, |m, _: &NudgeRight, _, cx| m.nudge(1., 0., cx)))
            .on_action(on(main, |m, _: &NudgeUp, _, cx| m.nudge(0., -1., cx)))
            .on_action(on(main, |m, _: &NudgeDown, _, cx| m.nudge(0., 1., cx)))
            .on_action(on(main, |m, _: &Scene1, _, cx| m.select_scene_index(0, cx)))
            .on_action(on(main, |m, _: &Scene2, _, cx| m.select_scene_index(1, cx)))
            .on_action(on(main, |m, _: &Scene3, _, cx| m.select_scene_index(2, cx)))
            .on_action(on(main, |m, _: &Scene4, _, cx| m.select_scene_index(3, cx)))
            .on_action(on(main, |m, _: &Scene5, _, cx| m.select_scene_index(4, cx)))
            .on_action(on(main, |m, _: &Scene6, _, cx| m.select_scene_index(5, cx)))
            .on_action(on(main, |m, _: &Scene7, _, cx| m.select_scene_index(6, cx)))
            .on_action(on(main, |m, _: &Scene8, _, cx| m.select_scene_index(7, cx)))
            .on_action(on(main, |m, _: &Scene9, _, cx| m.select_scene_index(8, cx)))
            .child(AnyView::from(self.top.clone()).cached(top_style))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(PREVIEW_MIN_HEIGHT))
                    .w_full()
                    .child(self.preview.clone())
                    // Cacheado: si no, se volvería a construir con cada frame del preview.
                    .when(self.show_chat, |el| {
                        let style = StyleRefinement::default()
                            .w(px(super::live_panel::PANEL_WIDTH))
                            .flex_none()
                            .h_full()
                            .min_h_0();
                        el.child(AnyView::from(self.chat_panel.clone()).cached(style))
                    }),
            )
            .child(
                v_flex()
                    .relative()
                    .flex_none()
                    .w_full()
                    .h(px(dock_height + STATUS_HEIGHT))
                    .child(AnyView::from(self.dock.clone()).cached(StyleRefinement::default().w_full().h(px(dock_height))))
                    .child(
                        AnyView::from(self.status.clone())
                            .cached(StyleRefinement::default().w_full().flex_none().h(px(STATUS_HEIGHT))),
                    )
                    // El nivel de los vúmetros, encima de sus pistas (ver `MeterSlots`).
                    .child({
                        let slots = self.meter_slots.clone();
                        let db = self.meters.read(cx).db;
                        let audio = &main.read(cx).config.audio;
                        let mut active = [false; meters::BARS / 2];
                        active[..3].copy_from_slice(&[
                            audio.mic_enabled && !audio.mic_muted,
                            audio.system_enabled && !audio.system_muted,
                            true,
                        ]);
                        // Las barras de los canales que ya no están no se pintan.
                        let mut shown = [false; meters::BARS / 2];
                        shown[..3].fill(true);
                        for (i, app) in audio.apps.iter().take(crate::config::MAX_APP_CHANNELS).enumerate() {
                            active[3 + i] = !app.muted;
                            shown[3 + i] = true;
                        }
                        active[meters::RECORD_SLOT / 2] = true;
                        shown[meters::RECORD_SLOT / 2] = audio.split_mixes();
                        let gray = cx.theme().border;
                        canvas(
                            |_, _, _| {},
                            move |_, _, window, _| paint_meter_levels(window, &slots.borrow(), &shown, db, &active, gray),
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                    })
                    .child(
                        resize_handle::<DockResize, DockResize>("dock-height", Axis::Vertical)
                            .with_appearance(divider_handle())
                            .on_drag(DockResize, |drag, _, _, cx| {
                                cx.stop_propagation();
                                cx.new(|_| drag.clone())
                            })
                            // Doble clic: vuelve a la altura por defecto.
                            .on_double_click(on(main, |m, _: &ClickEvent, _, cx| {
                                m.config.ui.dock_height = 0.;
                                m.settings_changed(cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

/// Fuente que se arrastra en la lista para cambiar su orden.
#[derive(Clone)]
struct DraggedSource {
    id: u64,
    /// Su fila en la lista al empezar (0 = la de delante).
    row: usize,
    name: SharedString,
    icon: Icon,
}

impl Render for DraggedSource {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .h(px(30.))
            .max_w(px(260.))
            .pl_2()
            .pr_3()
            .gap_2()
            .rounded(theme.radius)
            .bg(palette::row_selected())
            .border_1()
            .border_color(palette::accent())
            .shadow_md()
            .opacity(0.92)
            .child(self.icon.clone().small().text_color(theme.muted_foreground))
            .child(div().min_w_0().truncate().text_sm().text_color(theme.foreground).child(self.name.clone()))
    }
}

/// Carga del arrastre que cambia la altura del panel inferior.
#[derive(Clone)]
struct DockResize;

impl Render for DockResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Altura del panel inferior (sin la barra de estado): la guardada o la de por
/// defecto, sin bajar del mínimo ni dejar el preview sin sitio.
fn clamp_dock_height(saved: f32, window_height: f32) -> f32 {
    let wanted = if saved.is_finite() && saved > 0. { saved } else { DOCK_HEIGHT };
    let max = (window_height - TOP_HEIGHT - STATUS_HEIGHT - PREVIEW_MIN_HEIGHT).max(DOCK_MIN_HEIGHT);
    wanted.clamp(DOCK_MIN_HEIGHT, max)
}

// =====================================================================
// Barra superior
// =====================================================================

struct TopBar {
    main: Entity<MainView>,
    _subs: [Subscription; 2],
}

impl TopBar {
    fn new(main: Entity<MainView>, cx: &mut Context<Self>) -> Self {
        let live = main.read(cx).live_signal.clone();
        let _subs = [cx.observe(&main, |_, _, cx| cx.notify()), cx.observe(&live, |_, _, cx| cx.notify())];
        Self { main, _subs }
    }
}

/// Que un clic en un control de la barra superior no llegue a la propia barra:
/// su `on_double_click` maximiza la ventana, y dos clics seguidos en un botón
/// (p. ej. «Horizontal») no deben hacerlo.
fn own_clicks<E: InteractiveElement>(el: E) -> E {
    el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

impl Render for TopBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = self.main.clone();
        let m = main.read(cx);
        let theme = cx.theme();
        let (cw, ch) = m.canvas();
        let stats = &m.stats;
        let badge = |label: String, color: Hsla| {
            h_flex()
                .gap_1p5()
                .px_2()
                .h(px(22.))
                .rounded(px(11.))
                .bg(color.opacity(0.16))
                .text_color(color)
                .text_xs()
                .font_semibold()
                .child(div().size(px(7.)).rounded_full().bg(color))
                .child(label)
        };
        TitleBar::new()
            .h(px(TOP_HEIGHT))
            .bg(theme.title_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(div().flex_none().font_bold().text_sm().child(crate::APP_NAME))
                    .child(div().flex_none().text_color(theme.muted_foreground).text_xs().child("/"))
                    .child(div().min_w_0().truncate().text_sm().text_color(theme.muted_foreground).child(m.config.active_scene().name.clone())),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .pr_3()
                    .when(stats.streaming, |el| {
                        el.child(badge(trf!("EN VIVO  {}", "LIVE  {}", format_clock(stats.stream_secs)), palette::live()))
                    })
                    .when(stats.recording, |el| {
                        el.child(badge(format!("REC  {}", format_clock(stats.record_secs)), palette::live()))
                    })
                    .map(|el| {
                        if !m.config.vertical.enabled {
                            return el.child(
                                div().text_xs().text_color(theme.muted_foreground).child(format!("{cw}×{ch}")),
                            );
                        }
                        // Con dos lienzos: qué lienzos se ven en el preview (uno o los dos, nunca ninguno).
                        let shown = m.shown_canvases();
                        let segment = |canvas: Canvas| {
                            let (id, icon) = match canvas {
                                Canvas::Main => ("canvas-main", AppIcon::Monitor),
                                Canvas::Vertical => ("canvas-vertical", AppIcon::Smartphone),
                            };
                            let on_ = shown.contains(&canvas);
                            let last = on_ && shown.len() == 1;
                            let name = canvas.label().to_lowercase();
                            let tip: SharedString = if last {
                                tr("Siempre se ve al menos un lienzo", "At least one canvas is always shown").into()
                            } else if on_ {
                                trf!("Ocultar el lienzo {name} del preview", "Hide the {name} canvas from the preview").into()
                            } else {
                                trf!("Ver también el lienzo {name} en el preview", "Also show the {name} canvas in the preview")
                                    .into()
                            };
                            h_flex()
                                .id(id)
                                .h(px(22.))
                                .px_2p5()
                                .gap_1p5()
                                .rounded(px(5.))
                                .text_xs()
                                .font_medium()
                                .map(|el| {
                                    if on_ {
                                        el.bg(theme.secondary_active)
                                            .text_color(theme.foreground)
                                            .shadow(vec![BoxShadow {
                                                color: hsla(0., 0., 0., 0.35),
                                                offset: point(px(0.), px(1.)),
                                                blur_radius: px(2.),
                                                spread_radius: px(0.),
                                                inset: false,
                                            }])
                                    } else {
                                        el.text_color(theme.muted_foreground)
                                            .hover(|s| s.bg(theme.secondary_hover).text_color(theme.foreground))
                                    }
                                })
                                .when(!last, |el| el.cursor_pointer())
                                .child(icon.icon().small())
                                .child(canvas.label())
                                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                                .on_click(on(&main, move |m, _: &ClickEvent, _, cx| m.toggle_canvas_shown(canvas, cx)))
                        };
                        el.child(own_clicks(
                            h_flex()
                                .id("canvas-toggle")
                                .flex_none()
                                .p(px(2.))
                                .gap(px(2.))
                                .rounded(px(7.))
                                .bg(theme.muted)
                                .border_1()
                                .border_color(theme.border)
                                .children(Canvas::ALL.map(segment)),
                        ))
                    })
                    .when(m.has_chat_accounts(), |el| {
                        el.child(own_clicks(
                            super::live_panel::toggle_button(m.config.ui.twitch_panel)
                                .on_click(on(&main, |m, _: &ClickEvent, _, cx| m.toggle_chat_panel(cx))),
                        ))
                    })
                    .child(own_clicks(
                        h_flex()
                            .id("undo-redo")
                            .child(
                                Button::new("undo")
                                    .ghost()
                                    .small()
                                    .icon(lucide("undo-2"))
                                    .tooltip(crate::i18n::tr_os(["Deshacer (⌘Z)", "Undo (⌘Z)"], ["Deshacer (Ctrl+Z)", "Undo (Ctrl+Z)"]))
                                    .disabled(!m.can_undo())
                                    .on_click(on(&main, |m, _: &ClickEvent, _, cx| m.undo(cx))),
                            )
                            .child(
                                Button::new("redo")
                                    .ghost()
                                    .small()
                                    .icon(lucide("redo-2"))
                                    .tooltip(crate::i18n::tr_os(["Rehacer (⇧⌘Z)", "Redo (⇧⌘Z)"], ["Rehacer (Ctrl+Mayús+Z)", "Redo (Ctrl+Shift+Z)"]))
                                    .disabled(!m.can_redo())
                                    .on_click(on(&main, |m, _: &ClickEvent, _, cx| m.redo(cx))),
                            ),
                    ))
                    .child(own_clicks(
                        Button::new("open-settings")
                            .ghost()
                            .small()
                            .icon(IconName::Settings)
                            .tooltip(crate::i18n::tr_os(["Ajustes (⌘,)", "Settings (⌘,)"], ["Ajustes (Ctrl+,)", "Settings (Ctrl+,)"]))
                            .on_click(on(&main, |m, _: &ClickEvent, window, cx| settings::open(m, window, cx))),
                    )),
            )
    }
}

// =====================================================================
// Preview
// =====================================================================

struct PreviewView {
    main: Entity<MainView>,
    engine: Engine,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(test)]
    renders: usize,
    _subs: [Subscription; 2],
}

/// Alto reservado sobre cada lienzo para su nombre cuando se ven los dos.
pub(super) const CANVAS_LABEL: f32 = 22.;
/// Separación entre lienzos cuando se ven los dos.
const CANVAS_GAP: f32 = 16.;

type CanvasRects = ArrayVec<(Canvas, Bounds<Pixels>), 2>;

/// Dónde se pinta cada lienzo dentro del contenedor. Uno solo ocupa todo lo
/// que puede ("contain"); varios van uno al lado del otro, a la misma altura y
/// con su nombre encima, centrados como grupo.
fn canvas_rects(container: Bounds<Pixels>, canvases: &[(Canvas, (u32, u32))]) -> CanvasRects {
    if let [(canvas, size)] = canvases {
        return [(*canvas, video_rect(container, *size))].into_iter().collect();
    }
    let (cw, ch): (f32, f32) = (container.size.width.into(), container.size.height.into());
    let aspects = canvases.iter().map(|(_, (w, h))| *w as f32 / (*h).max(1) as f32);
    let aspect_sum: f32 = aspects.clone().sum();
    let gap = CANVAS_GAP * canvases.len().saturating_sub(1) as f32;
    let h = (ch - CANVAS_LABEL).min((cw - gap) / aspect_sum.max(0.01)).max(1.);
    let total = h * aspect_sum + gap;
    let mut x = (cw - total) / 2.;
    let y = (ch - h - CANVAS_LABEL) / 2. + CANVAS_LABEL;
    canvases
        .iter()
        .zip(aspects)
        .map(|((canvas, _), aspect)| {
            let rect = Bounds {
                origin: point(container.origin.x + px(x), container.origin.y + px(y)),
                size: size(px(h * aspect), px(h)),
            };
            x += h * aspect + CANVAS_GAP;
            (*canvas, rect)
        })
        .collect()
}

/// Parte del escenario que ocupa el programa en modo estudio.
const PROGRAM_SHARE: f32 = 0.38;

/// Reparto del escenario: los lienzos de la vista previa (los que se editan)
/// y, en modo estudio, los del programa a su derecha, más pequeños. Siempre
/// con sitio encima para el rótulo cuando hay que distinguirlos.
pub(super) fn stage_layout(
    container: Bounds<Pixels>,
    canvases: &[(Canvas, (u32, u32))],
    studio: bool,
) -> (CanvasRects, CanvasRects) {
    if !studio {
        return (canvas_rects(container, canvases), CanvasRects::new());
    }
    let labeled = |area: Bounds<Pixels>| {
        if canvases.len() > 1 {
            return canvas_rects(area, canvases);
        }
        let inset = Bounds {
            origin: point(area.origin.x, area.origin.y + px(CANVAS_LABEL)),
            size: size(area.size.width, (area.size.height - px(CANVAS_LABEL)).max(px(1.))),
        };
        canvas_rects(inset, canvases)
    };
    let width: f32 = container.size.width.into();
    let program_w = ((width - CANVAS_GAP) * PROGRAM_SHARE).max(1.);
    let preview_w = (width - CANVAS_GAP - program_w).max(1.);
    let left = Bounds { origin: container.origin, size: size(px(preview_w), container.size.height) };
    let right = Bounds {
        origin: point(container.origin.x + px(preview_w + CANVAS_GAP), container.origin.y),
        size: size(px(program_w), container.size.height),
    };
    (labeled(left), labeled(right))
}

/// Nombre del lienzo encima de él; el que se edita, resaltado y con un punto de acento.
fn paint_canvas_label(
    text: SharedString,
    rect: Bounds<Pixels>,
    active: bool,
    foreground: Hsla,
    muted: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let mut font = window.text_style().font();
    if active {
        font.weight = FontWeight::SEMIBOLD;
    }
    let run = TextRun {
        len: text.len(),
        font,
        color: if active { foreground } else { muted },
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line_height = px(16.);
    let top = rect.origin.y - px(CANVAS_LABEL) + (px(CANVAS_LABEL - 4.) - line_height) / 2.;
    let mut x = rect.origin.x;
    if active {
        let dot = px(6.);
        let bounds = Bounds { origin: point(x, top + (line_height - dot) / 2.), size: size(dot, dot) };
        window.paint_quad(fill(bounds, palette::accent()).corner_radii(dot / 2.));
        x += dot + px(6.);
    }
    let line = window.text_system().shape_line(text, px(12.), &[run], None);
    let _ = line.paint(point(x, top), line_height, TextAlign::Left, None, window, cx);
}

/// Rectángulo del vídeo dentro del contenedor (ajuste "contain").
pub(super) fn video_rect(container: Bounds<Pixels>, canvas: (u32, u32)) -> Bounds<Pixels> {
    let (cw, ch): (f32, f32) = (container.size.width.into(), container.size.height.into());
    let aspect = canvas.0.max(1) as f32 / canvas.1.max(1) as f32;
    let (w, h) = if cw / ch.max(1.) > aspect { (ch * aspect, ch) } else { (cw, cw / aspect) };
    Bounds {
        origin: point(container.origin.x + px((cw - w) / 2.), container.origin.y + px((ch - h) / 2.)),
        size: size(px(w), px(h)),
    }
}

impl PreviewView {
    fn new(
        main: Entity<MainView>,
        engine: Engine,
        frames: async_channel::Receiver<()>,
        meters: Entity<Meters>,
        cx: &mut Context<Self>,
    ) -> Self {
        let signal = main.read(cx).preview_signal.clone();
        let _subs = [cx.observe(&main, |_, _, cx| cx.notify()), cx.observe(&signal, |_, _, cx| cx.notify())];
        // En los tests headless el planificador es determinista y no admite
        // despertares desde el hilo del compositor.
        #[cfg(not(test))]
        cx.spawn(async move |this, cx| {
            let mut n = 0u64;
            while frames.recv().await.is_ok() {
                n += 1;
                if n.is_multiple_of(30) && debug_ui() {
                    eprintln!("[ui] preview frame {n}");
                }
                // Los vúmetros se leen en el mismo repintado que el frame.
                if this.update(cx, |_, cx| {
                    cx.notify();
                    meters.update(cx, |m, cx| m.preview_frame(cx));
                }).is_err() {
                    break;
                }
            }
            if debug_ui() {
                eprintln!("[ui] preview loop ended after {n} frames");
            }
        })
        .detach();
        #[cfg(test)]
        drop((frames, meters));
        Self {
            main,
            engine,
            bounds: Rc::new(Cell::new(None)),
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }

    /// Rectángulos en pantalla de los lienzos visibles según el último frame pintado.
    fn rects(&self, cx: &App) -> CanvasRects {
        let Some(container) = self.bounds.get() else { return CanvasRects::new() };
        let m = self.main.read(cx);
        stage_layout(container, &m.shown_canvas_sizes(), m.studio_program.is_some()).0
    }

    /// X para quitar el mensaje del chat, en su esquina. Es de la interfaz: no sale en el directo.
    fn hide_chat_buttons(&self, cx: &App) -> Vec<AnyElement> {
        const SIZE: f32 = 24.;
        let m = self.main.read(cx);
        let Some(container) = self.bounds.get().filter(|_| m.chat_highlight.is_some()) else { return Vec::new() };
        let theme = cx.theme();
        let (fill, border, hover, glyph) = (theme.popover, theme.border, theme.secondary_hover, theme.popover_foreground);
        let button = |(canvas, rect): (Canvas, Bounds<Pixels>)| {
            let (x, y, w, _) = self.engine.chat_rect(canvas)?;
            let k = f32::from(rect.size.width) / m.config.canvas_size(canvas).0.max(1) as f32;
            let corner = rect.origin - container.origin + point(px((x + w) * k), px(y * k));
            let chat = m.chat.clone();
            Some(
                div()
                    .id(("hide-chat", canvas as usize))
                    .debug_selector(|| "hide-chat".into())
                    .absolute()
                    .left(corner.x - px(SIZE / 2.))
                    .top(corner.y - px(SIZE / 2.))
                    .size(px(SIZE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    // Del tema, como los demás botones; el borde lo separa del vídeo.
                    .bg(fill)
                    .border_1()
                    .border_color(border)
                    .shadow_md()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    // Pulsarla no selecciona la fuente que hay debajo.
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| chat.update(cx, |c, cx| c.hide_on_stream(cx)))
                    .tooltip(|window, cx| Tooltip::new(tr("Quitar del directo", "Remove from stream")).build(window, cx))
                    .child(Icon::new(IconName::Close).with_size(px(14.)).text_color(glyph))
                    .into_any_element(),
            )
        };
        self.rects(cx).into_iter().filter_map(button).collect()
    }

    /// Marca de las fuentes que sólo salen en Twitch: un marco discontinuo y una
    /// etiqueta. Es de la interfaz: no sale en el directo.
    fn twitch_marks(&self, cx: &App) -> Vec<AnyElement> {
        let m = self.main.read(cx);
        let Some(container) = self.bounds.get() else { return Vec::new() };
        let purple = rgb(super::TWITCH_PURPLE);
        let mut marks = Vec::new();
        for (canvas, rect) in self.rects(cx) {
            let k = f32::from(rect.size.width) / m.config.canvas_size(canvas).0.max(1) as f32;
            for source in m.config.active_scene().sources.iter().filter(|s| s.kind.twitch_only()) {
                let layout = source.layout(canvas);
                if !layout.visible || layout.w < 1. || layout.h < 1. {
                    continue;
                }
                let origin = rect.origin - container.origin + point(px(layout.x * k), px(layout.y * k));
                let tag = h_flex()
                    .absolute()
                    .top_0()
                    .left_0()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded_br(px(4.))
                    .bg(purple)
                    .text_color(gpui_kit::white())
                    .text_xs()
                    .child(super::twitch_glyph().with_size(px(11.)))
                    .child(tr("Sólo Twitch", "Twitch only"));
                marks.push(
                    div()
                        .debug_selector(|| "twitch-only".into())
                        .absolute()
                        .left(origin.x)
                        .top(origin.y)
                        .w(px(layout.w * k))
                        .h(px(layout.h * k))
                        .border_1()
                        .border_dashed()
                        .border_color(purple)
                        .child(tag)
                        .into_any_element(),
                );
            }
        }
        marks
    }

    /// Lienzo bajo el puntero; fuera de todos, el que se edita (p. ej. al
    /// agarrar un tirador que sobresale del lienzo).
    fn canvas_at(&self, position: Point<Pixels>, cx: &App) -> Canvas {
        self.rects(cx)
            .into_iter()
            .find(|(_, rect)| rect.contains(&position))
            .map_or_else(|| self.main.read(cx).editing_canvas(), |(canvas, _)| canvas)
    }

    /// La zona del preview donde pueden quedar los tiradores, en coordenadas
    /// de `canvas`: todo el escenario menos medio tirador por cada lado.
    fn handle_area(&self, canvas: Canvas, cx: &App) -> Option<Rect> {
        let container = self.bounds.get()?;
        let rect = self.rects(cx).into_iter().find(|(c, _)| *c == canvas)?.1;
        let rw: f32 = rect.size.width.into();
        if rw < 1. {
            return None;
        }
        let scale = self.main.read(cx).config.canvas_size(canvas).0 as f32 / rw;
        Some(handle_area_px(container, rect).map_scale(scale))
    }

    /// Convierte una posición de ventana a coordenadas de un lienzo y devuelve
    /// también cuántos píxeles de lienzo equivalen a un píxel de pantalla.
    fn to_canvas(&self, position: Point<Pixels>, canvas: Canvas, cx: &App) -> Option<((f32, f32), f32)> {
        let rect = self.rects(cx).into_iter().find(|(c, _)| *c == canvas)?.1;
        let (rw, rh): (f32, f32) = (rect.size.width.into(), rect.size.height.into());
        if rw < 1. || rh < 1. {
            return None;
        }
        let x: f32 = (position.x - rect.origin.x).into();
        let y: f32 = (position.y - rect.origin.y).into();
        let scale = self.main.read(cx).config.canvas_size(canvas).0 as f32 / rw;
        Some(((x * scale, y * scale), scale))
    }
}

impl Render for PreviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        if debug_ui() {
            static RENDERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n.is_multiple_of(30) {
                eprintln!("[ui] preview render {n}");
            }
        }
        let m = self.main.read(cx);
        let editing = m.editing_canvas();
        let canvas_size = m.config.canvas_size(editing);
        let canvases = m.shown_canvas_sizes();
        let selection = m.selected.and_then(|id| m.config.active_scene().sources.iter().find(|s| s.id == id)).map(|source| {
            let layout = source.layout(editing);
            ((layout.x, layout.y, layout.w, layout.h), layout.crop, source.locked)
        });
        let empty = m.config.active_scene().sources.is_empty();
        self.engine.preview_seen();
        let frames: ArrayVec<(Canvas, crate::engine::sys::PixelBuffer), 2> =
            canvases.iter().filter_map(|(c, _)| Some((*c, self.engine.preview_frame(*c)?))).collect();
        // Modo estudio: lo que sale en directo, a la derecha. Si la escena
        // preparada es la de directo, es la misma imagen.
        let studio = m.studio_program.is_some();
        let program_frames: ArrayVec<(Canvas, crate::engine::sys::PixelBuffer), 2> = if studio {
            canvases
                .iter()
                .filter_map(|(c, _)| {
                    let frame = self.engine.program_frame(*c).or_else(|| frames.iter().find(|(f, _)| f == c).map(|(_, f)| f.clone()))?;
                    Some((*c, frame))
                })
                .collect()
        } else {
            ArrayVec::new()
        };
        let live_color = palette::live();
        let hide_chat = self.hide_chat_buttons(cx);
        let twitch_marks = self.twitch_marks(cx);
        let muted = cx.theme().muted_foreground;
        let foreground = cx.theme().foreground;

        let engine = self.engine.clone();
        let bounds_cell = self.bounds.clone();
        let accent = palette::accent();
        div()
            .id("stage")
            .flex_1()
            .min_h(px(PREVIEW_MIN_HEIGHT))
            .w_full()
            .bg(palette::stage())
            .p(px(STAGE_PADDING))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    // Con los dos lienzos a la vista, se edita el que se pulsa;
                    // salvo un tirador de la fuente seleccionada, aunque
                    // sobresalga por encima del otro lienzo.
                    let editing = this.main.read(cx).editing_canvas();
                    let area = this.handle_area(editing, cx);
                    let on_handle = this.to_canvas(ev.position, editing, cx).is_some_and(|(pos, scale)| {
                        this.main.read(cx).handle_at(pos, HANDLE * scale, area).is_some()
                    });
                    let canvas = if on_handle { editing } else { this.canvas_at(ev.position, cx) };
                    this.main.update(cx, |m, cx| m.set_editing(canvas, cx));
                    let area = this.handle_area(canvas, cx);
                    if let Some((pos, scale)) = this.to_canvas(ev.position, canvas, cx) {
                        let alt = ev.modifiers.alt;
                        this.main.update(cx, |m, cx| m.preview_mouse_down(pos, HANDLE * scale, area, alt, cx));
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                if ev.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let canvas = this.main.read(cx).editing_canvas();
                if let Some((pos, scale)) = this.to_canvas(ev.position, canvas, cx) {
                    let free = ev.modifiers.shift;
                    this.main.update(cx, |m, cx| m.preview_mouse_move(pos, free, 8. * scale, cx));
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.main.update(cx, |m, cx| m.preview_mouse_up(cx))),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.main.update(cx, |m, cx| m.preview_mouse_up(cx))),
            )
            // Clic derecho: selecciona lo que hay debajo; el menú (que se monta en
            // el frame siguiente) ya la encuentra seleccionada.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let canvas = this.canvas_at(ev.position, cx);
                    this.main.update(cx, |m, cx| m.set_editing(canvas, cx));
                    if let Some((pos, _)) = this.to_canvas(ev.position, canvas, cx) {
                        this.main.update(cx, |m, cx| m.select_at(pos, cx));
                    }
                }),
            )
            .child(
                div()
                    .relative()
                    .size_full()
                    .child({
                        let canvases = canvases.clone();
                        canvas(
                            move |bounds, window, _| {
                                bounds_cell.set(Some(bounds));
                                let (rects, program_rects) = stage_layout(bounds, &canvases, studio);
                                let scale = window.scale_factor();
                                for ((canvas, rect), (_, size)) in rects.iter().zip(&canvases) {
                                    let pw = (f32::from(rect.size.width) * scale) as u32;
                                    let ph = (f32::from(rect.size.height) * scale) as u32;
                                    engine.set_preview_size(*canvas, pw.min(size.0), ph.min(size.1));
                                }
                                (rects, program_rects)
                            },
                            move |_, (rects, program_rects), window, cx| {
                                // Vista previa en los huecos 0 y 1; programa en el 2 y el 3.
                                let panes = [(&rects, &frames, 0usize), (&program_rects, &program_frames, 2)];
                                #[cfg(target_os = "macos")]
                                for (pane_rects, pane_frames, _) in panes {
                                    for (canvas, rect) in pane_rects.iter() {
                                        if let Some((_, frame)) = pane_frames.iter().find(|(c, _)| c == canvas) {
                                            window.paint_surface(*rect, frame.0.clone());
                                        }
                                    }
                                }
                                #[cfg(not(target_os = "macos"))]
                                for (pane_rects, pane_frames, first) in panes {
                                    for (slot, (canvas, rect)) in pane_rects.iter().enumerate() {
                                        if let Some((_, frame)) = pane_frames.iter().find(|(c, _)| c == canvas) {
                                            super::linux_preview::paint(first + slot, frame, *rect, window);
                                        }
                                    }
                                }
                                let two = rects.len() > 1;
                                if studio {
                                    for (canvas, rect) in &rects {
                                        let text: SharedString = if two {
                                            trf!("Vista previa: {}", "Preview: {}", canvas.label()).into()
                                        } else {
                                            tr("Vista previa", "Preview").into()
                                        };
                                        paint_canvas_label(text, *rect, *canvas == editing, foreground, muted, window, cx);
                                    }
                                    for (canvas, rect) in &program_rects {
                                        let text: SharedString = if two {
                                            trf!("Programa: {}", "Program: {}", canvas.label()).into()
                                        } else {
                                            tr("Programa (en directo)", "Program (live)").into()
                                        };
                                        paint_canvas_label(text, *rect, true, live_color, muted, window, cx);
                                    }
                                } else if two {
                                    for (canvas, rect) in &rects {
                                        paint_canvas_label(canvas.label().into(), *rect, *canvas == editing, foreground, muted, window, cx);
                                    }
                                }
                            },
                        )
                        .absolute()
                        .size_full()
                    })
                    .when(empty, |el| {
                        el.child(
                            v_flex()
                                .absolute()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .gap_1()
                                .text_color(muted)
                                .child(AppIcon::Layers.icon().with_size(px(28.)))
                                .child(div().text_sm().child(tr("Escena vacía", "Empty scene")))
                                .child(div().text_xs().child(tr(
                                    "Añade una fuente con «+» en el panel Fuentes",
                                    "Add a source with “+” in the Sources panel",
                                ))),
                        )
                    })
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let Some(((x, y, w, h), crop, locked)) = selection else { return };
                                let Some((_, rect)) =
                                    stage_layout(bounds, &canvases, studio).0.into_iter().find(|(c, _)| *c == editing)
                                else {
                                    return;
                                };
                                let k = f32::from(rect.size.width) / canvas_size.0.max(1) as f32;
                                let color = if locked { palette::warn() } else { accent };
                                let left = rect.origin.x + px(x * k);
                                let top = rect.origin.y + px(y * k);
                                let (bw, bh) = (px(w * k), px(h * k));
                                let t = px(1.5);
                                let quad = |x: Pixels, y: Pixels, w: Pixels, h: Pixels| Bounds {
                                    origin: point(x, y),
                                    size: size(w, h),
                                };
                                // Los lados recortados se marcan en verde.
                                for (edge, cropped) in [
                                    (quad(left, top, bw, t), crop.top > 0.),
                                    (quad(left, top + bh - t, bw, t), crop.bottom > 0.),
                                    (quad(left, top, t, bh), crop.left > 0.),
                                    (quad(left + bw - t, top, t, bh), crop.right > 0.),
                                ] {
                                    window.paint_quad(fill(edge, if cropped { palette::ok() } else { color }));
                                }
                                if !locked {
                                    let hs = px(HANDLE);
                                    let area = handle_area_px(bounds, rect).0;
                                    for ((hx, hy), edges) in handles_within((x * k, y * k, w * k, h * k), Some(area)) {
                                        // Esquinas cuadradas; laterales alargados en el sentido del borde.
                                        let (hw, hh) = match edges {
                                            TOP | BOTTOM => (hs * 1.6, hs * 0.7),
                                            LEFT | RIGHT => (hs * 0.7, hs * 1.6),
                                            _ => (hs, hs),
                                        };
                                        let (hx, hy) = (rect.origin.x + px(hx), rect.origin.y + px(hy));
                                        let handle = quad(hx - hw / 2., hy - hh / 2., hw, hh);
                                        window.paint_quad(fill(handle, gpui_kit::white()));
                                        let inner = quad(hx - hw / 2. + t, hy - hh / 2. + t, hw - t * 2., hh - t * 2.);
                                        window.paint_quad(fill(inner, color));
                                    }
                                }
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(twitch_marks)
                    .children(hide_chat),
            )
            .context_menu({
                let main = self.main.downgrade();
                move |menu, _, cx| {
                    let Some(m) = main.upgrade() else { return menu };
                    let (selected, can_paste) = {
                        let m = m.read(cx);
                        (m.selected.and_then(|id| Some((id, m.source_menu_info(id)?))), matches!(m.clipboard, Some(Clip::Source(_))))
                    };
                    match selected {
                        Some((id, info)) => source_menu(menu, &main, id, info),
                        None => menu.item(menu_item(&main, tr("Pegar", "Paste"), |m, _, cx| m.paste(cx)).action(Box::new(PasteItem)).disabled(!can_paste)),
                    }
                }
            })
    }
}

// =====================================================================
// Paneles inferiores
// =====================================================================

struct Dock {
    main: Entity<MainView>,
    columns: Entity<ResizableState>,
    /// Cada columna es una vista cacheada propia (ver `DockColumn`).
    panels: [Entity<DockColumn>; 5],
    meters: Entity<Meters>,
    /// Dónde quedó cada barra de los vúmetros (ver `paint_meter_levels`).
    meter_slots: MeterSlots,
    /// Señal en el micrófono y en el audio del sistema, y si el micro llega
    /// saturado, al último repintado.
    live: (bool, bool, bool),
    /// ⌘ pulsado: las escenas muestran su atajo (⌘1…⌘9).
    scene_hints: bool,
    /// Botón de mantener pulsado (emisión, clip o short): cuánto lleva
    /// pulsado (ver `Hold`) y cuál es.
    hold: Hold,
    hold_target: HoldTarget,
    /// Se soltó antes de tiempo: debajo se recuerda que hay que mantenerlo.
    hold_hint: bool,
    /// Al pulsar, inicia o detiene la emisión cuando se cumple el tiempo; al
    /// soltar, quita el aviso al rato. Soltar o volver a pulsar la cancela.
    hold_task: Option<Task<()>>,
    /// Veces que se ha construido (para comprobar qué se repinta).
    #[cfg(test)]
    renders: usize,
    _subs: [Subscription; 4],
}

/// Qué muestra cada columna del panel inferior.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DockPanel {
    Scenes,
    Sources,
    Mixer,
    Destinations,
    Controls,
}

impl DockPanel {
    const ALL: [DockPanel; 5] =
        [DockPanel::Scenes, DockPanel::Sources, DockPanel::Mixer, DockPanel::Destinations, DockPanel::Controls];
}

/// Una columna del panel inferior como vista cacheada propia. Cada una se
/// rehace sólo cuando cambia lo que muestra: en directo, el tick de cada
/// segundo rehace destinos y controles, no escenas, fuentes ni mezclador.
/// (GPUI rehace todas las vistas que contienen a una que cambia, así que con
/// el panel entero en una sola vista se reconstruían las cinco columnas.)
struct DockColumn {
    dock: WeakEntity<Dock>,
    main: Entity<MainView>,
    panel: DockPanel,
    #[cfg(test)]
    renders: usize,
    _subs: Vec<Subscription>,
}

impl DockColumn {
    fn new(dock: WeakEntity<Dock>, main: Entity<MainView>, panel: DockPanel, cx: &mut Context<Self>) -> Self {
        let mut _subs = vec![cx.observe(&main, |_, _, cx| cx.notify())];
        if matches!(panel, DockPanel::Destinations | DockPanel::Controls) {
            // En directo: kbps y estado de cada destino, y lo que muestran los controles.
            let live = main.read(cx).live_signal.clone();
            _subs.push(cx.observe(&live, |_, _, cx| cx.notify()));
        }
        if panel == DockPanel::Mixer {
            let audio = main.read(cx).audio_signal.clone();
            _subs.push(cx.observe(&audio, |_, _, cx| cx.notify()));
        }
        Self {
            dock,
            main,
            panel,
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }
}

impl Render for DockColumn {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let root = v_flex().size_full();
        let Some(dock) = self.dock.upgrade() else { return root };
        let main = self.main.clone();
        let d = dock.read(cx);
        let m = main.read(cx);
        let content = match self.panel {
            DockPanel::Scenes => d.scenes_panel(m, cx),
            DockPanel::Sources => d.sources_panel(m, cx),
            DockPanel::Mixer => d.mixer_panel(m, cx),
            DockPanel::Destinations => d.destinations_panel(m, cx),
            DockPanel::Controls => {
                // Relleno del botón de emisión: mientras se anima, un frame tras otro.
                let hold = d.hold.progress(cx.background_executor().now());
                match d.hold {
                    Hold::Idle => {}
                    Hold::Releasing { .. } if hold == 0. => {}
                    _ => window.request_animation_frame(),
                }
                d.controls_panel(m, hold, self.dock.clone(), cx)
            }
        };
        // Como raíz de una vista cacheada, ocupa todo el hueco de su columna.
        root.child(content)
    }
}

/// Lo que hay que mantener pulsado el botón para iniciar o detener la emisión.
pub const HOLD_TO_TOGGLE: Duration = Duration::from_millis(1200);
/// Lo que tarda la barra en vaciarse del todo al soltar antes de tiempo.
const HOLD_RELEASE: Duration = Duration::from_millis(250);
/// Lo que se ve el aviso «Mantén pulsado…» tras soltar antes de tiempo.
const HOLD_HINT: Duration = Duration::from_millis(2500);

/// Qué hace el botón de mantener pulsado que se está pulsando.
#[derive(Clone, Copy, PartialEq)]
enum HoldTarget {
    Stream,
    Take(ClipKind),
}

/// Estado del botón de mantener pulsado. Mientras no está en reposo, el panel
/// se repinta en cada frame para animar el relleno (sólo dura lo que la pulsación).
#[derive(Clone, Copy, Default, PartialEq)]
enum Hold {
    #[default]
    Idle,
    /// Pulsado desde este instante.
    Pressed(Instant),
    /// Soltado antes de tiempo: el relleno vuelve a cero desde `from`.
    Releasing { from: f32, at: Instant },
}

impl Hold {
    /// Fracción del botón rellena (0–1).
    fn progress(self, now: Instant) -> f32 {
        let secs = |since: Instant| now.saturating_duration_since(since).as_secs_f32();
        match self {
            Hold::Idle => 0.,
            Hold::Pressed(at) => (secs(at) / HOLD_TO_TOGGLE.as_secs_f32()).min(1.),
            Hold::Releasing { from, at } => (from - secs(at) / HOLD_RELEASE.as_secs_f32()).max(0.),
        }
    }
}

/// Rectángulo de cada barra de los vúmetros (micro, sistema y máster; L y R)
/// y la zona visible que la recorta, según el último repintado del panel.
///
/// El panel inferior está cacheado y sólo pinta las pistas, que no cambian; el
/// nivel lo pinta encima `Shell` (que se reconstruye en cada frame de todos
/// modos). Así los vúmetros (~60 Hz) no reconstruyen el panel: GPUI repinta
/// una vista cacheada si cambia cualquiera de sus descendientes, y entonces
/// rehace también todas las que contiene.
/// Un canal del mezclador (ver `MainView::toggle_route`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteChannel {
    Mic,
    System,
    App(u64),
}

/// Un 10 % con congestión, un 3 % para recuperar margen tras un minuto
/// tranquilo. El margen de prueba nunca se usa como medición. La cota de la mitad
/// es respecto a `at_start`, la guardada al empezar: respecto a la de cada
/// momento se encadenaba y un mal rato la hundía en un segundo.
pub fn upload_to_save(estimate: crate::engine::LinkEstimate, at_start: Option<u32>, saved: Option<u32>) -> Option<u32> {
    use crate::engine::LinkEstimate;
    let (kbps, threshold) = match estimate {
        LinkEstimate::Measured(k) if k < 300 => return None,
        LinkEstimate::Measured(_) => (estimate.learned(at_start)?, 10u64),
        LinkEstimate::AtLeast(_) => (estimate.learned(saved)?, 3u64),
    };
    if saved.is_some_and(|p| p == kbps || u64::from(p.abs_diff(kbps)) * 100 < u64::from(p) * threshold) {
        return None;
    }
    Some(kbps)
}

/// Reconectar el directo con otra calidad. Subir guarda `upload` como subida
/// (la que da el escalón siguiente; `None`: la olvida y sale lo elegido); en
/// el directo se vuelve a aprender. Bajar sale a lo que cabe en la aprendida.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityChange {
    Up { plan: crate::setup::recommend::StreamPlan, upload: Option<u32> },
    Down(crate::setup::recommend::StreamPlan),
}

/// Qué ofrecer, con lo que sale (`live`), la subida guardada (`saved`), si
/// el enlace lleva un rato holgado (`calm`) y la calidad para cada subida
/// (`plan_for`; `None`: la elegida). Bajar si lo que cabe es claramente menos
/// (menos píxeles por segundo o un 20 % menos de bitrate). Subir, si salió
/// rebajado y va holgado, al escalón siguiente: la menor subida que da algo
/// claramente mejor. Un retoque pequeño no merece cortar el directo.
pub fn quality_change(
    live: crate::setup::recommend::StreamPlan,
    saved: Option<u32>,
    calm: bool,
    plan_for: impl Fn(Option<u32>) -> crate::setup::recommend::StreamPlan,
) -> Option<QualityChange> {
    let pixels = |p: crate::setup::recommend::StreamPlan| p.height * p.fps;
    let fits = plan_for(saved);
    if pixels(fits) < pixels(live) || fits.video_kbps * 10 < live.video_kbps * 8 {
        return Some(QualityChange::Down(fits));
    }
    let better = |p: crate::setup::recommend::StreamPlan| pixels(p) > pixels(live) || p.video_kbps * 10 > live.video_kbps * 12;
    let chosen = plan_for(None);
    if !(live.lowered && calm && better(chosen)) {
        return None;
    }
    let Some(saved) = saved else { return Some(QualityChange::Up { plan: chosen, upload: None }) };
    const STEP: u32 = 250;
    let first = (saved / STEP + 1) * STEP;
    (first..=first.max(60_000))
        .step_by(STEP as usize)
        .map(|upload| (upload, plan_for(Some(upload))))
        .find(|(_, plan)| better(*plan))
        .map_or(Some(QualityChange::Up { plan: chosen, upload: None }), |(upload, plan)| {
            Some(QualityChange::Up { plan, upload: Some(upload) })
        })
}

/// Estado de «Medir subida» (Ajustes → Salida → Red).
#[derive(Clone, Debug, PartialEq)]
pub enum UploadTest {
    Idle,
    Running(crate::setup::speed::Progress),
    /// Subida guardada (kbps).
    Done(u32),
    Failed(String),
}

/// Una salida: el directo o la grabación.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    Stream,
    Record,
}

type MeterSlots = Rc<std::cell::RefCell<[Option<(Bounds<Pixels>, Bounds<Pixels>)>; meters::BARS]>>;

/// Barra de estado: vista cacheada propia, que se repinta cada segundo (CPU,
/// memoria, fps) sin reconstruir el resto de la ventana.
struct StatusBar {
    main: Entity<MainView>,
    /// Veces que se ha construido (para comprobar qué se repinta).
    #[cfg(test)]
    renders: usize,
    _subs: [Subscription; 2],
}

impl StatusBar {
    fn new(main: Entity<MainView>, cx: &mut Context<Self>) -> Self {
        let ticker = main.read(cx).ticker.clone();
        let _subs = [cx.observe(&main, |_, _, cx| cx.notify()), cx.observe(&ticker, |_, _, cx| cx.notify())];
        Self {
            main,
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }
}

impl Render for StatusBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        // Toca las esquinas inferiores de la ventana: las redondea con ella.
        let radii = gpui_kit::component::window_corner_radii(window, cx);
        // Vista cacheada: se maqueta como raíz y necesita su ancho explícito.
        status_bar(&self.main, cx).w_full().rounded_bl(radii.bottom_left).rounded_br(radii.bottom_right)
    }
}

/// Una columna del panel inferior. Las fijas conservan su ancho al cambiar el
/// tamaño de la ventana; las demás se reparten el espacio que queda.
struct Column {
    default: Option<f32>,
    min: f32,
    max: f32,
    fixed: bool,
}

/// Escenas, fuentes, mezclador, destinos y controles.
const COLUMNS: [Column; 5] = [
    Column { default: Some(190.), min: 140., max: 420., fixed: true },
    Column { default: None, min: 180., max: f32::MAX, fixed: false },
    Column { default: None, min: 220., max: f32::MAX, fixed: false },
    Column { default: None, min: 180., max: f32::MAX, fixed: false },
    Column { default: Some(236.), min: 200., max: 360., fixed: true },
];
/// Separación horizontal entre columnas (la mitad a cada lado de cada una).
const COLUMN_GAP: f32 = 8.;

impl Dock {
    fn new(main: Entity<MainView>, meters: Entity<Meters>, meter_slots: MeterSlots, cx: &mut Context<Self>) -> Self {
        let columns = cx.new(|_| ResizableState::default());
        let dock = cx.weak_entity();
        let panels = DockPanel::ALL.map(|panel| cx.new(|cx| DockColumn::new(dock.clone(), main.clone(), panel, cx)));
        let _subs = [
            // Los anchos guardados de las columnas.
            cx.observe(&main, |_, _, cx| cx.notify()),
            // De los vúmetros, el mezclador sólo muestra si hay señal; el nivel lo pinta `Shell`.
            cx.observe(&meters, |this: &mut Self, meters, cx| {
                let m = meters.read(cx);
                let live = (m.mic_live, m.system_live, m.mic_clipping);
                if live != this.live {
                    this.live = live;
                    this.notify_panel(DockPanel::Mixer, cx);
                }
            }),
            cx.observe(&columns, |_, _, cx| cx.notify()),
            // Recuerda los anchos al soltar un divisor.
            cx.subscribe(&columns, |this: &mut Self, columns, _: &ResizablePanelEvent, cx| {
                let sizes: Vec<f32> = columns.read(cx).sizes().iter().map(|w| f32::from(*w).round()).collect();
                this.main.update(cx, |m, cx| {
                    if sizes.len() == COLUMNS.len() && m.config.ui.dock_columns != sizes {
                        m.config.ui.dock_columns = sizes;
                        m.settings_changed(cx);
                    }
                });
            }),
        ];
        Self {
            main,
            columns,
            panels,
            meters,
            meter_slots,
            live: (false, false, false),
            scene_hints: false,
            hold: Hold::Idle,
            hold_hint: false,
            hold_target: HoldTarget::Stream,
            hold_task: None,
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }

    /// La columna `panel` muestra estado del propio panel (atajos, botón de emisión…).
    fn notify_panel(&self, panel: DockPanel, cx: &mut Context<Self>) {
        self.panels[panel as usize].update(cx, |_, cx| cx.notify());
    }

    /// Pulsar un botón de mantener: si se mantiene `HOLD_TO_TOGGLE`, inicia o
    /// detiene la emisión, o empieza o para el clip o el short.
    fn press_hold(&mut self, target: HoldTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.hold = Hold::Pressed(cx.background_executor().now());
        self.hold_target = target;
        self.hold_hint = false;
        self.hold_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOLD_TO_TOGGLE).await;
            this.update_in(cx, |dock, window, cx| {
                if !matches!(dock.hold, Hold::Pressed(_)) {
                    return;
                }
                dock.hold = Hold::Idle;
                match dock.hold_target {
                    HoldTarget::Stream => dock.main.update(cx, |m, cx| m.toggle_stream(window, cx)),
                    HoldTarget::Take(kind) => dock.main.update(cx, |m, cx| m.toggle_take(kind, cx)),
                }
                dock.notify_panel(DockPanel::Controls, cx);
            })
            .ok();
        }));
        self.notify_panel(DockPanel::Controls, cx);
    }

    /// Soltar el botón (o salir de él) antes de tiempo: no hace nada, el relleno
    /// se vacía y debajo se recuerda que hay que mantenerlo pulsado.
    fn release_hold(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.hold, Hold::Pressed(_)) {
            return;
        }
        let now = cx.background_executor().now();
        self.hold = Hold::Releasing { from: self.hold.progress(now), at: now };
        self.hold_hint = true;
        self.hold_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOLD_HINT).await;
            this.update(cx, |dock, cx| {
                dock.hold_hint = false;
                dock.notify_panel(DockPanel::Controls, cx);
            })
            .ok();
        }));
        self.notify_panel(DockPanel::Controls, cx);
    }

    fn set_scene_hints(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.scene_hints != show {
            self.scene_hints = show;
            self.notify_panel(DockPanel::Scenes, cx);
        }
    }

    /// Anchos con los que arrancan las columnas: los guardados, reajustados a
    /// la ventana actual (las fijas se respetan; las demás, en proporción).
    fn initial_widths(saved: &[f32], available: f32) -> [Option<f32>; 5] {
        if saved.len() != COLUMNS.len() || saved.iter().any(|w| !w.is_finite() || *w <= 0.) {
            return COLUMNS.each_ref().map(|c| c.default);
        }
        let width = |ix: usize| saved[ix].clamp(COLUMNS[ix].min, COLUMNS[ix].max);
        let fixed: f32 = (0..COLUMNS.len()).filter(|&ix| COLUMNS[ix].fixed).map(width).sum();
        let flexible: f32 = (0..COLUMNS.len()).filter(|&ix| !COLUMNS[ix].fixed).map(width).sum();
        let scale = ((available - fixed) / flexible).max(0.);
        std::array::from_fn(|ix| {
            let c = &COLUMNS[ix];
            Some(if c.fixed { width(ix) } else { (width(ix) * scale).max(c.min) })
        })
    }
}

/// Divisor (entre columnas o sobre el panel inferior): invisible en reposo (los
/// paneles son tarjetas separadas por un hueco) y una barra de acento al pasar
/// por encima o arrastrar.
fn divider_handle() -> ResizeHandleRenderer {
    Rc::new(|handle, _, _| {
        let (length, opacity) = match handle.state() {
            ResizeHandleState::Idle => (0., 0.),
            ResizeHandleState::Hovered => (36., 0.55),
            ResizeHandleState::Pressed => (52., 0.85),
            ResizeHandleState::Dragging => (72., 1.),
        };
        // Vertical: el tirador cambia alturas, así que la línea es horizontal.
        let horizontal = handle.axis() == Axis::Vertical;
        let line = div().flex_none().flex();
        let line = if horizontal { line.h(px(1.)).w_full().justify_center() } else { line.w(px(1.)).h_full().items_center() };
        Some(
            line.when(length > 0., |line| {
                let bar = div().flex_none().rounded_full().bg(palette::accent()).opacity(opacity);
                line.child(if horizontal {
                    bar.h(px(3.)).mt(px(-1.)).w(px(length))
                } else {
                    bar.w(px(3.)).ml(px(-1.)).h(px(length))
                })
            })
            .into_any_element(),
        )
    })
}

/// Tarjeta de un panel del dock: superficie algo más clara que la ventana, con
/// esquinas redondeadas y un borde muy suave, como las barras laterales de macOS.
fn card(content: Div, cx: &App) -> Div {
    let theme = cx.theme();
    content.bg(palette::panel()).rounded(theme.radius_lg).border_1().border_color(theme.border.opacity(0.7)).overflow_hidden()
}

fn column(ix: usize, width: Option<f32>, content: Div) -> ResizablePanel {
    let c = &COLUMNS[ix];
    resizable_panel()
        .px(px(COLUMN_GAP / 2.))
        .size_range(px(c.min)..px(c.max))
        .when_some(width, |panel, w| panel.size(px(w)))
        .when(c.fixed, |panel| panel.fixed())
        .child(content.flex_1())
}

/// `title` y `title_en`: el título en español y en inglés. El selector de los
/// tests usa siempre el español.
fn panel(
    title: &'static str,
    title_en: &'static str,
    actions: impl IntoElement,
    body: impl IntoElement,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    v_flex()
        // El selector sólo existe para comprobar en los tests que ocupa toda su columna.
        .debug_selector(move || format!("panel-{title}"))
        .h_full()
        .min_w_0()
        .overflow_hidden()
        .child(
            h_flex()
                .flex_none()
                .h(px(28.))
                .pl_3()
                .pr_1()
                .justify_between()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child(tr(title, title_en)),
                )
                .child(actions),
        )
        .child(div().flex_1().min_h_0().child(body))
}

fn tool(id: &'static str, icon: impl Into<Icon>, tip: &'static str) -> Button {
    Button::new(id).ghost().xsmall().icon(icon.into()).tooltip(tip)
}

/// Icono del set Lucide incluido en gpui-kit que no tiene variante en `IconName`.
fn lucide(name: &'static str) -> Icon {
    Icon::default().path(SharedString::from(format!("icons/{name}.svg")))
}

/// Opción de menú contextual que actúa sobre `MainView`.
fn menu_item(
    main: &WeakEntity<MainView>,
    label: &'static str,
    f: impl Fn(&mut MainView, &mut Window, &mut Context<MainView>) + 'static,
) -> PopupMenuItem {
    let main = main.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        main.update(cx, |m, cx| f(m, window, cx)).ok();
    })
}

fn scene_menu(menu: PopupMenu, main: &WeakEntity<MainView>, id: u64, can_paste: bool, can_delete: bool) -> PopupMenu {
    menu.item(menu_item(main, tr("Copiar escena", "Copy scene"), move |m, window, cx| m.copy_scene(id, window, cx)).action(Box::new(CopyItem)))
        .item(
            menu_item(main, tr("Pegar", "Paste"), move |m, _, cx| {
                m.focus_scene(id, cx);
                m.paste(cx);
            })
            .action(Box::new(PasteItem))
            .disabled(!can_paste),
        )
        .item(menu_item(main, tr("Duplicar", "Duplicate"), move |m, _, cx| {
            m.focus_scene(id, cx);
            m.duplicate_scene(cx);
        }))
        .separator()
        .item(menu_item(main, tr("Renombrar…", "Rename…"), move |m, window, cx| dialogs::rename_scene_id(m, id, window, cx)))
        .item(menu_item(main, tr("Eliminar", "Delete"), move |m, window, cx| m.delete_scene(id, window, cx)).disabled(!can_delete))
}

/// Lo que el menú de una fuente necesita saber (ver `MainView::source_menu_info`).
#[derive(Clone, Copy)]
struct SourceMenuInfo {
    can_paste: bool,
    /// Si se puede traer al frente, adelante, enviar atrás y al fondo.
    arrange: [bool; 4],
    /// Visible en el lienzo horizontal y en el vertical.
    visible: [bool; 2],
    /// Hay lienzo vertical.
    vertical: bool,
    /// El lienzo al que se aplican ajustar, rellenar y centrar.
    editing: Canvas,
}

/// Mostrar u ocultar la fuente en un lienzo: el ojo con la inicial del lienzo.
/// Botones «Directo» y «Grabación» de un canal del mezclador. `n`: único por canal.
/// Una columna del mezclador en vertical: arriba el nombre, en medio el
/// vúmetro y el volumen (con todo el alto que haya) y abajo los botones.
/// Cuánto se oye el directo (LUFS de los últimos 3 s), con su color: bajo,
/// bien o alto respecto a lo habitual en directos.
fn loudness_badge(lufs: Option<i32>, cx: &App) -> AnyElement {
    use crate::engine::loudness::{Verdict, verdict};
    let theme = cx.theme();
    let (text, color, tip) = match lufs {
        None => ("— LUFS".to_string(), theme.muted_foreground, tr("Sin sonido en el directo.", "No sound in the stream.")),
        Some(l) => {
            let (color, tip) = match verdict(l as f32) {
                Verdict::Quiet => (palette::warn(), tr(
                    "El directo suena bajo: los espectadores tendrán que subir el volumen. Lo habitual está entre −20 y −12 LUFS.",
                    "The stream sounds quiet: viewers will have to turn it up. The usual range is −20 to −12 LUFS.",
                )),
                Verdict::Good => (palette::ok(), tr(
                    "Volumen como el de otros directos (entre −20 y −12 LUFS).",
                    "Loudness like other streams (between −20 and −12 LUFS).",
                )),
                Verdict::Loud => (palette::warn(), tr(
                    "El directo suena alto: puede cansar y saturar. Lo habitual está entre −20 y −12 LUFS.",
                    "The stream sounds loud: it can tire listeners and distort. The usual range is −20 to −12 LUFS.",
                )),
            };
            (format!("{} LUFS", l.to_string().replace('-', "−")), color, tip)
        }
    };
    div()
        .id("stream-loudness")
        .debug_selector(|| "stream-loudness".into())
        .text_xs()
        .text_color(color)
        .child(text)
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .into_any_element()
}

fn mixer_column(top: Div, meter: Div, slider: Option<AnyElement>, bottom: Div) -> Div {
    v_flex()
        .flex_none()
        .w(px(84.))
        .h_full()
        .px_1()
        .py_2()
        .gap_1p5()
        .items_center()
        .child(top.w_full().h(px(40.)).flex_none().items_center())
        .child(h_flex().flex_1().min_h(px(48.)).gap_2().justify_center().child(meter).children(slider))
        .child(bottom.items_center())
}

fn route_buttons(main: &Entity<MainView>, key: &str, n: usize, channel: RouteChannel, routes: Routes, off: Hsla) -> Div {
    let button = |output: Output, on_now: bool| {
        let (id, icon, name, tip) = match (output, on_now) {
            (Output::Stream, true) => ("mixer-route-stream", AppIcon::Radio, "stream", tr("Se oye en el directo · clic para quitarlo", "Heard on the stream · click to take it off")),
            (Output::Stream, false) => ("mixer-route-stream", AppIcon::Radio, "stream", tr("No se oye en el directo · clic para añadirlo", "Not on the stream · click to add it")),
            (Output::Record, true) => ("mixer-route-record", AppIcon::Record, "record", tr("Se graba · clic para dejarlo fuera de la grabación", "Recorded · click to leave it out of the recording")),
            (Output::Record, false) => ("mixer-route-record", AppIcon::Record, "record", tr("No se graba · clic para grabarlo", "Not recorded · click to record it")),
        };
        let selector = format!("mixer-route-{key}-{name}");
        div().debug_selector(move || selector.clone()).child(
            Button::new((id, n))
                .ghost()
                .xsmall()
                .icon(icon.icon())
                .when(!on_now, |b| b.text_color(off).opacity(0.45))
                .tooltip(tip)
                .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.toggle_route(channel, output, cx))),
        )
    };
    h_flex().gap_0p5().child(button(Output::Stream, routes.stream)).child(button(Output::Record, routes.record))
}

fn canvas_eye(main: &Entity<MainView>, ix: usize, id: u64, canvas: Canvas, visible: bool) -> Button {
    let (button, letter, hide, show) = match canvas {
        Canvas::Main => (
            "source-eye-h",
            "H",
            tr("Ocultar en el lienzo horizontal", "Hide on the horizontal canvas"),
            tr("Mostrar en el lienzo horizontal", "Show on the horizontal canvas"),
        ),
        Canvas::Vertical => (
            "source-eye-v",
            "V",
            tr("Ocultar en el lienzo vertical", "Hide on the vertical canvas"),
            tr("Mostrar en el lienzo vertical", "Show on the vertical canvas"),
        ),
    };
    Button::new((button, ix))
        .ghost()
        .xsmall()
        .icon(if visible { IconName::Eye } else { IconName::EyeOff })
        .label(letter)
        .tooltip(if visible { hide } else { show })
        .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.set_visible_on(id, canvas, !visible, cx)))
}

fn source_menu(menu: PopupMenu, main: &WeakEntity<MainView>, id: u64, info: SourceMenuInfo) -> PopupMenu {
    // Con dos lienzos se dice a cuál se aplica el ajuste: al que se está editando.
    let (fit, fill, center) = match (info.vertical, info.editing) {
        (false, _) => (tr("Ajustar al lienzo", "Fit to canvas"), tr("Rellenar el lienzo", "Fill canvas"), tr("Centrar", "Center")),
        (true, Canvas::Main) => (
            tr("Ajustar al lienzo horizontal", "Fit to horizontal canvas"),
            tr("Rellenar el lienzo horizontal", "Fill horizontal canvas"),
            tr("Centrar en el lienzo horizontal", "Center on horizontal canvas"),
        ),
        (true, Canvas::Vertical) => (
            tr("Ajustar al lienzo vertical", "Fit to vertical canvas"),
            tr("Rellenar el lienzo vertical", "Fill vertical canvas"),
            tr("Centrar en el lienzo vertical", "Center on vertical canvas"),
        ),
    };
    let arrange = |label: &'static str, how: Arrange, action: Box<dyn Action>, enabled: bool| {
        menu_item(main, label, move |m, _, cx| m.arrange_source(id, how, cx)).action(action).disabled(!enabled)
    };
    let menu = menu
        .item(menu_item(main, tr("Copiar fuente", "Copy source"), move |m, window, cx| m.copy_source(id, window, cx)).action(Box::new(CopyItem)))
        .item(menu_item(main, tr("Pegar", "Paste"), |m, _, cx| m.paste(cx)).action(Box::new(PasteItem)).disabled(!info.can_paste))
        .separator()
        .item(
            menu_item(main, fit, move |m, _, cx| {
                m.focus_source(id, cx);
                m.fit_to_canvas(id, cx);
            })
            .action(Box::new(FitToCanvas)),
        )
        .item(menu_item(main, fill, move |m, _, cx| {
            m.focus_source(id, cx);
            m.fill_canvas(id, cx);
        }))
        .item(menu_item(main, center, move |m, _, cx| {
            m.focus_source(id, cx);
            m.center_source(id, cx);
        }))
        .separator()
        .item(arrange(tr("Traer al frente", "Bring to front"), Arrange::ToFront, Box::new(BringToFront), info.arrange[0]))
        .item(arrange(tr("Traer adelante", "Bring forward"), Arrange::Forward, Box::new(BringForward), info.arrange[1]))
        .item(arrange(tr("Enviar atrás", "Send backward"), Arrange::Backward, Box::new(SendBackward), info.arrange[2]))
        .item(arrange(tr("Enviar al fondo", "Send to back"), Arrange::ToBack, Box::new(SendToBack), info.arrange[3]))
        .separator();
    let [on_main, on_vertical] = info.visible;
    let menu = if info.vertical {
        menu.item(
            menu_item(main, tr("Visible en el lienzo horizontal", "Visible on the horizontal canvas"), move |m, _, cx| {
                m.set_visible_on(id, Canvas::Main, !on_main, cx)
            })
            .checked(on_main),
        )
        .item(
            menu_item(main, tr("Visible en el lienzo vertical", "Visible on the vertical canvas"), move |m, _, cx| {
                m.set_visible_on(id, Canvas::Vertical, !on_vertical, cx)
            })
            .checked(on_vertical),
        )
    } else {
        menu.item(menu_item(main, if on_main { tr("Ocultar", "Hide") } else { tr("Mostrar", "Show") }, move |m, _, cx| {
            m.set_visible_on(id, Canvas::Main, !on_main, cx)
        }))
    };
    menu.separator()
        .item(menu_item(main, tr("Propiedades…", "Properties…"), move |m, window, cx| {
            m.focus_source(id, cx);
            dialogs::edit_source(m, id, window, cx);
        }))
        .item(
            menu_item(main, tr("Eliminar", "Delete"), move |m, _, cx| {
                m.focus_source(id, cx);
                m.delete_selected(cx);
            })
            .action(Box::new(DeleteSelected)),
        )
}

/// Problemas que conviene revisar antes de emitir (vacío: todo en orden).
pub fn preflight_problems(config: &Config, mic_live: bool, health: &[(u64, FrameHealth)]) -> Vec<String> {
    let mut problems = Vec::new();
    let audio = &config.audio;
    if audio.mic_enabled && audio.mic_muted {
        problems.push(tr("El micrófono está silenciado.", "The microphone is muted.").to_string());
    } else if audio.mic_enabled && !mic_live {
        problems.push(
            tr(
                concat!("El micrófono no recibe señal: revisa que esté conectado y que ", app_name!(), " tenga permiso."),
                concat!("The microphone has no signal: check that it's connected and that ", app_name!(), " has permission."),
            )
            .into(),
        );
    }
    let scene = config.active_scene();
    for (id, state) in health {
        let Some(source) = scene.sources.iter().find(|s| s.id == *id) else { continue };
        match state {
            FrameHealth::Missing if matches!(source.kind, SourceKind::Browser(_)) => problems.push(if cfg!(target_os = "macos") {
                trf!(
                    "«{}» no muestra la página: revisa la dirección.",
                    "“{}” isn't showing the page: check the address.",
                    source.name
                )
            } else {
                trf!(
                    "«{}» no muestra la página: revisa la dirección y que esté instalado Google Chrome, Chromium, Brave o Microsoft Edge.",
                    "“{}” isn't showing the page: check the address and that Google Chrome, Chromium, Brave or Microsoft Edge is installed.",
                    source.name
                )
            }),
            FrameHealth::Missing => problems.push(trf!(
                "«{}» no muestra imagen: revisa el permiso, el dispositivo o la ventana capturada.",
                "“{}” shows no image: check the permission, the device or the captured window.",
                source.name
            )),
            FrameHealth::Black => problems.push(trf!("«{}» se ve en negro.", "“{}” is showing black.", source.name)),
            FrameHealth::Ok => {}
        }
    }
    for dest in config.destinations.iter().filter(|d| d.enabled) {
        if dest.key.trim().is_empty() {
            problems.push(trf!("{}: falta la clave de emisión.", "{}: stream key missing.", dest.name));
        } else if dest.server.trim().is_empty() {
            problems.push(trf!("{}: falta la URL del servidor.", "{}: server URL missing.", dest.name));
        } else if let (false, Err(e)) = (dest.uses_enhanced(config), crate::engine::rtmp::parse_url(&dest.server)) {
            problems.push(trf!("{}: {e}. Ahí no se emitirá.", "{}: {e}. It won't be streamed to.", dest.name));
        } else if config.dest_canvas(dest) == Canvas::Main
            && config.output.encoder.is_hevc()
            && !dest.platform.supports_hevc()
            && !dest.uses_enhanced(config)
        {
            problems.push(trf!(
                "{} no admite HEVC: elige H.264 en Ajustes → Salida.",
                "{} doesn't support HEVC: choose H.264 in Settings → Output.",
                dest.name
            ));
        }
        if dest.test_mode() {
            problems.push(trf!(
                "{} está en modo prueba: no saldrás en directo ahí.",
                "{} is in test mode: you won't go live there.",
                dest.name
            ));
        }
    }
    problems
}

/// "1.234" (separador de miles español; en inglés, "1,234").
pub fn format_count(n: u64) -> String {
    let separator = if crate::i18n::is_english() { ',' } else { '.' };
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(c);
    }
    out
}

/// Cada cuenta atrás de todas las escenas y si se ve (visible en la escena activa).
fn countdowns_shown(config: &Config) -> HashMap<u64, bool> {
    config
        .scenes
        .iter()
        .flat_map(|scene| {
            let active = scene.id == config.active_scene;
            scene
                .sources
                .iter()
                .filter(|s| matches!(s.kind, SourceKind::Countdown(_)))
                .map(move |s| (s.id, active && s.visible))
        })
        .collect()
}

/// Lo que influye en el tamaño de la caja de una cuenta atrás (no los colores).
fn countdown_layout(c: &Countdown) -> (Vec<String>, CountdownStyle) {
    let mut style = c.style.clone();
    (style.rgb, style.bg_rgb, style.bg_opacity, style.bg_radius) = (0, 0, 0., 0.);
    if !style.background {
        style.bg_padding = 0.;
    }
    (c.layout_texts(), style)
}

fn relayout_countdown(source: &mut Source, before: &Countdown, after: &Countdown) -> bool {
    if countdown_layout(before) == countdown_layout(after) {
        return false;
    }
    let Some(new) = compositor::countdown_size(after) else { return false };
    // Escala actual de la caja respecto a su contenido: se conserva al cambiar el texto.
    let old = compositor::countdown_size(before).unwrap_or(new);
    let scale = (source.w / old.0.max(1.)).min(source.h / old.1.max(1.));
    let (w, h) = ((new.0 * scale).round().max(1.), (new.1 * scale).round().max(1.));
    let (cx, cy) = (source.x + source.w / 2., source.y + source.h / 2.);
    source.set_rect(((cx - w / 2.).round(), (cy - h / 2.).round(), w, h));
    true
}

fn source_icon(kind: &SourceKind) -> Icon {
    match kind {
        SourceKind::Display { .. } => AppIcon::Monitor.icon(),
        SourceKind::Window { .. } => AppIcon::Window.icon(),
        SourceKind::Camera { .. } => AppIcon::Camera.icon(),
        SourceKind::Image { .. } => AppIcon::Image.icon(),
        SourceKind::Video { .. } => AppIcon::Film.icon(),
        SourceKind::Color { .. } => Icon::new(IconName::Palette),
        SourceKind::Text { .. } => AppIcon::Type.icon(),
        SourceKind::Countdown(_) => AppIcon::Timer.icon(),
        SourceKind::Chat(_) => AppIcon::MessageSquare.icon(),
        SourceKind::ChatFeed(_) => AppIcon::MessagesSquare.icon(),
        SourceKind::Browser(_) => lucide("globe"),
        SourceKind::TwitchAlerts(_) => super::twitch_glyph(),
    }
}

impl Dock {
    fn scenes_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let actions = h_flex()
            .gap_0p5()
            .child(tool("scene-add", IconName::Plus, tr("Nueva escena", "New scene")).on_click(on(main, |m, _: &ClickEvent, _, cx| m.add_scene(cx))))
            .child(tool("scene-dup", IconName::Copy, tr("Duplicar escena", "Duplicate scene")).on_click(on(main, |m, _: &ClickEvent, _, cx| m.duplicate_scene(cx))))
            .child(
                tool("scene-rename", AppIcon::Pencil.icon(), tr("Renombrar escena", "Rename scene"))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| dialogs::rename_scene(m, window, cx))),
            )
            .child(
                tool("scene-del", IconName::Delete, tr("Eliminar escena", "Delete scene"))
                    .disabled(m.config.scenes.len() <= 1)
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| {
                        let id = m.config.active_scene;
                        m.delete_scene(id, window, cx);
                    })),
            )
            .child(
                div().debug_selector(|| "studio-toggle".into()).child(
                    tool(
                        "studio-toggle",
                        lucide("columns-2"),
                        if m.studio_program.is_some() {
                            tr("Salir del modo estudio", "Leave studio mode")
                        } else {
                            tr("Modo estudio: prepara una escena antes de que salga en directo", "Studio mode: prepare a scene before it goes live")
                        },
                    )
                    .when(m.studio_program.is_some(), |b| b.text_color(palette::accent()))
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.toggle_studio(cx))),
                ),
            );
        let program = m.studio_program;
        let can_paste = m.has_clip();
        let can_delete = m.config.scenes.len() > 1;
        let rows = m.config.scenes.iter().enumerate().map(|(ix, scene)| {
            let active = scene.id == m.config.active_scene;
            let on_air = program == Some(scene.id);
            let id = scene.id;
            h_flex()
                .id(("scene", ix))
                .h(px(30.))
                .px_2()
                .gap_2()
                .rounded(theme.radius)
                .cursor_pointer()
                .when(active, |el| el.bg(palette::row_selected()))
                .when(!active, |el| el.hover(|s| s.bg(palette::row_hover())))
                .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.focus_scene(id, cx)))
                // El menú no cambia de escena: en directo, se emitiría.
                .on_mouse_down(MouseButton::Right, on(main, move |m, _: &MouseDownEvent, _, cx| {
                    m.target = EditTarget::Scenes;
                    cx.notify();
                }))
                .child(
                    div()
                        .size(px(6.))
                        .rounded_full()
                        .bg(if active { palette::accent() } else { theme.border }),
                )
                .child(div().flex_1().min_w_0().truncate().text_sm().child(scene.name.clone()))
                .when(on_air, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .px_1()
                            .rounded(px(4.))
                            .bg(super::palette::live())
                            .text_xs()
                            .text_color(gpui_kit::white())
                            .child(tr("PROGRAMA", "PROGRAM")),
                    )
                })
                .when(self.scene_hints && ix < 9, |el| {
                    el.child(div().text_xs().text_color(theme.muted_foreground).child(format!("{}{}", if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+" }, ix + 1)))
                })
                .context_menu({
                    let weak = main.downgrade();
                    move |menu, _, _| scene_menu(menu, &weak, id, can_paste, can_delete)
                })
        });
        let list = v_flex().size_full().p_1().gap_0p5().overflow_y_scrollbar().children(rows);
        // Modo estudio: la escena preparada (la elegida) pasa a directo.
        let go_live = program.filter(|p| *p != m.config.active_scene).map(|_| {
            div().p_1().debug_selector(|| "studio-go-live".into()).child(
                Button::new("studio-go-live")
                    .primary()
                    .small()
                    .w_full()
                    .icon(lucide("arrow-big-right"))
                    .label(tr("Pasar a directo", "Go live with it"))
                    .tooltip(tr("Con la transición de la barra inferior", "With the transition set in the bottom bar"))
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.studio_go_live(cx))),
            )
        });
        let list = v_flex().size_full().child(div().flex_1().min_h_0().child(list)).children(go_live);
        let body = div().id("scenes-list").size_full().child(list).context_menu({
            let weak = main.downgrade();
            move |menu, _, _| {
                menu.item(menu_item(&weak, tr("Nueva escena", "New scene"), |m, _, cx| m.add_scene(cx)))
                    .item(menu_item(&weak, tr("Pegar", "Paste"), |m, _, cx| m.paste(cx)).action(Box::new(PasteItem)).disabled(!can_paste))
            }
        });
        panel("Escenas", "Scenes", actions, body, cx)
    }

    fn sources_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let has_selection = m.selected.is_some();
        let weak = main.downgrade();
        let add = Button::new("source-add").ghost().xsmall().icon(IconName::Plus).tooltip(tr("Añadir fuente", "Add source")).dropdown_menu(
            move |menu, _, _| {
                let item = |label: &'static str, icon: Icon, kind: dialogs::NewSource| {
                    let weak = weak.clone();
                    PopupMenuItem::new(label).icon(icon.mr_1()).on_click(move |_, window, cx| {
                        weak.update(cx, |m, cx| dialogs::add_source(m, kind, window, cx)).ok();
                    })
                };
                menu.item(item(tr("Captura de pantalla", "Screen capture"), AppIcon::Monitor.icon(), dialogs::NewSource::Display))
                    .item(item(tr("Captura de ventana", "Window capture"), AppIcon::Window.icon(), dialogs::NewSource::Window))
                    .item(item(tr("Cámara", "Camera"), AppIcon::Camera.icon(), dialogs::NewSource::Camera))
                    .separator()
                    .item(item(tr("Imagen", "Image"), AppIcon::Image.icon(), dialogs::NewSource::Image))
                    .item(item(tr("Vídeo", "Video"), AppIcon::Film.icon(), dialogs::NewSource::Video))
                    .item(item(tr("Texto", "Text"), AppIcon::Type.icon(), dialogs::NewSource::Text))
                    .item(item("Color", Icon::new(IconName::Palette), dialogs::NewSource::Color))
                    .item(item(tr("Cuenta atrás", "Countdown"), AppIcon::Timer.icon(), dialogs::NewSource::Countdown))
                    .item(item("Chat", AppIcon::MessagesSquare.icon(), dialogs::NewSource::ChatFeed))
                    .item(item(tr("Chat individual", "Chat message"), AppIcon::MessageSquare.icon(), dialogs::NewSource::Chat))
                    .item(item(tr("Alertas de Twitch", "Twitch alerts"), super::twitch_glyph(), dialogs::NewSource::TwitchAlerts))
                    .item(item(tr("Navegador (web)", "Browser (web)"), lucide("globe"), dialogs::NewSource::Browser))
            },
        );
        let actions = h_flex()
            .gap_0p5()
            .child(add)
            .child(
                tool("source-up", IconName::ArrowUp, tr("Traer adelante", "Bring forward"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.arrange_selected(Arrange::Forward, cx))),
            )
            .child(
                tool("source-down", IconName::ArrowDown, tr("Enviar atrás", "Send backward"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.arrange_selected(Arrange::Backward, cx))),
            )
            .child(
                tool("source-props", IconName::Settings2, tr("Propiedades", "Properties"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| {
                        if let Some(id) = m.selected {
                            dialogs::edit_source(m, id, window, cx);
                        }
                    })),
            )
            .child(
                tool("source-del", IconName::Delete, tr("Eliminar fuente (⌫)", "Delete source (⌫)"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.delete_selected(cx))),
            );
        let can_paste = matches!(m.clipboard, Some(Clip::Source(_)));
        // La lista muestra primero la fuente que queda delante.
        let now = now_ms();
        let editing = m.editing_canvas();
        // Con lienzo vertical, cada fila lleva un ojo por lienzo: se oculta en
        // uno u otro sin tener que ir a editarlo.
        let vertical = m.config.vertical.enabled;
        let rows = m.config.active_scene().sources.iter().rev().enumerate().map(|(ix, source)| {
            let id = source.id;
            let selected = m.selected == Some(id);
            let shown = Canvas::ALL.map(|c| source.layout(c).visible);
            let visible = if vertical { shown.contains(&true) } else { source.layout(editing).visible };
            let menu_info = m.source_menu_info(id);
            let dim = if visible { theme.foreground } else { theme.muted_foreground };
            let countdown = match &source.kind {
                SourceKind::Countdown(c) => Some((c.is_running(now), c.state == CountdownState::Stopped)),
                _ => None,
            };
            let dragged = DraggedSource { id, row: ix, name: source.name.clone().into(), icon: source_icon(&source.kind) };
            h_flex()
                .id(("source", ix))
                .debug_selector(move || format!("source-row-{ix}"))
                .h(px(30.))
                .pl_2()
                .pr_1()
                // El hueco de la raya que marca dónde caerá una fuente arrastrada.
                .py(px(2.))
                .gap_2()
                .rounded(theme.radius)
                .cursor_pointer()
                .when(selected, |el| el.bg(palette::row_selected()))
                .when(!selected, |el| el.hover(|s| s.bg(palette::row_hover())))
                .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                // Raya arriba si sube (queda delante) y abajo si baja.
                .drag_over::<DraggedSource>(move |style, dragged, _, _| match dragged.row.cmp(&ix) {
                    std::cmp::Ordering::Greater => style.border_t_2().pt_0().border_color(palette::accent()),
                    std::cmp::Ordering::Less => style.border_b_2().pb_0().border_color(palette::accent()),
                    std::cmp::Ordering::Equal => style,
                })
                .on_drop(on(main, move |m, dragged: &DraggedSource, _, cx| m.drop_source(dragged.id, id, cx)))
                .on_click(on(main, move |m, ev: &ClickEvent, window, cx| {
                    m.focus_source(id, cx);
                    if ev.click_count() >= 2 {
                        dialogs::edit_source(m, id, window, cx);
                    }
                }))
                .on_mouse_down(MouseButton::Right, on(main, move |m, _: &MouseDownEvent, _, cx| m.focus_source(id, cx)))
                .child(source_icon(&source.kind).small().text_color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().truncate().text_sm().text_color(dim).child(source.name.clone()))
                .when_some(countdown, |el, (running, stopped)| {
                    el.child(
                        Button::new(("source-timer", ix))
                            .ghost()
                            .xsmall()
                            .icon(if running { AppIcon::Pause.icon() } else { AppIcon::Play.icon() })
                            .tooltip(if running { tr("Pausar cuenta atrás", "Pause countdown") } else { tr("Iniciar cuenta atrás", "Start countdown") })
                            .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.countdown_toggle(id, cx))),
                    )
                    // Siempre presente (deshabilitado si está parada) para que los
                    // botones de la fila no se desplacen al pulsar play.
                    .child(
                        Button::new(("source-timer-reset", ix))
                            .ghost()
                            .xsmall()
                            .icon(AppIcon::RotateCcw.icon())
                            .tooltip(tr("Reiniciar cuenta atrás", "Reset countdown"))
                            .disabled(stopped)
                            .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.countdown_reset(id, cx))),
                    )
                })
                .child(
                    Button::new(("source-lock", ix))
                        .ghost()
                        .xsmall()
                        .icon(if source.locked { AppIcon::Lock.icon() } else { AppIcon::Unlock.icon() })
                        .tooltip(if source.locked { tr("Desbloquear", "Unlock") } else { tr("Bloquear posición", "Lock position") })
                        .on_click(on(main, move |m, _: &ClickEvent, _, cx| {
                            if let Some(s) = m.source_mut(id) {
                                s.locked = !s.locked;
                                m.scene_changed(cx);
                            }
                        })),
                )
                .when(vertical, |row| {
                    row.child(canvas_eye(main, ix, id, Canvas::Main, shown[0])).child(canvas_eye(main, ix, id, Canvas::Vertical, shown[1]))
                })
                .when(!vertical, |row| {
                    row.child(
                        Button::new(("source-eye", ix))
                            .ghost()
                            .xsmall()
                            .icon(if visible { IconName::Eye } else { IconName::EyeOff })
                            .tooltip(if visible { tr("Ocultar", "Hide") } else { tr("Mostrar", "Show") })
                            .on_click(on(main, move |m, _: &ClickEvent, _, cx| {
                                if m.edit_source(id, |s| s.visible = !s.visible).is_some() {
                                    m.scene_changed(cx);
                                }
                            })),
                    )
                })
                .context_menu({
                    let weak = main.downgrade();
                    move |menu, _, _| match menu_info {
                        Some(info) => source_menu(menu, &weak, id, info),
                        None => menu,
                    }
                })
        });
        let list = v_flex().size_full().p_1().gap_0p5().overflow_y_scrollbar().children(rows);
        let body = div().id("sources-list").size_full().child(list).context_menu({
            let weak = main.downgrade();
            move |menu, _, _| menu.item(menu_item(&weak, tr("Pegar", "Paste"), |m, _, cx| m.paste(cx)).action(Box::new(PasteItem)).disabled(!can_paste))
        });
        panel("Fuentes", "Sources", actions, body, cx)
    }

    /// Tramos de la escala de color de `meters::segments` hasta `db`, con opacidad
    /// `alpha`: de izquierda a derecha o, en `vertical`, de abajo arriba.
    fn meter_scale(db: f32, alpha: f32, vertical: bool) -> Div {
        let segments = meters::segments(db);
        let last = segments.len().saturating_sub(1);
        let parts = segments.into_iter().enumerate().map(move |(i, (length, from, to))| {
            let (from, to) = (from.opacity(alpha), to.opacity(alpha));
            let fill: Background = if from == to {
                from.into()
            } else {
                linear_gradient(if vertical { 0. } else { 90. }, linear_color_stop(from, 0.), linear_color_stop(to, 1.))
            };
            let part = div().flex_none().bg(fill);
            if vertical {
                part.w_full().h(relative(length)).when(i == 0, |d| d.rounded_b_full()).when(i == last, |d| d.rounded_t_full())
            } else {
                part.h_full().w(relative(length)).when(i == 0, |d| d.rounded_l_full()).when(i == last, |d| d.rounded_r_full())
            }
        });
        if vertical {
            // De abajo arriba: lo más fuerte queda arriba.
            v_flex().size_full().justify_end().children(parts.collect::<Vec<_>>().into_iter().rev())
        } else {
            h_flex().size_full().children(parts)
        }
    }

    /// Par de barras L/R (huecos `slot` y `slot + 1` de `meter_slots`). Activas,
    /// el fondo deja ver tenue la escala de color (verde → amarillo → rojo según
    /// la zona de dB) y el nivel la pinta entera encima; desactivadas o en
    /// silencio, en gris. Aquí sólo se pinta la pista, que no cambia: el nivel
    /// lo pinta `paint_meter_levels` en la posición que se anota aquí. En
    /// `vertical`, dos barras altas una al lado de la otra que se llenan hacia arriba.
    fn meter(&self, slot: usize, active: bool, vertical: bool, cx: &App) -> Div {
        let theme = cx.theme();
        let bar = |slot: usize| {
            let slots = self.meter_slots.clone();
            let track = div().relative().rounded_full().bg(theme.muted).overflow_hidden();
            let track = if vertical { track.w(px(4.)).h_full() } else { track.h(px(4.)).w_full() };
            track.when(active, |track| track.child(Self::meter_scale(0., 0.2, vertical))).child(
                canvas(
                    move |bounds, window, _| {
                        slots.borrow_mut()[slot] = Some((bounds, window.content_mask().bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
        };
        if vertical {
            h_flex().h_full().gap(px(3.)).child(bar(slot)).child(bar(slot + 1))
        } else {
            v_flex().gap(px(3.)).child(bar(slot)).child(bar(slot + 1))
        }
    }

    /// Selector del micrófono del mezclador. Los dispositivos se vuelven a listar al
    /// abrirlo, así aparece lo que se acabe de enchufar.
    fn mic_device_menu(&self, m: &MainView, compact: bool) -> impl IntoElement {
        let current = m.config.audio.mic_device.clone();
        // Hasta el primer sondeo no se sabe qué hay conectado: «no conectado» confundiría.
        let label = if m.devices_ready {
            settings::mic_choices(&m.mics, m.default_mic.as_ref(), &current)
                .into_iter()
                .find(|(_, id)| *id == current)
                .map(|(label, _)| label)
                .unwrap_or_default()
        } else {
            tr("Buscando micrófonos…", "Looking for microphones…").to_string()
        };
        let weak = self.main.downgrade();
        // En columnas sólo cabe el icono: el dispositivo se lee en el tooltip.
        let tooltip: SharedString = if compact { label.clone().into() } else { tr("Dispositivo de entrada", "Input device").into() };
        Button::new("mixer-mic-device")
            .ghost()
            .xsmall()
            .max_w_full()
            // En columnas, junto al botón de silenciar, basta la flecha del desplegable.
            .when(compact, |b| b.icon(IconName::ChevronDown))
            .when(!compact, |b| b.icon(IconName::Mic).label(label).dropdown_caret(true))
            .tooltip(tooltip)
            .dropdown_menu(move |mut menu, _, cx| {
                // Usa la caché refrescada cada segundo en segundo plano para no bloquear
                // el hilo de la UI en CoreAudio al abrir el menú.
                let (mics, default, current) = weak
                    .read_with(cx, |m, _| (m.mics.clone(), m.default_mic.clone(), m.config.audio.mic_device.clone()))
                    .unwrap_or_default();
                for (label, id) in settings::mic_choices(&mics, default.as_ref(), &current) {
                    let weak = weak.clone();
                    let checked = id == current;
                    menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| {
                            m.config.audio.mic_device = id.clone();
                            m.audio_changed(cx);
                        })
                        .ok();
                    }));
                }
                menu
            })
    }

    fn mixer_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let audio = &m.config.audio;
        let meters = self.meters.read(cx);
        let vertical = m.config.ui.mixer_vertical;
        let channel = |id: &'static str,
                       name: &'static str,
                       source: AnyElement,
                       enabled: bool,
                       muted: bool,
                       volume: f32,
                       live: bool,
                       clipping: bool,
                       slot: usize,
                       slider: &Entity<SliderState>,
                       icons: (Icon, Icon),
                       toggle: fn(&mut MainView),
                       enable: fn(&mut MainView),
                       routes: Routes,
                       route: (RouteChannel, &'static str, usize)| {
            let db = if volume <= 0.001 { "-∞ dB".to_string() } else { format!("{:+.1} dB", 20. * volume.log10()) };
            let state = if !enabled {
                tr("desactivado", "disabled")
            } else if live {
                ""
            } else {
                tr("sin señal", "no signal")
            };
            // Lo que llega recortado del dispositivo no se puede reparar aquí.
            let clipping = (enabled && live && clipping).then(|| {
                div().id((id, 2usize)).text_xs().text_color(palette::live()).child(tr("satura", "clipping")).tooltip(|window, cx| {
                    Tooltip::new(tr(
                        "La señal ya llega recortada del micrófono o de la interfaz. \
                         Baja su ganancia de entrada (o el volumen de entrada en \
                         Ajustes del Sistema → Sonido) hasta que deje de aparecer.",
                        "The signal is already clipped when it leaves the microphone \
                         or the interface. Lower its input gain (or the input volume \
                         in System Settings → Sound) until this goes away.",
                    ))
                    .build(window, cx)
                })
            });
            let enable_button = (!enabled).then(|| {
                Button::new((id, 1usize)).xsmall().outline().label(tr("Activar", "Enable")).on_click(on(
                    main,
                    move |m, _: &ClickEvent, _, cx| {
                        enable(m);
                        m.audio_changed(cx);
                    },
                ))
            });
            let muted_text = |text: String| div().text_xs().text_color(theme.muted_foreground).child(text);
            let mute = Button::new(id)
                .ghost()
                .xsmall()
                .icon(if muted { icons.1 } else { icons.0 })
                .when(muted, |b| b.text_color(palette::live()))
                .tooltip(if muted { tr("Activar sonido", "Unmute") } else { tr("Silenciar", "Mute") })
                .on_click(on(main, move |m, _: &ClickEvent, _, cx| {
                    toggle(m);
                    m.audio_changed(cx);
                }));
            let routes = route_buttons(main, route.1, route.2, route.0, routes, theme.muted_foreground);
            let meter = self.meter(slot, enabled && !muted, vertical, cx);
            if vertical {
                // Una sola línea de estado bajo el nombre, para que todos los
                // vúmetros empiecen a la misma altura.
                let status = match (enable_button, clipping) {
                    (Some(button), _) => button.into_any_element(),
                    (None, Some(clipping)) => clipping.into_any_element(),
                    (None, None) if !state.is_empty() => muted_text(state.into()).into_any_element(),
                    (None, None) => muted_text(db).into_any_element(),
                };
                let top = v_flex().gap_0p5().child(div().text_xs().max_w_full().truncate().child(name)).child(status);
                let slider = Slider::new(slider).vertical().h_full().disabled(!enabled).into_any_element();
                let bottom = v_flex().gap_0p5().child(h_flex().gap_0p5().child(mute).child(source)).child(routes);
                return mixer_column(top, meter, Some(slider), bottom);
            }
            v_flex()
                .gap_1p5()
                .px_3()
                .py_2()
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().text_sm().child(name))
                                .child(muted_text(state.into()))
                                .children(clipping),
                        )
                        .children(enable_button)
                        .when(enabled, |el| el.child(muted_text(db))),
                )
                .child(source)
                .child(meter)
                .child(
                    h_flex()
                        .gap_2()
                        .child(mute)
                        .child(div().flex_1().child(Slider::new(slider).disabled(!enabled)))
                        .child(routes),
                )
        };
        // El selector sólo existe para localizar el desplegable en los tests de clic.
        let mic_source = h_flex().min_w_0().debug_selector(|| "mixer-mic-device".into()).child(self.mic_device_menu(m, vertical)).into_any_element();
        // No hay dispositivo que elegir: se captura la mezcla de todo el equipo.
        let system_source = if vertical {
            div().into_any_element()
        } else {
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .truncate()
                .child(match audio.apps.first() {
                    // Las apps con canal propio ya no suenan aquí (Windows sólo puede apartar una).
                    Some(first) if crate::engine::app_audio::SUPPORTED && cfg!(windows) => {
                        format!("{} {}", tr("Todo lo que suena salvo", "Everything playing except"), first.name)
                    }
                    Some(_) if crate::engine::app_audio::SUPPORTED => {
                        tr("Todo lo demás que suena en el ordenador", "Everything else playing on the computer").to_string()
                    }
                    _ => crate::i18n::tr_os(
                        [concat!("Todo lo que suena en el Mac (excepto ", app_name!(), ")"), concat!("Everything playing on the Mac (except ", app_name!(), ")")],
                        ["Todo lo que suena en el ordenador", "Everything playing on the computer"],
                    )
                    .to_string(),
                })
                .into_any_element()
        };
        let mut channels = vec![
            channel(
                "mute-mic",
                tr("Micrófono", "Microphone"),
                mic_source,
                audio.mic_enabled,
                audio.mic_muted,
                audio.mic_volume,
                meters.mic_live,
                meters.mic_clipping,
                0,
                &m.mic_slider,
                (Icon::new(IconName::Mic), AppIcon::MicOff.icon()),
                |m| m.config.audio.mic_muted = !m.config.audio.mic_muted,
                |m| m.config.audio.mic_enabled = true,
                audio.mic_routes,
                (RouteChannel::Mic, "mic", 0),
            ),
            channel(
                "mute-system",
                tr("Audio del sistema", "System audio"),
                system_source,
                audio.system_enabled,
                audio.system_muted,
                audio.system_volume,
                meters.system_live,
                false,
                2,
                &m.system_slider,
                (AppIcon::Volume.icon(), AppIcon::VolumeOff.icon()),
                |m| m.config.audio.system_muted = !m.config.audio.system_muted,
                |m| m.config.audio.system_enabled = true,
                audio.system_routes,
                (RouteChannel::System, "system", 1),
            ),
        ];
        channels.extend(
            audio
                .apps
                .iter()
                .take(crate::config::MAX_APP_CHANNELS)
                .enumerate()
                .map(|(ix, app)| self.app_channel(ix, app, m, meters.app_live[ix], vertical, cx)),
        );
        let label = |text: &'static str| div().text_xs().text_color(theme.muted_foreground).child(text);
        let not_recording = (!m.stats.recording).then(|| label(tr("sin grabar", "not recording")));
        let master_meter = self.meter(4, true, vertical, cx);
        let loudness = loudness_badge(meters.lufs, cx);
        // Si la grabación no suena como el directo, se ve lo que se graba.
        let record_meter = audio.split_mixes().then(|| self.meter(meters::RECORD_SLOT, true, vertical, cx));
        let body = if vertical {
            let divider = || div().flex_none().w(px(1.)).my_3().bg(theme.border);
            let mut row = h_flex().h_full();
            for (i, column) in channels.into_iter().enumerate() {
                if i > 0 {
                    row = row.child(divider());
                }
                row = row.child(column);
            }
            row = row.child(divider()).child(mixer_column(
                v_flex().items_center().child(label(tr("Máster", "Master"))).child(loudness),
                master_meter,
                None,
                div(),
            ));
            if let Some(meter) = record_meter {
                let top = v_flex().items_center().child(label(tr("Grabación", "Recording"))).children(not_recording);
                row = row
                    .child(divider())
                    .child(mixer_column(top, meter, None, div()).debug_selector(|| "mixer-record".into()));
            }
            div()
                .debug_selector(|| "mixer-columns".into())
                .size_full()
                .child(div().size_full().overflow_x_scrollbar().child(row))
                .into_any_element()
        } else {
            let separator = || div().h(px(1.)).mx_3().bg(theme.border);
            let mut list = v_flex().size_full().overflow_y_scrollbar();
            for (i, row) in channels.into_iter().enumerate() {
                if i > 0 {
                    list = list.child(separator());
                }
                list = list.child(row);
            }
            list.child(separator())
                .child(
                    v_flex()
                        .gap_1p5()
                        .px_3()
                        .py_2()
                        .child(h_flex().justify_between().child(label(tr("Salida (máster)", "Output (master)"))).child(loudness))
                        .child(master_meter),
                )
                .when_some(record_meter, |el, meter| {
                    el.child(separator()).child(
                        v_flex()
                            .debug_selector(|| "mixer-record".into())
                            .gap_1p5()
                            .px_3()
                            .py_2()
                            .child(h_flex().gap_2().child(label(tr("Grabación", "Recording"))).children(not_recording))
                            .child(meter),
                    )
                })
                .into_any_element()
        };
        let layout = div().debug_selector(|| "mixer-layout".into()).child(
            Button::new("mixer-layout")
                .ghost()
                .xsmall()
                .icon(if vertical { AppIcon::SlidersHorizontal.icon() } else { AppIcon::SlidersVertical.icon() })
                .tooltip(if vertical { tr("Ver en filas", "Show as rows") } else { tr("Ver en columnas", "Show as columns") })
                .on_click(on(main, |m, _: &ClickEvent, _, cx| m.toggle_mixer_layout(cx))),
        );
        let actions = h_flex()
            .gap_0p5()
            .child(layout)
            .when(crate::engine::app_audio::SUPPORTED, |el| el.child(self.add_app_menu(m)));
        panel("Mezclador de audio", "Audio mixer", actions, body, cx)
    }

    /// Botón para añadir un canal con el audio de una app. Las apps se buscan al
    /// abrirlo: en Linux sólo aparecen las que están sonando.
    fn add_app_menu(&self, m: &MainView) -> impl IntoElement {
        let full = m.config.audio.apps.len() >= crate::config::MAX_APP_CHANNELS;
        let taken: Vec<String> = m.config.audio.apps.iter().map(|a| a.app.clone()).collect();
        let main = self.main.downgrade();
        Button::new("mixer-add-app")
            .ghost()
            .xsmall()
            .icon(IconName::Plus)
            .tooltip(if full {
                tr("Ya hay el máximo de apps en el mezclador", "The mixer already has the most apps it can")
            } else {
                tr("Añadir el audio de una app", "Add an app's audio")
            })
            .disabled(full)
            .dropdown_menu(move |menu, _, _| {
                let apps = crate::engine::app_audio::available();
                let mut menu = menu.label(tr("Audio de una app", "Audio from an app"));
                if apps.is_empty() {
                    menu = menu.item(
                        PopupMenuItem::new(if cfg!(windows) {
                            tr("No hay apps abiertas", "No apps are open")
                        } else {
                            tr("Ninguna app está sonando ahora", "No app is playing sound right now")
                        })
                        .disabled(true),
                    );
                }
                for (app, name) in apps {
                    let main = main.clone();
                    let added = taken.contains(&app);
                    let (app2, name2) = (app.clone(), name.clone());
                    menu = menu.item(
                        PopupMenuItem::new(name)
                            .checked(added)
                            .disabled(added)
                            .on_click(move |_, _, cx| {
                                main.update(cx, |m, cx| m.add_app_audio(app2.clone(), name2.clone(), cx)).ok();
                            }),
                    );
                }
                if !cfg!(windows) {
                    menu = menu.separator().label(tr(
                        "¿No aparece? Reproduce algo en la app y vuelve a abrir este menú.",
                        "Not listed? Play something in the app and open this menu again.",
                    ));
                }
                menu
            })
    }

    /// Un canal con el audio de una sola app.
    fn app_channel(&self, ix: usize, app: &AppAudio, m: &MainView, live: bool, vertical: bool, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let id = app.id;
        let db = if app.volume <= 0.001 { "-∞ dB".to_string() } else { format!("{:+.1} dB", 20. * app.volume.log10()) };
        let system_note = m.config.audio.system_enabled && !(cfg!(windows) && ix > 0);
        let detail = if system_note {
            tr("Sólo esta app · ya no suena en «Audio del sistema»", "Only this app · no longer in “System audio”")
        } else {
            tr("Sólo el audio de esta app", "Only this app's audio")
        };
        let muted_text = |text: String| div().text_xs().text_color(theme.muted_foreground).child(text);
        let remove = Button::new(("mixer-app-remove", ix))
            .ghost()
            .xsmall()
            .icon(IconName::Close)
            .tooltip(tr("Quitar del mezclador", "Remove from the mixer"))
            .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.remove_app_audio(id, cx)));
        let mute = Button::new(("mixer-app-mute", ix))
            .ghost()
            .xsmall()
            .icon(if app.muted { AppIcon::VolumeOff.icon() } else { AppIcon::Volume.icon() })
            .when(app.muted, |b| b.text_color(palette::live()))
            .tooltip(if app.muted { tr("Activar sonido", "Unmute") } else { tr("Silenciar", "Mute") })
            .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.toggle_app_muted(id, cx)));
        let routes = route_buttons(main, &format!("app-{ix}"), ix + 2, RouteChannel::App(id), app.routes, theme.muted_foreground);
        let slider = m.app_sliders.get(&id).map(|(slider, _)| slider.clone());
        let meter = self.meter(6 + 2 * ix, !app.muted, vertical, cx);
        if vertical {
            let top = v_flex()
                .gap_0p5()
                .child(div().text_xs().max_w_full().truncate().child(app.name.clone()))
                .child(muted_text(if live { db } else { tr("sin señal", "no signal").into() }));
            let slider = slider.map(|s| Slider::new(&s).vertical().h_full().into_any_element());
            let bottom = v_flex().gap_0p5().child(h_flex().gap_0p5().child(mute).child(remove)).child(routes);
            return mixer_column(top, meter, slider, bottom)
                .debug_selector(move || format!("mixer-app-{ix}"));
        }
        v_flex()
            .debug_selector(move || format!("mixer-app-{ix}"))
            .gap_1p5()
            .px_3()
            .py_2()
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(div().text_sm().truncate().child(app.name.clone()))
                            .when(!live, |el| el.child(muted_text(tr("sin señal", "no signal").into()))),
                    )
                    .child(h_flex().gap_1().child(muted_text(db)).child(remove)),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).truncate().child(detail))
            .child(meter)
            .child(
                h_flex()
                    .gap_2()
                    .child(mute)
                    .when_some(slider, |row, slider| row.child(div().flex_1().child(Slider::new(&slider))))
                    .child(routes),
            )
    }

    fn destination_row(&self, ix: usize, dest: &Destination, m: &MainView, cx: &App) -> Stateful<Div> {
        let main = &self.main;
        let theme = cx.theme();
        let id = dest.id;
        let stat = m.dest_stats(id);
        // Una señal vertical sigue siéndolo aunque el lienzo esté apagado (se enciende con ella).
        let canvas = if dest.needs_vertical() { Canvas::Vertical } else { m.config.dest_canvas(dest) };
        // Twitch con Enhanced Broadcasting lleva sus propios codificadores.
        let enhanced = dest.uses_enhanced(&m.config);
        let enhanced_state = if enhanced && m.stats.streaming { m.stats.enhanced.clone() } else { None };
        let hevc_unsupported = !enhanced
            && canvas == Canvas::Main
            && m.config.output.encoder.is_hevc()
            && !dest.platform.supports_hevc();
        let over_bitrate = !enhanced && m.config.canvas_bitrate(canvas) > dest.platform.max_bitrate_kbps();
        let (status, status_color, detail): (String, Hsla, Option<String>) = match stat.and_then(|s| Some((s, s.state.clone()?))) {
            Some((s, DestState::Live)) => {
                let dropped = if s.dropped_frames > 0 {
                    trf!(" · {} perdidos", " · {} dropped", s.dropped_frames)
                } else {
                    String::new()
                };
                // En modo prueba Twitch recibe la emisión pero no la publica.
                let on_air =
                    if dest.test_mode() { tr("Prueba (no público)", "Test (not public)") } else { tr("En vivo", "Live") };
                let live = format!("{on_air} · {} kbps{dropped}", s.kbps);
                match enhanced_state {
                    Some(EnhancedState::Active { summary, warning }) => (
                        format!("{on_air} · Enhanced · {} kbps{dropped}", s.kbps),
                        palette::ok(),
                        Some(match warning {
                            Some(w) => format!("Enhanced Broadcasting: {summary}\n{w}"),
                            None => format!("Enhanced Broadcasting: {summary}"),
                        }),
                    ),
                    Some(EnhancedState::Fallback(reason)) => (
                        live,
                        palette::warn(),
                        Some(trf!(
                            "Enhanced Broadcasting no disponible ({reason}). Twitch recibe la emisión normal.",
                            "Enhanced Broadcasting unavailable ({reason}). Twitch gets the regular stream."
                        )),
                    ),
                    _ if s.delivery_age_ms >= 350 => (
                        format!("{live} · {} ms", s.delivery_age_ms),
                        palette::warn(),
                        Some(tr(
                            "El envío a este destino lleva retraso. Es el tiempo desde que el primer mensaje de este lote entró en la cola de Streamlet.",
                            "Delivery to this destination is delayed. This is the time since the first message in this batch entered the Streamlet queue.",
                        ).into()),
                    ),
                    _ => (live, palette::ok(), None),
                }
            }
            Some((_, DestState::Connecting)) if enhanced_state == Some(EnhancedState::Preparing) => {
                (tr("Pidiendo calidades a Twitch…", "Asking Twitch for qualities…").into(), palette::warn(), None)
            }
            Some((_, DestState::Connecting)) => (tr("Conectando…", "Connecting…").into(), palette::warn(), None),
            Some((_, DestState::Reconnecting { attempt, error })) => (
                trf!("Reconectando (intento {attempt})", "Reconnecting (attempt {attempt})"),
                palette::warn(),
                Some(error),
            ),
            Some((_, DestState::Failed(error))) => ("Error".into(), palette::live(), Some(error)),
            Some((_, DestState::Stopped)) => (tr("Detenido", "Stopped").into(), theme.muted_foreground, None),
            None if !dest.is_configured() => {
                (tr("Falta la clave de emisión", "Stream key missing").into(), theme.muted_foreground, None)
            }
            None if hevc_unsupported && dest.enabled => {
                (tr("No admite HEVC: usa H.264", "No HEVC support: use H.264").into(), palette::warn(), None)
            }
            None if over_bitrate && dest.enabled => (
                trf!(
                    "Listo · el directo irá a {} kbps",
                    "Ready · will stream at {} kbps",
                    m.config.stream_bitrate(canvas)
                ),
                palette::warn(),
                None,
            ),
            None if dest.test_mode() && dest.enabled => {
                (tr("Listo · modo prueba", "Ready · test mode").into(), palette::warn(), None)
            }
            None if enhanced && dest.enabled => (
                tr("Listo · Enhanced Broadcasting", "Ready · Enhanced Broadcasting").into(),
                theme.muted_foreground,
                None,
            ),
            None => (
                if dest.enabled { tr("Listo", "Ready") } else { tr("Desactivado", "Disabled") }.into(),
                theme.muted_foreground,
                None,
            ),
        };
        h_flex()
            .id(("dest", ix))
            .h(px(36.))
            .flex_none()
            .px_2()
            .gap_2()
            .rounded(theme.radius)
            .hover(|s| s.bg(palette::row_hover()))
            .when_some(detail, |el, detail| {
                el.tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    // Desactivado: logo y textos atenuados; el interruptor queda nítido.
                    .when(!dest.enabled, |el| el.opacity(0.4))
                    .child(super::platform_logo(dest.platform, theme.muted_foreground))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(div().text_sm().truncate().child(dest.name.clone()))
                                    .when(canvas == Canvas::Vertical, |el| {
                                        el.child(
                                            div()
                                                .flex_none()
                                                .px_1()
                                                .rounded(px(4.))
                                                .bg(palette::accent().opacity(0.18))
                                                .text_color(palette::accent())
                                                .text_xs()
                                                .child("Vertical"),
                                        )
                                    }),
                            )
                            .child(div().text_xs().truncate().text_color(status_color).child(status)),
                    ),
            )
            .when(matches!(stat.and_then(|s| s.state.as_ref()), Some(DestState::Failed(_))), |el| {
                el.child(
                    Button::new(("dest-retry", ix))
                        .xsmall()
                        .outline()
                        .label(tr("Reintentar", "Retry"))
                        .on_click(on(main, move |m, _: &ClickEvent, window, cx| m.retry_destination(id, window, cx))),
                )
            })
            .child(
                Switch::new(("dest-switch", ix))
                    .small()
                    .checked(dest.enabled)
                    .on_change(on(main, move |m, on: &bool, window, cx| m.set_destination_enabled(id, *on, window, cx))),
            )
    }

    fn destinations_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let actions = h_flex()
            .child(
                tool("dest-pages", lucide("globe"), tr("Abrir las páginas de los destinos activos", "Open the pages of the active destinations"))
                    .disabled(m.live_pages(cx).is_empty())
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| m.open_live_pages(window, cx))),
            )
            .child(
                tool("dest-config", IconName::Settings2, tr("Configurar destinos", "Set up destinations"))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| settings::open(m, window, cx))),
            );
        let rows: Vec<_> =
            m.config.destinations.iter().enumerate().map(|(ix, d)| self.destination_row(ix, d, m, cx)).collect();
        panel("Destinos", "Destinations", actions, v_flex().size_full().p_1().overflow_y_scrollbar().children(rows), cx)
    }

    /// `hold`: fracción rellena del botón de mantener que se está pulsando
    /// (`hold_target`: emisión, clip o short).
    fn controls_panel(&self, m: &MainView, hold: f32, dock: WeakEntity<Dock>, cx: &App) -> Div {
        let fill = |target: HoldTarget| if self.hold_target == target { hold } else { 0. };
        let main = &self.main;
        let theme = cx.theme();
        let streaming = m.stats.streaming;
        let recording = m.stats.recording;
        let active = m.config.destinations.iter().filter(|d| d.enabled && d.is_configured()).count();
        let stream = hold_button(
            "toggle-stream",
            if streaming { Icon::new(IconName::Square) } else { AppIcon::Radio.icon() },
            if streaming { tr("Detener transmisión", "Stop streaming") } else { tr("Iniciar transmisión", "Start streaming") },
            if streaming { palette::live() } else { palette::accent() },
            fill(HoldTarget::Stream),
            HoldTarget::Stream,
            dock.clone(),
        )
        .h_9()
        .text_base();
        // Parar una grabación no necesita confirmación: se detiene al hacer clic.
        let record = Button::new("toggle-record")
            .w_full()
            .icon(if recording { Icon::new(IconName::Square) } else { AppIcon::Record.icon() })
            .label(if recording { tr("Detener grabación", "Stop recording") } else { tr("Iniciar grabación", "Start recording") })
            .map(|b| if recording { b.danger() } else { b.outline() })
            .on_click(on(main, |m, _: &ClickEvent, window, cx| m.toggle_record(window, cx)));
        // En directo, lo que sale de verdad (la calidad automática puede rebajarlo).
        let codec = if m.config.output.encoder.is_hevc() { "HEVC" } else { "H.264" };
        let plan = m.live_plan().filter(|_| streaming).unwrap_or_else(|| m.config.stream_plan());
        let current = m.stats.bitrates.iter().find(|b| streaming && b.canvas == Canvas::Main)
            .map_or(plan.video_kbps, |b| b.current);
        let mode = if m.config.output.auto_quality { "Auto · " } else { "" };
        let summary = format!("{mode}{codec} · {}p{} · {current} kbps · AAC {}", plan.height, plan.fps, m.config.output.audio_bitrate_kbps);
        let transition = m.config.transition;
        let transition_label = match transition.kind {
            TransitionKind::Cut => transition.kind.label().to_string(),
            kind => format!("{} · {} ms", kind.label(), transition.duration_ms),
        };
        let weak = main.downgrade();
        let transition_menu = Button::new("transition")
            .ghost()
            .small()
            .w_full()
            .icon(AppIcon::Blend.icon())
            .label(transition_label)
            .dropdown_caret(true)
            .tooltip(tr("Transición al cambiar de escena", "Transition between scenes"))
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.label(tr("Transición", "Transition"));
                for kind in TransitionKind::ALL {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(kind.label()).checked(kind == transition.kind).on_click(
                        move |_, _, cx| {
                            weak.update(cx, |m, cx| m.set_transition(Some(kind), None, cx)).ok();
                        },
                    ));
                }
                menu = menu.separator().label(tr("Duración", "Duration"));
                for ms in TRANSITION_DURATIONS {
                    let weak = weak.clone();
                    let item = PopupMenuItem::new(format!("{ms} ms"))
                        .checked(ms == transition.duration_ms)
                        .disabled(transition.kind == TransitionKind::Cut)
                        .on_click(move |_, _, cx| {
                            weak.update(cx, |m, cx| m.set_transition(None, Some(ms), cx)).ok();
                        });
                    menu = menu.item(item);
                }
                menu
            });
        let body = v_flex()
            .size_full()
            .p_3()
            .gap_2()
            // El selector sólo existe para localizar el botón en los tests de clic.
            .child(div().w_full().debug_selector(|| "toggle-stream".into()).child(stream))
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_xs()
                    .text_color(if self.stream_hint() || active == 0 { palette::warn() } else { theme.muted_foreground })
                    .child(stream_hint(active, streaming, self.stream_hint())),
            )
            .when_some(m.quality_offer().filter(|_| streaming), |body, change| {
                let shared = m.engine.recording_shares_stream();
                let (label, tip) = match change {
                    QualityChange::Up { plan: p, .. } => (
                        trf!("Subir calidad a {}p{} ({} kbps)", "Raise quality to {}p{} ({} kbps)", p.height, p.fps, p.video_kbps),
                        trf!(
                            "Tu conexión lleva un rato holgada: el directo se reconecta un escalón más arriba, a {}p{} con {} kbps (se corta 2-3 s). Si aguanta, podrás subir otro.",
                            "Your connection has had room to spare for a while: the stream reconnects one step up, at {}p{} with {} kbps (2-3 s gap). If it holds, you can go up again.",
                            p.height, p.fps, p.video_kbps
                        ),
                    ),
                    QualityChange::Down(p) => (
                        trf!("Bajar calidad a {}p{} ({} kbps)", "Lower quality to {}p{} ({} kbps)", p.height, p.fps, p.video_kbps),
                        trf!(
                            "Tu subida no da para lo que sale ahora: el directo se reconecta a {}p{} con {} kbps (se corta 2-3 s) y deja de ir a saltos.",
                            "Your upload can't carry what goes out now: the stream reconnects at {}p{} with {} kbps (2-3 s gap) and stops stuttering.",
                            p.height, p.fps, p.video_kbps
                        ),
                    ),
                };
                let tip = if shared {
                    tr(
                        "La grabación usa el mismo codificador que el directo: detén la grabación para cambiar la calidad.",
                        "The recording uses the stream's encoder: stop recording to change the quality.",
                    )
                    .to_string()
                } else {
                    tip
                };
                let button = Button::new("change-quality")
                    .w_full()
                    .small()
                    .icon(if matches!(change, QualityChange::Up { .. }) { IconName::ArrowUp } else { IconName::ArrowDown })
                    .label(label)
                    .map(|b| if matches!(change, QualityChange::Up { .. }) { b.primary() } else { b.warning() })
                    .tooltip(tip)
                    .disabled(shared)
                    .on_click(on(main, move |m, _: &ClickEvent, window, cx| m.change_quality(change, window, cx)));
                body.child(div().w_full().debug_selector(|| "change-quality".into()).child(button))
            })
            .when(streaming, |body| {
                let resync = Button::new("resync-stream")
                    .w_full()
                    .small()
                    .outline()
                    .label(tr("Resincronizar audio y vídeo", "Resync audio and video"))
                    .tooltip(tr(
                        "Retoma el directo desde un fotograma clave y realinea el audio",
                        "Restarts the stream from a keyframe and realigns the audio",
                    ))
                    .disabled(!m.stats.dests.iter().any(|d| d.state == Some(DestState::Live)))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| {
                        let message = if m.engine.resync_stream() {
                            tr("Resincronización solicitada", "Resync requested")
                        } else {
                            tr("Esperando a que se conecte un destino", "Waiting for a destination to connect")
                        };
                        window.push_notification(Notification::info(message), cx);
                    }));
                body.child(div().w_full().debug_selector(|| "resync-stream".into()).child(resync))
            })
            .child(record)
            .when(streaming, |body| body.child(self.clip_buttons(m, &fill, dock, cx)))
            .child(div().w_full().debug_selector(|| "transition".into()).child(transition_menu))
            .child(div().flex_1())
            .child(div().w_full().text_center().text_xs().text_color(theme.muted_foreground).child(summary))
            .child(
                Button::new("controls-settings")
                    .ghost()
                    .small()
                    .w_full()
                    .icon(IconName::Settings)
                    .label(tr("Ajustes", "Settings"))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| settings::open(m, window, cx))),
            )
            // Si la columna es demasiado estrecha y el texto ocupa más líneas, se desplaza en vez de recortarse.
            .overflow_y_scrollbar();
        panel("Controles", "Controls", div(), body, cx)
    }

    /// El aviso «Mantén pulsado…» es del botón de emisión.
    fn stream_hint(&self) -> bool {
        self.hold_hint && self.hold_target == HoldTarget::Stream
    }

    /// «Clip» y «Short» (en directo): se mantienen pulsados para empezar un
    /// clip y otra vez para pararlo (hasta `TAKE_SECONDS`). Los atajos guardan
    /// el último minuto al instante.
    fn clip_buttons(&self, m: &MainView, fill: &dyn Fn(HoldTarget) -> f32, dock: WeakEntity<Dock>, cx: &App) -> Div {
        let now = cx.background_executor().now();
        let button = |kind: ClipKind, id: &'static str, label: &'static str, keys: String| {
            let state = &m.stats.clips[take_slot(kind)];
            let target = HoldTarget::Take(kind);
            let elapsed = m.take_elapsed(kind, now);
            let tooltip = match state {
                ClipState::Ready if elapsed.is_some() => tr("Mantén pulsado para parar y guardar", "Hold to stop and save").to_string(),
                ClipState::Ready => trf!(
                    "Mantén pulsado para empezar (máx. {} min). {keys} guarda el último minuto",
                    "Hold to start (up to {} min). {keys} saves the last minute",
                    TAKE_SECONDS / 60
                ),
                ClipState::Failed(reason) => reason.clone(),
                ClipState::Off | ClipState::Starting => tr("Preparando…", "Getting ready…").to_string(),
            };
            let text: SharedString = match elapsed {
                _ if self.hold_hint && self.hold_target == target => tr("Mantén pulsado", "Hold it").into(),
                Some(t) => format!("{label} {}:{:02}", t.as_secs() / 60, t.as_secs() % 60).into(),
                None => label.into(),
            };
            let color = if elapsed.is_some() { palette::live() } else { palette::accent() };
            let icon = if elapsed.is_some() { Icon::new(IconName::Square) } else { AppIcon::Record.icon() };
            div().flex_1().min_w_0().debug_selector(move || id.into()).child(
                hold_button(id, icon, text, color, fill(target), target, dock.clone())
                    .h_8()
                    .text_sm()
                    .when(*state != ClipState::Ready, |b| b.opacity(0.5))
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)),
            )
        };
        let horizontal = m
            .config
            .destinations
            .iter()
            .any(|d| d.enabled && d.is_configured() && m.config.dest_canvas(d) == Canvas::Main);
        let keys = |key: &str| {
            if cfg!(target_os = "macos") {
                format!("⌘⇧{key}")
            } else {
                format!("{}+{key}", tr("Ctrl+Mayús", "Ctrl+Shift"))
            }
        };
        h_flex()
            .w_full()
            .gap_2()
            .when(horizontal, |row| row.child(button(ClipKind::Clip, "save-clip", "Clip", keys("C"))))
            .when(m.config.vertical.enabled, |row| row.child(button(ClipKind::Short, "save-short", "Short", keys("X"))))
    }

}

/// Botón que hay que mantener pulsado `HOLD_TO_TOGGLE` (emisión, clip y
/// short, para que no se haga por un clic sin querer). En reposo va tintado
/// de `color`; al pulsarlo se rellena de izquierda a derecha y, si se suelta o
/// se sale de él antes de llenarse, se vacía sin hacer nada.
fn hold_button(
    id: &'static str,
    icon: Icon,
    label: impl Into<SharedString>,
    color: Hsla,
    progress: f32,
    target: HoldTarget,
    dock: WeakEntity<Dock>,
) -> Stateful<Div> {
    let label = label.into();
    let press = {
        let dock = dock.clone();
        move |_: &MouseDownEvent, window: &mut Window, cx: &mut App| {
            window.prevent_default();
            dock.update(cx, |dock, cx| dock.press_hold(target, window, cx)).ok();
        }
    };
    let release = move |window: &mut Window, cx: &mut App| {
        dock.update(cx, |dock, cx| dock.release_hold(window, cx)).ok();
    };
    let (on_up, on_up_out, on_leave) = (release.clone(), release.clone(), release);
    div()
        .id(id)
        .relative()
        .w_full()
        .overflow_hidden()
        .rounded(px(6.))
        .border_1()
        .border_color(color.opacity(0.6))
        .bg(color.opacity(0.18))
        .hover(|el| el.bg(color.opacity(0.26)))
        .text_color(gpui_kit::white())
        // GPUI recorta en rectángulo: el relleno redondea sus propias esquinas (por dentro del borde).
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(relative(progress))
                .rounded_l(px(5.))
                .when(progress >= 1., |el| el.rounded_r(px(5.)))
                .bg(color),
        )
        .child(
            h_flex()
                .relative()
                .size_full()
                .px_3()
                .gap_2()
                .justify_center()
                .whitespace_nowrap()
                .child(icon)
                .child(div().min_w_0().text_ellipsis().child(label)),
        )
        .on_mouse_down(MouseButton::Left, press)
        .on_mouse_up(MouseButton::Left, move |_, window, cx| on_up(window, cx))
        .on_mouse_up_out(MouseButton::Left, move |_, window, cx| on_up_out(window, cx))
        .on_hover(move |hovered, window, cx| {
            if !hovered {
                on_leave(window, cx);
            }
        })
}

/// Barra de estado: emisión, grabación, avisos y rendimiento.
/// Todavía se preparan los dispositivos o se detecta el hardware de vídeo.
fn preparing(m: &MainView) -> bool {
    #[cfg(target_os = "macos")]
    return !m.devices_ready;
    #[cfg(not(target_os = "macos"))]
    return !m.devices_ready || ::platform::hw::report().is_none();
}

fn status_bar(main: &Entity<MainView>, cx: &App) -> Div {
    let m = main.read(cx);
    let theme = cx.theme();
    let s = &m.stats;
    let dropped: u64 = s.dests.iter().map(|d| d.dropped_frames).sum();
    let total: u64 = s.dests.iter().map(|d| d.total_frames).sum();
    let dropped_pct = if total > 0 { dropped as f64 * 100. / total as f64 } else { 0. };
    // Desglose por destino para el tooltip.
    let dropped_detail = s
        .dests
        .iter()
        .filter_map(|d| {
            let name = &m.config.destinations.iter().find(|c| c.id == d.id)?.name;
            let pct = if d.total_frames > 0 { d.dropped_frames as f64 * 100. / d.total_frames as f64 } else { 0. };
            Some(format!("{name}: {} / {} ({pct:.1} %)", d.dropped_frames, d.total_frames))
        })
        .chain(
            (s.frames_lagged > 0)
                .then(|| trf!("Por retraso de renderizado: {}", "Due to render lag: {}", s.frames_lagged)),
        )
        .collect::<Vec<_>>()
        .join("\n");
    fn item(icon: Option<Icon>, text: impl IntoElement, color: Hsla) -> Div {
        h_flex()
            .gap_1p5()
            .text_color(color)
            .when_some(icon, |el, icon| el.child(icon.xsmall()))
            .child(text)
    }
    let muted = theme.muted_foreground;
    h_flex()
        .flex_none()
        .h(px(STATUS_HEIGHT))
        // El selector sólo existe para comprobar en los tests que ocupa todo el ancho.
        .debug_selector(|| "status-bar".into())
        .px_3()
        .gap_4()
        .text_xs()
        .font_features(super::tabular_figures())
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.title_bar)
        .child(if s.streaming {
            item(Some(AppIcon::Radio.icon()), trf!("EN VIVO {}", "LIVE {}", format_clock(s.stream_secs)), palette::live())
        } else {
            item(Some(AppIcon::Radio.icon()), tr("Sin emisión", "Not streaming"), muted)
        })
        // Al abrir la app, mientras se preparan los dispositivos y se prueban los
        // codificadores: que se vea que algo carga y no parezca colgada.
        .when(preparing(m), |el| {
            el.child(item(
                Some(Icon::new(IconName::Loader)),
                tr("Preparando audio, vídeo y codificadores…", "Getting audio, video and encoders ready…"),
                muted,
            ))
        })
        .when(s.streaming && nothing_on_air(&s.dests), |el| {
            el.child(item(
                Some(Icon::new(IconName::TriangleAlert)),
                tr("Ningún destino recibe la emisión", "No destination is receiving the stream"),
                palette::warn(),
            ))
        })
        .when(s.recording, |el| {
            el.child(item(
                Some(AppIcon::Record.icon()),
                steady(
                    format!("REC {} · {}", format_clock(s.record_secs), format_bytes(s.record_bytes)),
                    "REC 00:00:00 · 000.0 MB",
                ),
                palette::live(),
            ))
        })
        .when(s.frames_failed > 0, |el| {
            el.child(item(
                Some(Icon::new(IconName::TriangleAlert)),
                trf!("Codificador: {} frames fallidos", "Encoder: {} failed frames", s.frames_failed),
                palette::warn(),
            ))
        })
        .when_some(s.record_error.clone(), |el, error| {
            el.child(item(
                Some(Icon::new(IconName::TriangleAlert)),
                trf!("Grabación: {error}", "Recording: {error}"),
                palette::live(),
            ))
        })
        .child(div().flex_1())
        .when(m.viewers != Viewers::default(), |el| {
            let viewers = m.viewers;
            let count = |platform: Platform, n: u64| {
                h_flex()
                    .gap_1()
                    .child(super::platform_logo_sized(platform, 12., muted))
                    .child(format_count(n))
            };
            el.child(
                h_flex()
                    .id("viewers")
                    .gap_2()
                    .text_color(theme.foreground)
                    .child(Icon::new(IconName::Eye).xsmall().text_color(muted))
                    .when_some(viewers.twitch, |el, n| el.child(count(Platform::Twitch, n)))
                    .when_some(viewers.youtube, |el, n| el.child(count(Platform::YouTube, n)))
                    .tooltip(move |window, cx| {
                        let total = viewers.twitch.unwrap_or(0) + viewers.youtube.unwrap_or(0);
                        Tooltip::new(trf!("Espectadores en directo: {}", "Live viewers: {}", format_count(total)))
                            .build(window, cx)
                    }),
            )
        })
        .children(s.bitrates.iter().filter(|b| b.current < b.target).map(|b| {
            let canvas = if m.config.vertical.enabled { format!(" ({})", b.canvas.label().to_lowercase()) } else { String::new() };
            item(
                Some(Icon::new(IconName::Network)),
                trf!("Bitrate reducido{canvas}: {} / {} kbps", "Reduced bitrate{canvas}: {} / {} kbps", b.current, b.target),
                palette::warn(),
            )
        }))
        // Sólo si se ha perdido alguno: a cero no dice nada.
        .when(dropped > 0, |el| {
            el.child(
                item(
                    Some(Icon::new(IconName::TriangleAlert)),
                    steady(
                        trf!(
                            "Fotogramas perdidos: {dropped} ({dropped_pct:.1} %)",
                            "Dropped frames: {dropped} ({dropped_pct:.1} %)"
                        ),
                        tr("Fotogramas perdidos: 000 (0.0 %)", "Dropped frames: 000 (0.0 %)"),
                    ),
                    if dropped_pct >= 5. { palette::live() } else { palette::warn() },
                )
                .id("dropped-frames")
                .when(!dropped_detail.is_empty(), |el| {
                    el.tooltip(move |window, cx| Tooltip::new(dropped_detail.clone()).build(window, cx))
                }),
            )
        })
        .when(s.streaming, |el| {
            el.child(item(Some(Icon::new(IconName::Network)), steady(format!("{} kbps", s.total_kbps), "00000 kbps"), muted))
        })
        .child(fps_status(main, cx))
        .child(super::gpu::status_item(main, cx))
        .child(item(Some(Icon::new(IconName::Cpu)), steady(format!("{:.1} %", s.cpu_percent), "000.0 %"), muted))
        .child(item(Some(Icon::new(IconName::MemoryStick)), steady(format!("{:.0} MB", s.mem_mb), "0000 MB"), muted))
}

/// Durante una emisión o grabación se muestran las imágenes codificadas
/// por segundo. Antes de empezar se muestra el ritmo de la vista previa.
fn fps_status(main: &Entity<MainView>, cx: &App) -> Div {
    let m = main.read(cx);
    let video = m.config.video.clone();
    let live = m.is_live();
    let eco = video.eco() && video.fps > 30;
    let fps = if live {
        m.stats.encoded_fps.map_or_else(|| "– fps".to_string(), |fps| format!("{fps:.0} fps"))
    } else {
        format!("{:.0} fps", m.stats.render_fps)
    };
    let tooltip = if eco && !live {
        trf!(
            "Vista previa limitada a 30 fps. El lienzo está configurado a {} fps. Haz clic para cambiarlo.",
            "Preview limited to 30 fps. The canvas is set to {} fps. Click to change it.",
            video.fps
        )
    } else if live {
        let output = m.stats.encoded_fps.map_or_else(
            || tr("Midiendo la salida de vídeo…", "Measuring video output…").to_string(),
            |rate| trf!("Primera pista de vídeo codificada a {rate:.1} fps.", "First video track encoded at {rate:.1} fps."),
        );
        let mut detail = trf!(
            "{output}\nEl compositor va a {:.1} fps. El lienzo está configurado a {} fps.\nDetén la emisión y la grabación para cambiarlo.",
            "{output}\nThe compositor runs at {:.1} fps. The canvas is set to {} fps.\nStop streaming and recording to change it.",
            m.stats.render_fps, video.fps
        );
        if m.stats.record_dropped > 0 {
            detail.push_str(&trf!("\nEl grabador descartó {} paquetes.", "\nThe recorder dropped {} packets.", m.stats.record_dropped));
        }
        detail
    } else {
        trf!("Lienzo a {} fps. Haz clic para cambiarlos.", "Canvas at {} fps. Click to change it.", video.fps)
    };
    let weak = main.downgrade();
    let button = Button::new("fps-status")
        .ghost()
        .xsmall()
        .child(steady(fps, "00 fps"))
        .when(eco && !live, |el| el.child(tr("· ahorro", "· eco")))
        .text_color(cx.theme().muted_foreground)
        .tooltip(tooltip)
        // La barra está al pie de la ventana: el menú se abre hacia arriba.
        .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
            menu = menu.label(tr("Fotogramas por segundo", "Frames per second"));
            for fps in FRAME_RATES {
                let weak = weak.clone();
                let item = PopupMenuItem::new(format!("{fps} fps"))
                    .checked(fps == video.fps)
                    .disabled(live)
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| m.set_fps(fps, cx)).ok();
                    });
                menu = menu.item(item);
            }
            if live {
                menu = menu.label(tr(
                    "Detén la emisión y la grabación para cambiarlos",
                    "Stop streaming and recording to change it",
                ));
            }
            let weak = weak.clone();
            menu.separator().item(
                PopupMenuItem::new(tr("Preview en modo ahorro (30 fps)", "Eco preview (30 fps)")).checked(video.eco_preview).on_click(
                    move |_, _, cx| {
                        weak.update(cx, |m, cx| m.toggle_eco_preview(cx)).ok();
                    },
                ),
            )
        });
    // El selector sólo existe para localizar el botón en los tests de clic.
    div().debug_selector(|| "fps-status".into()).child(button)
}

impl Render for Dock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let main = self.main.clone();
        let m = main.read(cx);
        let cx: &App = cx;
        // Sólo cuentan hasta que la columna tiene tamaño propio (primer frame).
        let available = f32::from(window.viewport_size().width) - COLUMN_GAP;
        let widths = Self::initial_widths(&m.config.ui.dock_columns, available);
        v_flex().size_full().child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px(px(COLUMN_GAP / 2.))
                .pt_1()
                .pb_2()
                .child(
                    h_resizable("dock-columns")
                        .with_state(&self.columns)
                        .with_handle_appearance(divider_handle())
                        .children(self.panels.iter().enumerate().map(|(ix, panel)| {
                            let view = AnyView::from(panel.clone()).cached(StyleRefinement::default().size_full());
                            column(ix, widths[ix], card(v_flex().size_full().child(view), cx))
                        })),
                ),
        )
    }
}

/// Pinta el nivel de cada vúmetro sobre su pista (ver `MeterSlots`), igual que
/// lo haría el panel: la escala de color hasta el nivel si el canal está
/// activo y una barra gris si no. `active`: micro, sistema y máster.
/// Lo que se ve de una barra: su pista recortada por la zona visible del panel,
/// o nada si queda fuera (un canal detrás del scroll del mezclador). Un recorte
/// vacío no vale: al ajustarlo a píxeles GPUI lo redondea hacia fuera y, en una
/// posición fraccionaria (con zoom), dejaba ver una línea de un píxel.
pub fn meter_clip(track: Bounds<Pixels>, visible: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let clip = track.intersect(&visible);
    (clip.size.width > px(0.) && clip.size.height > px(0.)).then_some(clip)
}

fn paint_meter_levels(
    window: &mut Window,
    slots: &[Option<(Bounds<Pixels>, Bounds<Pixels>)>; meters::BARS],
    shown: &[bool],
    db: [f32; meters::BARS],
    active: &[bool],
    gray: Hsla,
) {
    // `rounded_full`: radio de la mitad del lado menor. `start` y `end` son los
    // extremos de la barra: izquierda y derecha o, en vertical, abajo y arriba.
    let quad = |bounds: Bounds<Pixels>, background: Background, start: bool, end: bool, vertical: bool| {
        let r = bounds.size.width.min(bounds.size.height) / 2.;
        let (s, e) = (if start { r } else { px(0.) }, if end { r } else { px(0.) });
        let corners = if vertical {
            Corners { top_left: e, top_right: e, bottom_left: s, bottom_right: s }
        } else {
            Corners { top_left: s, bottom_left: s, top_right: e, bottom_right: e }
        };
        fill(bounds, background).corner_radii(corners)
    };
    for (ix, slot) in slots.iter().enumerate() {
        let Some((track, visible)) = slot.filter(|_| shown[ix / 2]) else { continue };
        // Una pista más alta que ancha es de un mezclador en columnas: se llena hacia arriba.
        let vertical = track.size.height > track.size.width;
        let length = f32::from(if vertical { track.size.height } else { track.size.width });
        // El tramo `from..from + len` de la barra, medido desde su inicio.
        let part = |from: f32, len: f32| {
            if vertical {
                let bottom = track.origin.y + track.size.height;
                Bounds { origin: point(track.origin.x, bottom - px(from + len)), size: size(track.size.width, px(len)) }
            } else {
                Bounds { origin: point(track.origin.x + px(from), track.origin.y), size: size(px(len), track.size.height) }
            }
        };
        // La pista recorta su contenido (`overflow_hidden`), igual que la zona visible del panel.
        let Some(bounds) = meter_clip(track, visible) else { continue };
        let mask = ContentMask { bounds };
        window.with_content_mask(Some(mask), |window| {
            if !active[ix / 2] {
                let len = length * meters::fraction(db[ix]);
                if len > 0. {
                    window.paint_quad(quad(part(0., len), gray.into(), true, true, vertical));
                }
                return;
            }
            let segments = meters::segments(db[ix]);
            let last = segments.len().saturating_sub(1);
            let mut from = 0.;
            for (i, (fraction, start_color, end_color)) in segments.into_iter().enumerate() {
                let len = length * fraction;
                let background: Background = if start_color == end_color {
                    start_color.into()
                } else {
                    linear_gradient(if vertical { 0. } else { 90. }, linear_color_stop(start_color, 0.), linear_color_stop(end_color, 1.))
                };
                window.paint_quad(quad(part(from, len), background, i == 0, i == last, vertical));
                from += len;
            }
        });
    }
}

/// Datos de dispositivos para los diálogos de «Añadir fuente».
pub struct Devices {
    pub shareable: ShareableContent,
    pub cameras: Vec<DeviceInfo>,
}

impl Devices {
    /// Bloqueante (hasta ~3 s): llamar en segundo plano.
    pub fn load(kind: dialogs::NewSource) -> Self {
        if kind == dialogs::NewSource::Camera {
            Self { shareable: ShareableContent::default(), cameras: devices::list_cameras() }
        } else {
            Self { shareable: devices::list_shareable(), cameras: Vec::new() }
        }
    }
}

#[cfg(test)]
mod stream_hint_tests {
    use super::stream_hint;

    #[test]
    fn the_hint_says_what_happens_when_stopping() {
        assert_eq!(stream_hint(2, false, false), "Emitirás a 2 destinos a la vez");
        assert_eq!(stream_hint(1, false, false), "Emitirás a 1 destino");
        assert_eq!(stream_hint(2, true, false), "Al parar, terminarás en 2 destinos");
        assert_eq!(stream_hint(1, true, false), "Al parar, terminarás en 1 destino");
        assert_eq!(stream_hint(0, false, false), "Ningún destino activo");
        assert_eq!(stream_hint(2, true, true), "Mantén pulsado para detener");
        assert_eq!(stream_hint(2, false, true), "Mantén pulsado para iniciar");
    }
}

fn take_slot(kind: ClipKind) -> usize {
    match kind {
        ClipKind::Clip => 0,
        ClipKind::Short => 1,
    }
}

/// «Clip guardado» con el nombre del archivo y un botón para verlo en su carpeta.
/// Un cambio de estado de un destino que merece un aviso: en directo nadie
/// mira la fila pequeña de cada destino.
#[derive(Debug, PartialEq)]
enum DestAlert {
    /// Se cortó (o no llegó a conectar) y está reintentando.
    Lost(String),
    /// Se dio por perdido: ya no lo reintenta.
    Failed(String),
    /// Volvió después de un corte.
    Back,
}

fn dest_alerts(before: &[DestStats], after: &[DestStats]) -> Vec<(u64, DestAlert)> {
    after
        .iter()
        .filter_map(|now| {
            let was = before.iter().find(|d| d.id == now.id)?.state.as_ref()?;
            let alert = match (was, now.state.as_ref()?) {
                (DestState::Live | DestState::Connecting, DestState::Reconnecting { error, .. }) => DestAlert::Lost(error.clone()),
                (DestState::Failed(_), DestState::Failed(_)) => return None,
                (_, DestState::Failed(error)) => DestAlert::Failed(error.clone()),
                (DestState::Reconnecting { .. }, DestState::Live) => DestAlert::Back,
                _ => return None,
            };
            Some((now.id, alert))
        })
        .collect()
}

/// En directo, pero todos los destinos se cortaron o se dieron por perdidos.
fn nothing_on_air(dests: &[DestStats]) -> bool {
    !dests.is_empty()
        && dests.iter().all(|d| matches!(d.state, Some(DestState::Reconnecting { .. } | DestState::Failed(_) | DestState::Stopped)))
}

/// El aviso de por qué se pierden imágenes, con lo que se puede hacer.
fn strain_notification(cause: super::strain::Cause, loss: super::strain::Loss, stats: &Stats) -> Notification {
    use super::strain::Cause;
    let lost = trf!(
        "Se han perdido {} de {} imágenes en {} s.",
        "{} of {} frames were lost in {} s.",
        loss.lost,
        loss.of,
        loss.secs
    );
    let gpu = stats.gpu.utilization_avg.map_or_else(String::new, |u| {
        trf!(" La gráfica está al {u:.0} %.", " The graphics card is at {u:.0}%.")
    });
    let (title, why, fix) = match cause {
        Cause::Render => (
            tr("La gráfica no llega a componer cada imagen", "The graphics card can't composite every frame"),
            format!("{lost}{gpu}"),
            tr(
                "Suele ser un juego usándola a fondo: limita sus fps o activa su V-Sync. También ayuda quitar fuentes de navegador o vídeo que no se vean.",
                "Usually a game using it fully: cap its fps or turn on its V-Sync. Removing browser or video sources that aren't visible also helps.",
            ),
        ),
        Cause::Encoder { hardware: true } => (
            tr("La gráfica no da abasto codificando", "The graphics card can't keep up encoding"),
            format!("{lost}{gpu}"),
            tr(
                "Otra app (un juego) la está usando a fondo: limita sus fps o activa su V-Sync, o baja los fps o la resolución del lienzo.",
                "Another app (a game) is using it fully: cap its fps or turn on its V-Sync, or lower the canvas fps or resolution.",
            ),
        ),
        Cause::Encoder { hardware: false } => (
            tr("El procesador no da abasto codificando", "The processor can't keep up encoding"),
            lost,
            tr(
                "Se codifica con el procesador (x264). Cierra apps pesadas, conecta el cargador si es un portátil, o baja la resolución o los fps del lienzo.",
                "Encoding runs on the processor (x264). Close heavy apps, plug in the charger on a laptop, or lower the canvas resolution or fps.",
            ),
        ),
        Cause::Network => {
            let bitrate = stats.bitrates.iter().find(|b| b.current < b.target).map_or_else(String::new, |b| {
                trf!(" La calidad ya bajó a {} kbps.", " Quality already went down to {} kbps.", b.current)
            });
            (
                tr("La conexión no deja salir todo el vídeo", "The connection can't send all the video"),
                format!("{lost}{bitrate}"),
                tr(
                    "Usa cable en vez de wifi si puedes y cierra descargas o llamadas. Con Starlink, los cortes por obstrucciones o lluvia se recuperan solos.",
                    "Use a cable instead of wifi if you can and close downloads or calls. With Starlink, drops from obstructions or rain recover on their own.",
                ),
            )
        }
    };
    Notification::warning(format!("{why}\n{fix}")).title(title)
}

fn dest_alert_notification(name: &str, alert: DestAlert) -> Notification {
    match alert {
        DestAlert::Lost(error) => Notification::warning(trf!("{error}. Reintentando…", "{error}. Retrying…"))
            .title(trf!("{name}: se perdió la conexión", "{name}: connection lost")),
        DestAlert::Failed(error) => Notification::error(error)
            .title(trf!("{name} ya no recibe la emisión", "{name} is no longer receiving the stream"))
            .autohide(false),
        DestAlert::Back => Notification::success(tr("Vuelve a recibir la emisión.", "It's receiving the stream again."))
            .title(trf!("{name}: conexión recuperada", "{name}: connection restored")),
    }
}

fn clip_saved_notification(kind: ClipKind, silent: bool, path: std::path::PathBuf) -> Notification {
    let (reveal, button) = (path.clone(), path.clone());
    Notification::success(path.file_name().unwrap_or_default().to_string_lossy().to_string())
        .title(clip_saved_title(kind, silent))
        .on_click(move |_, _, cx| cx.reveal_path(&reveal))
        .action(move |_, _, _| {
            let path = button.clone();
            Button::new("clip-reveal")
                .small()
                .primary()
                .label(tr("Mostrar en carpeta", "Show in folder"))
                .on_click(move |_, _, cx| cx.reveal_path(&path))
        })
        // Con botón no se ocultaría sola; en directo se acumularían.
        .autohide(true)
}

/// Título del aviso de un clip guardado.
fn clip_saved_title(kind: ClipKind, silent: bool) -> &'static str {
    match (kind, silent) {
        (ClipKind::Clip, false) => tr("Clip guardado", "Clip saved"),
        (ClipKind::Short, false) => tr("Short guardado", "Short saved"),
        (ClipKind::Clip, true) => tr("Clip guardado sin sonido: el audio no estaba listo", "Clip saved without sound: the audio wasn't ready"),
        (ClipKind::Short, true) => tr("Short guardado sin sonido: el audio no estaba listo", "Short saved without sound: the audio wasn't ready"),
    }
}

#[cfg(test)]
mod dest_alert_tests {
    use super::{DestAlert, dest_alerts};
    use crate::engine::{DestState, DestStats};

    fn dest(id: u64, state: DestState) -> DestStats {
        DestStats { id, state: Some(state), ..Default::default() }
    }

    fn lost(attempt: u32) -> DestState {
        DestState::Reconnecting { attempt, error: "se cortó".into() }
    }

    #[test]
    fn a_drop_while_live_is_announced_once() {
        let before = [dest(1, DestState::Live), dest(2, DestState::Live)];
        let after = [dest(1, lost(1)), dest(2, DestState::Live)];
        assert_eq!(dest_alerts(&before, &after), vec![(1, DestAlert::Lost("se cortó".into()))]);
        assert_eq!(dest_alerts(&after, &[dest(1, lost(2)), dest(2, DestState::Live)]), vec![]);
    }

    #[test]
    fn a_first_connection_that_fails_is_announced() {
        let before = [dest(1, DestState::Connecting)];
        assert_eq!(dest_alerts(&before, &[dest(1, lost(1))]), vec![(1, DestAlert::Lost("se cortó".into()))]);
    }

    #[test]
    fn giving_up_and_coming_back_are_announced() {
        let failed = [dest(1, DestState::Failed("clave".into()))];
        assert_eq!(dest_alerts(&[dest(1, lost(3))], &failed), vec![(1, DestAlert::Failed("clave".into()))]);
        assert_eq!(dest_alerts(&failed, &failed), vec![]);
        assert_eq!(dest_alerts(&[dest(1, lost(3))], &[dest(1, DestState::Live)]), vec![(1, DestAlert::Back)]);
    }

    #[test]
    fn starting_and_stopping_say_nothing() {
        assert_eq!(dest_alerts(&[], &[dest(1, DestState::Connecting)]), vec![]);
        assert_eq!(dest_alerts(&[dest(1, DestState::Connecting)], &[dest(1, DestState::Live)]), vec![]);
        assert_eq!(dest_alerts(&[dest(1, DestState::Live)], &[dest(1, DestState::Stopped)]), vec![]);
        assert_eq!(dest_alerts(&[dest(1, DestState::Live)], &[]), vec![]);
    }
}

#[cfg(test)]
mod clip_notice_tests {
    use super::{ClipKind, clip_saved_title};

    #[test]
    fn a_silent_clip_says_so() {
        assert_eq!(clip_saved_title(ClipKind::Clip, false), "Clip guardado");
        assert_eq!(clip_saved_title(ClipKind::Short, false), "Short guardado");
        assert!(clip_saved_title(ClipKind::Clip, true).contains("sin sonido"));
        assert!(clip_saved_title(ClipKind::Short, true).contains("sin sonido"));
    }
}
