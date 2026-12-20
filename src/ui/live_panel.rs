//! Panel lateral: el chat combinado
//! de Twitch y YouTube y la información del stream de Twitch.

use super::chat::{self, Chat};
use super::main_view::MainView;
use super::twitch::{Twitch, languages, lucide};
use super::kick::KickStatus;
use super::youtube::YouTube;
use super::{AppIcon, palette};
use crate::config::Platform;
use crate::i18n::tr;
use crate::twitch::api;
use crate::twitch::chat::ChatStatus;
use crate::twitch::commands;
use crate::youtube::chat::Status as YtStatus;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, Position};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::message_scroller::MessageScroller;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

pub const PANEL_WIDTH: f32 = 340.;

/// Botón de la barra superior que muestra u oculta el panel.
pub fn toggle_button(selected: bool) -> Button {
    Button::new("toggle-chat-panel")
        .ghost()
        .small()
        .icon(AppIcon::MessageSquare.icon())
        .selected(selected)
        .tooltip(tr("Panel de chat e información del stream", "Chat and stream info panel"))
}

/// A qué chats se envía lo que se escribe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendTarget {
    All,
    Only(Platform),
}

impl SendTarget {
    fn label(self) -> String {
        match self {
            SendTarget::All => tr("Todos", "All").into(),
            SendTarget::Only(platform) => trf!("Sólo {}", "{} only", platform.label()),
        }
    }
}

/// Búsqueda de categorías en Twitch o, sin Twitch, en Kick.
type CategorySearch = std::pin::Pin<Box<dyn Future<Output = anyhow::Result<Vec<api::Category>>>>>;

/// Los chats en el orden del panel.
const CHAT_PLATFORMS: [Platform; 3] = [Platform::Twitch, Platform::Kick, Platform::YouTube];

/// Lo que el panel necesita saber de un chat para decidir si se muestra.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChatAvailability {
    pub platform: Platform,
    /// Cuenta conectada (Kick: hay canal).
    pub connected: bool,
    /// Se puede escribir en él.
    pub writable: bool,
    /// Sólo tiene chat con un directo en marcha (YouTube).
    pub live_only: bool,
    pub live: bool,
}

/// Chats que se muestran: los conectados y, mientras se emite, sólo los de
/// plataformas con un destino activo. YouTube, además, sólo con directo.
pub fn shown_chats(chats: &[ChatAvailability], streaming: bool, active: &[Platform]) -> Vec<Platform> {
    CHAT_PLATFORMS
        .into_iter()
        .filter(|platform| {
            chats.iter().any(|c| {
                c.platform == *platform && c.connected && (!c.live_only || c.live) && (!streaming || active.contains(platform))
            })
        })
        .collect()
}

/// Plataformas cuyos mensajes nuevos se descartan: emitiendo, las que no
/// tienen un destino activo. (No depende de si YouTube está en directo: sus
/// primeros mensajes llegan a la vez que el aviso de que empezó.)
pub fn hidden_chats(streaming: bool, active: &[Platform]) -> Vec<Platform> {
    if !streaming {
        return Vec::new();
    }
    CHAT_PLATFORMS.into_iter().filter(|p| !active.contains(p)).collect()
}

/// Qué se ve junto al campo del chat: el menú para elegir destino (dos o más
/// chats en los que escribir), el logo del único chat al que va, o los chats
/// que sólo se leen (sin cuenta conectada no se puede escribir en ellos).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetControl {
    Hidden,
    Fixed(Platform),
    Menu,
    ReadOnly(Vec<Platform>),
}

pub fn target_control(shown: &[Platform], writable: &[Platform]) -> TargetControl {
    match writable {
        [] if shown.is_empty() => TargetControl::Hidden,
        [] => TargetControl::ReadOnly(shown.to_vec()),
        [only] => TargetControl::Fixed(*only),
        _ => TargetControl::Menu,
    }
}

/// A qué chats va un mensaje: el elegido si se muestra (vacío si no se puede
/// escribir en él: el chat lo explica) y, con «Todos» o si el elegido ya no
/// se muestra, todos los mostrados en los que se puede escribir.
fn send_route(target: SendTarget, shown: &[Platform], writable: &[Platform]) -> Vec<Platform> {
    match target {
        SendTarget::Only(platform) if shown.contains(&platform) => {
            if writable.contains(&platform) { vec![platform] } else { Vec::new() }
        }
        _ => shown.iter().copied().filter(|p| writable.contains(p)).collect(),
    }
}

/// Plataformas donde se puede aplicar la información del stream, y si van
/// marcadas de entrada: las conectadas (YouTube, sólo con un directo) y,
/// marcadas, las que tienen un destino activo (todas, si no hay ninguno).
pub fn info_targets(connected: &[Platform], active: &[Platform], youtube_live: bool) -> Vec<(Platform, bool)> {
    CHAT_PLATFORMS
        .into_iter()
        .filter(|p| connected.contains(p) && (*p != Platform::YouTube || youtube_live))
        .map(|p| (p, active.is_empty() || active.contains(&p)))
        .collect()
}

/// Se puede pulsar «Actualizar»: no está guardando, hay alguna plataforma
/// marcada y, si Twitch lo está, su canal ya se cargó.
pub fn save_ready(busy: bool, twitch_loaded: bool, targets: &[(Platform, bool)]) -> bool {
    let twitch_checked = targets.iter().any(|(p, on)| *p == Platform::Twitch && *on);
    !busy && targets.iter().any(|(_, on)| *on) && (twitch_loaded || !twitch_checked)
}

/// Kick o YouTube aún guardando (lo de Twitch lo dice `channel_busy`).
fn others_pending(report: &[(Platform, SaveState)]) -> bool {
    report.iter().any(|(p, state)| *p != Platform::Twitch && *state == SaveState::Pending)
}

/// Cómo fue guardar la información en una plataforma.
#[derive(Clone, Debug, PartialEq)]
enum SaveState {
    Pending,
    Done,
    /// Guardado, con un aviso (p. ej. la categoría no existe en Kick).
    Warning(String),
    Failed(String),
}

/// Textos de ejemplo de los campos: mensaje, título, categoría y etiquetas.
fn placeholders() -> [&'static str; 4] {
    [
        tr("Enviar un mensaje", "Send a message"),
        tr("Título del directo", "Stream title"),
        tr("Busca una categoría", "Search for a category"),
        tr("Español, programacion", "English, programming"),
    ]
}

/// Aviso de sesión caducada de cualquiera de los chats.
fn session_expired() -> &'static str {
    tr("Sesión caducada: vuelve a conectar en Ajustes → Emisión", "Session expired: reconnect in Settings → Stream")
}

pub struct LivePanel {
    main: Entity<MainView>,
    chat: Entity<Chat>,
    twitch: Entity<Twitch>,
    youtube: Entity<YouTube>,
    kick: Entity<super::kick::Kick>,
    tab: usize,
    target: SendTarget,
    message: Entity<InputState>,
    title: Entity<InputState>,
    category: Entity<InputState>,
    tags: Entity<InputState>,
    language: String,
    /// Categoría elegida de la lista de resultados (la del canal al cargar).
    category_pick: Option<api::Category>,
    /// Casillas de «Aplicar en» que se han cambiado a mano.
    apply: Vec<(Platform, bool)>,
    /// Resultado del último «Actualizar» en cada plataforma.
    report: Vec<(Platform, SaveState)>,
    /// Ya se rellenó el formulario desde Kick o YouTube (sin Twitch).
    prefilled: bool,
    results: Vec<api::Category>,
    searching: bool,
    /// La última búsqueda de categorías falló (sin red, sesión caducada…).
    search_error: Option<String>,
    search_seq: u64,
    loaded_revision: u64,
    form_error: Option<String>,
    /// Sugerencia de comando seleccionada y si el usuario cerró la lista (Esc).
    suggestion_ix: usize,
    suggestions_dismissed: bool,
    /// Idioma de los textos de ejemplo de los campos (`true`: inglés). Se
    /// rehacen al pintar si ha cambiado.
    placeholders_english: bool,
    /// Veces que se ha construido (para comprobar qué se repinta).
    #[cfg(test)]
    renders: usize,
    _subs: Vec<Subscription>,
}

impl LivePanel {
    pub fn new(
        main: Entity<MainView>,
        chat: Entity<Chat>,
        twitch: Entity<Twitch>,
        youtube: Entity<YouTube>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let [message_hint, title_hint, category_hint, tags_hint] = placeholders();
        let message = cx.new(|cx| InputState::new(window, cx).placeholder(message_hint));
        let title = cx.new(|cx| InputState::new(window, cx).placeholder(title_hint));
        let category = cx.new(|cx| InputState::new(window, cx).placeholder(category_hint));
        let tags = cx.new(|cx| InputState::new(window, cx).placeholder(tags_hint));
        let kick = main.read(cx).kick.clone();
        let _subs = vec![
            cx.observe(&chat, |_, _, cx| cx.notify()),
            cx.observe(&youtube, |_, _, cx| cx.notify()),
            cx.observe(&kick, |_, _, cx| cx.notify()),
            cx.observe_in(&twitch, window, |this: &mut Self, twitch, window, cx| {
                this.sync_form(&twitch, window, cx);
                cx.notify();
            }),
            cx.subscribe_in(&message, window, |this: &mut Self, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => this.on_enter(window, cx),
                InputEvent::Change => {
                    this.suggestion_ix = 0;
                    this.suggestions_dismissed = false;
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe_in(&category, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.category_changed(window, cx);
                }
            }),
            cx.subscribe_in(&title, window, |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        let mut this = Self {
            main,
            chat,
            twitch: twitch.clone(),
            youtube,
            kick,
            tab: 0,
            target: SendTarget::All,
            message,
            title,
            category,
            tags,
            language: "es".into(),
            category_pick: None,
            apply: Vec::new(),
            report: Vec::new(),
            prefilled: false,
            results: Vec::new(),
            searching: false,
            search_error: None,
            search_seq: 0,
            loaded_revision: 0,
            form_error: None,
            suggestion_ix: 0,
            suggestions_dismissed: false,
            placeholders_english: crate::i18n::is_english(),
            #[cfg(test)]
            renders: 0,
            _subs,
        };
        this.sync_form(&twitch, window, cx);
        this
    }

    /// Rellena el formulario cuando llega información del canal nueva.
    fn sync_form(&mut self, twitch: &Entity<Twitch>, window: &mut Window, cx: &mut Context<Self>) {
        let t = twitch.read(cx);
        if t.channel_revision == self.loaded_revision {
            return;
        }
        self.loaded_revision = t.channel_revision;
        let Some(info) = t.channel.clone() else { return };
        self.title.update(cx, |s, cx| s.set_value(info.title.clone(), window, cx));
        self.category.update(cx, |s, cx| s.set_value(info.game_name.clone(), window, cx));
        self.tags.update(cx, |s, cx| s.set_value(info.tags.join(", "), window, cx));
        self.language = if info.broadcaster_language.is_empty() { "other".into() } else { info.broadcaster_language };
        self.category_pick =
            (!info.game_id.is_empty()).then_some(api::Category { id: info.game_id, name: info.game_name });
        self.search_seq += 1;
        self.results.clear();
        self.searching = false;
        self.search_error = None;
        self.form_error = None;
    }

    /// Pone los textos de ejemplo en el idioma actual si ha cambiado desde la última vez.
    fn sync_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let english = crate::i18n::is_english();
        if english == self.placeholders_english {
            return;
        }
        self.placeholders_english = english;
        let inputs = [&self.message, &self.title, &self.category, &self.tags];
        for (input, text) in inputs.into_iter().zip(placeholders()) {
            input.update(cx, |s, cx| s.set_placeholder(text, window, cx));
        }
    }

    fn availability(&self, cx: &App) -> Vec<ChatAvailability> {
        let t = self.twitch.read(cx);
        let y = self.youtube.read(cx);
        let k = self.kick.read(cx);
        vec![
            ChatAvailability { platform: Platform::Twitch, connected: t.user.is_some(), writable: !t.expired, live_only: false, live: false },
            ChatAvailability { platform: Platform::Kick, connected: k.channel(cx).is_some(), writable: k.can_write(), live_only: false, live: false },
            ChatAvailability {
                platform: Platform::YouTube,
                connected: y.channel.is_some(),
                writable: !y.expired,
                live_only: true,
                live: y.is_live(),
            },
        ]
    }

    /// Chats que se ven en el panel ahora.
    fn shown(&self, cx: &App) -> Vec<Platform> {
        let m = self.main.read(cx);
        let active: Vec<Platform> = m.config.destinations.iter().filter(|d| d.enabled).map(|d| d.platform).collect();
        shown_chats(&self.availability(cx), m.stats.streaming, &active)
    }

    /// Chats mostrados en los que se puede escribir.
    fn writable(&self, cx: &App) -> Vec<Platform> {
        let shown = self.shown(cx);
        self.availability(cx).into_iter().filter(|c| c.writable && shown.contains(&c.platform)).map(|c| c.platform).collect()
    }

    fn targets(&self, cx: &App) -> Vec<Platform> {
        send_route(self.target, &self.shown(cx), &self.writable(cx))
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.message.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        let route = self.targets(cx);
        let command = text.trim_start().starts_with('/');
        let error = |this: &Self, text: &str, cx: &mut Context<Self>| {
            this.chat.update(cx, |c, cx| c.push(chat::Line::Error(text.into()), cx));
        };
        let mut sent = false;
        // Un comando sin Twitch no va a ningún sitio: un solo aviso y ya.
        if command && !route.contains(&Platform::Twitch) {
            let text = if self.twitch.read(cx).expired {
                session_expired()
            } else {
                tr("Los comandos sólo funcionan en el chat de Twitch", "Commands only work in the Twitch chat")
            };
            error(self, text, cx);
            return;
        }
        for platform in &route {
            match platform {
                Platform::Twitch => sent |= self.twitch.update(cx, |t, cx| t.send_chat(&text, cx)),
                Platform::YouTube if !command => sent |= self.youtube.update(cx, |y, cx| y.send_message(&text, cx)),
                Platform::Kick if !command => sent |= self.kick.update(cx, |k, cx| k.send_message(&text, cx)),
                _ => {}
            }
        }
        if route.is_empty() {
            match self.target {
                // Elegido a mano y sin escritura posible: que lo explique su chat.
                SendTarget::Only(Platform::Kick) => _ = self.kick.update(cx, |k, cx| k.send_message(&text, cx)),
                SendTarget::Only(Platform::YouTube) => _ = self.youtube.update(cx, |y, cx| y.send_message(&text, cx)),
                _ if self.youtube.read(cx).channel.is_some() && !self.youtube.read(cx).is_live() && self.shown(cx).is_empty() => {
                    _ = self.youtube.update(cx, |y, cx| y.send_message(&text, cx));
                }
                // Con la sesión caducada «conecta Twitch» confundiría: ya lo está.
                _ if self.twitch.read(cx).expired || self.kick.read(cx).expired || self.youtube.read(cx).expired => {
                    error(self, session_expired(), cx)
                }
                _ => error(
                    self,
                    tr("Conecta Twitch, Kick o YouTube para escribir en el chat", "Connect Twitch, Kick or YouTube to write in the chat"),
                    cx,
                ),
            }
        }
        if sent {
            self.message.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    fn category_connection_hint(&self, cx: &App) -> &'static str {
        let twitch = self.twitch.read(cx);
        if twitch.user.is_some() && crate::twitch::client_id(&self.main.read(cx).config.twitch_client_id).is_none() {
            tr(
                "Esta copia no tiene el Client ID de Twitch. Usa la versión instalada o configura el ID en Ajustes → Emisión.",
                "This copy is missing the Twitch Client ID. Use the installed version or set the ID in Settings → Stream.",
            )
        } else if twitch.expired {
            tr("Vuelve a conectar Twitch en Ajustes → Emisión.", "Reconnect Twitch in Settings → Stream.")
        } else if self.kick.read(cx).expired {
            tr("Vuelve a conectar Kick en Ajustes → Emisión.", "Reconnect Kick in Settings → Stream.")
        } else {
            tr("Para buscar categorías, conecta Twitch o Kick en Ajustes → Emisión.", "To search categories, connect Twitch or Kick in Settings → Stream.")
        }
    }

    fn category_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.category.read(cx).value().trim().to_string();
        if self.category_pick.as_ref().is_some_and(|c| c.name == query) {
            return;
        }
        // Al escribir, la categoría anterior deja de estar elegida.
        self.category_pick = None;
        self.results.clear();
        self.search_seq += 1;
        let seq = self.search_seq;
        self.searching = !query.is_empty();
        self.search_error = None;
        if query.is_empty() {
            cx.notify();
            return;
        }
        let twitch = self.twitch.clone();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let search = this
                .update(cx, |this, cx| {
                    if this.search_seq != seq {
                        return None;
                    }
                    let search = twitch.read(cx).search_categories(query.clone()).map(|f| Box::pin(f) as CategorySearch);
                    let search = search.or_else(|| {
                        // Sin Twitch, se busca en Kick (con su id como texto).
                        let client = this.kick.read(cx).client()?;
                        let future = super::twitch::blocking(move || {
                            Ok(client
                                .search_categories(&query)?
                                .into_iter()
                                .map(|c| api::Category { id: c.id.to_string(), name: c.name })
                                .collect())
                        });
                        Some(Box::pin(future) as CategorySearch)
                    });
                    // Una consulta obsoleta no toca la actual. Si ésta sigue vigente
                    // y no hay cliente, tampoco habrá una respuesta que quite el aviso.
                    if search.is_none() {
                        this.searching = false;
                        this.search_error = Some(this.category_connection_hint(cx).into());
                        cx.notify();
                    }
                    search
                })
                .ok()
                .flatten();
            let Some(search) = search else { return };
            let result = search.await;
            this.update(cx, |this, cx| {
                if this.search_seq != seq {
                    return;
                }
                this.searching = false;
                this.search_error = result.as_ref().err().map(|e| {
                    log::warn!("Búsqueda de categorías: {e:#}");
                    trf!("No se pudo buscar: {e}", "Couldn't search: {e}")
                });
                this.results = result.unwrap_or_default();
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn pick(&mut self, category: api::Category, window: &mut Window, cx: &mut Context<Self>) {
        self.search_seq += 1;
        self.searching = false;
        self.search_error = None;
        self.results.clear();
        let name = category.name.clone();
        self.category_pick = Some(category);
        self.category.update(cx, |s, cx| s.set_value(name, window, cx));
        cx.notify();
    }

    /// Plataformas donde se puede aplicar la información, con las casillas
    /// cambiadas a mano.
    pub fn info_platforms(&self, cx: &App) -> Vec<(Platform, bool)> {
        let t = self.twitch.read(cx);
        let y = self.youtube.read(cx);
        let k = self.kick.read(cx);
        let connected: Vec<Platform> = [
            (Platform::Twitch, t.user.is_some() && !t.expired),
            (Platform::Kick, k.client().is_some()),
            (Platform::YouTube, y.client().is_some()),
        ]
        .into_iter()
        .filter_map(|(p, on)| on.then_some(p))
        .collect();
        let active: Vec<Platform> =
            self.main.read(cx).config.destinations.iter().filter(|d| d.enabled).map(|d| d.platform).collect();
        info_targets(&connected, &active, y.is_live())
            .into_iter()
            .map(|(p, on)| (p, self.apply.iter().find(|(q, _)| *q == p).map_or(on, |(_, v)| *v)))
            .collect()
    }

    /// La pestaña «Información del stream» sale con cualquier cuenta conectada.
    pub fn has_info_tab(&self, cx: &App) -> bool {
        self.twitch.read(cx).user.is_some() || self.kick.read(cx).connected(cx) || self.youtube.read(cx).channel.is_some()
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.twitch.read(cx).channel_busy || others_pending(&self.report) {
            return;
        }
        let info = match self.form_info(cx) {
            Ok(info) => info,
            Err(error) => {
                self.form_error = Some(error);
                cx.notify();
                return;
            }
        };
        let targets: Vec<Platform> = self.info_platforms(cx).into_iter().filter_map(|(p, on)| on.then_some(p)).collect();
        if targets.is_empty() {
            self.form_error = Some(tr("Elige al menos una plataforma en «Aplicar en»", "Choose at least one platform under “Apply to”").into());
            cx.notify();
            return;
        }
        self.form_error = None;
        self.report = targets.iter().map(|p| (*p, SaveState::Pending)).collect();
        for platform in targets {
            match platform {
                Platform::Twitch => self.twitch.update(cx, |t, cx| t.save_channel(info.clone(), cx)),
                Platform::Kick => {
                    let Some(client) = self.kick.read(cx).client() else {
                        // Se desconectó entre tanto: falla en vez de quedarse «…» (y bloquear «Actualizar»).
                        self.mark(Platform::Kick, SaveState::Failed(tr("no está conectado", "not connected").into()));
                        continue;
                    };
                    let (title, tags) = (info.title.clone(), info.tags.clone());
                    let category = Some(info.game_name.clone()).filter(|n| !n.is_empty());
                    let task = super::twitch::blocking(move || client.apply_info(&title, category.as_deref(), &tags));
                    self.finish_save(Platform::Kick, async move { task.await.map(|warning| warning.map_or(SaveState::Done, SaveState::Warning)) }, cx);
                }
                Platform::YouTube => {
                    let Some(client) = self.youtube.read(cx).client() else {
                        // Se desconectó entre tanto: falla en vez de quedarse «…» (y bloquear «Actualizar»).
                        self.mark(Platform::YouTube, SaveState::Failed(tr("no está conectado", "not connected").into()));
                        continue;
                    };
                    let title = info.title.clone();
                    let task = super::twitch::blocking(move || client.retitle_live(&title));
                    self.finish_save(Platform::YouTube, async move { task.await.map(|_| SaveState::Done) }, cx);
                }
                _ => {}
            }
        }
        cx.notify();
    }

    fn mark(&mut self, platform: Platform, state: SaveState) {
        if let Some((_, slot)) = self.report.iter_mut().find(|(p, _)| *p == platform) {
            *slot = state;
        }
    }

    fn finish_save(
        &mut self,
        platform: Platform,
        task: impl Future<Output = anyhow::Result<SaveState>> + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let state = task.await.unwrap_or_else(|e| SaveState::Failed(format!("{e:#}")));
            this.update(cx, |this, cx| {
                this.mark(platform, state);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// «Twitch ✓ · Kick: …» del último «Actualizar» (Twitch, por su estado).
    fn report_line(&self, cx: &App) -> Option<String> {
        // Sólo Twitch: su error ya se muestra aparte.
        if self.report.iter().all(|(p, _)| *p == Platform::Twitch) {
            return None;
        }
        let t = self.twitch.read(cx);
        let parts: Vec<String> = self
            .report
            .iter()
            .map(|(platform, state)| {
                let state = match state {
                    SaveState::Pending if *platform == Platform::Twitch && !t.channel_busy => match &t.channel_error {
                        Some(error) => SaveState::Failed(error.clone()),
                        None => SaveState::Done,
                    },
                    other => other.clone(),
                };
                match state {
                    SaveState::Pending => format!("{} …", platform.label()),
                    SaveState::Done => format!("{} ✓", platform.label()),
                    SaveState::Warning(w) => format!("{} ✓ ({w})", platform.label()),
                    SaveState::Failed(e) => format!("{}: {e}", platform.label()),
                }
            })
            .collect();
        Some(parts.join(" · "))
    }

    /// Sin Twitch, el formulario se rellena con lo de Kick o, si no, con el
    /// título del directo de YouTube.
    fn prefill_without_twitch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prefilled || self.twitch.read(cx).user.is_some() {
            return;
        }
        self.prefilled = true;
        let kick = self.kick.read(cx).client();
        let youtube = self.youtube.read(cx).client();
        cx.spawn_in(window, async move |this, cx| {
            let loaded = super::twitch::blocking(move || {
                if let Some(kick) = kick {
                    let info = kick.channel_info()?;
                    return Ok(Some((info.title, info.category.map(|c| api::Category { id: c.id.to_string(), name: c.name }), info.tags)));
                }
                if let Some(youtube) = youtube {
                    return Ok(youtube.active_broadcasts()?.into_iter().next().map(|b| (b.title, None, Vec::new())));
                }
                Ok(None)
            })
            .await;
            let Ok(Some((title, category, tags))) = loaded.map_err(|e| log::warn!("Información del stream: {e:#}")) else { return };
            this.update_in(cx, |this, window, cx| {
                if !this.title.read(cx).value().trim().is_empty() {
                    return;
                }
                this.title.update(cx, |s, cx| s.set_value(title, window, cx));
                this.tags.update(cx, |s, cx| s.set_value(tags.join(", "), window, cx));
                if let Some(category) = category {
                    this.pick(category, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn form_info(&self, cx: &App) -> Result<api::ChannelInfo, String> {
        let title = self.title.read(cx).value().trim().to_string();
        if title.is_empty() {
            return Err(tr("El título no puede estar vacío", "The title can't be empty").into());
        }
        if title.chars().count() > 140 {
            return Err(tr("El título admite como máximo 140 caracteres", "The title can be at most 140 characters").into());
        }
        let category_text = self.category.read(cx).value().trim().to_string();
        let (game_id, game_name) = match &self.category_pick {
            Some(c) => (c.id.clone(), c.name.clone()),
            None if category_text.is_empty() => (String::new(), String::new()),
            None => return Err(tr("Elige la categoría de la lista de resultados", "Choose the category from the results list").into()),
        };
        let tags = api::parse_tags(&self.tags.read(cx).value())?;
        Ok(api::ChannelInfo { title, game_id, game_name, broadcaster_language: self.language.clone(), tags })
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.main.update(cx, |m, cx| {
            m.config.ui.twitch_panel = false;
            m.settings_changed(cx);
        });
    }
}

impl LivePanel {
    /// Avisos de estado de cada chat (conectando, desconectado, sesión caducada…).
    fn chat_statuses(&self, cx: &App) -> Vec<(Platform, String, Hsla)> {
        let muted = cx.theme().muted_foreground;
        let shown = self.shown(cx);
        let mut statuses = Vec::new();
        let t = self.twitch.read(cx);
        if t.user.is_some() {
            match &t.chat_status {
                _ if t.expired => statuses.push((Platform::Twitch, session_expired().into(), palette::warn())),
                ChatStatus::Connected => {}
                ChatStatus::Connecting => {
                    statuses.push((Platform::Twitch, tr("Conectando al chat…", "Connecting to chat…").into(), muted))
                }
                ChatStatus::Disconnected(error) => statuses.push((
                    Platform::Twitch,
                    trf!("Chat desconectado, reintentando… ({error})", "Chat disconnected, retrying… ({error})"),
                    palette::warn(),
                )),
            }
        }
        let k = self.kick.read(cx);
        match &k.status {
            KickStatus::Connecting => statuses.push((Platform::Kick, tr("Conectando al chat…", "Connecting to chat…").into(), muted)),
            KickStatus::Error(error) => statuses.push((
                Platform::Kick,
                trf!("Chat desconectado, reintentando… ({error})", "Chat disconnected, retrying… ({error})"),
                palette::warn(),
            )),
            KickStatus::Off | KickStatus::Connected => {}
        }
        if k.expired {
            statuses.push((Platform::Kick, session_expired().into(), palette::warn()));
        }
        let y = self.youtube.read(cx);
        if y.channel.is_some() {
            match &y.status {
                _ if y.expired => statuses.push((Platform::YouTube, session_expired().into(), palette::warn())),
                YtStatus::Live { .. } | YtStatus::Waiting => {}
                YtStatus::Error(error) => statuses.push((Platform::YouTube, error.clone(), palette::warn())),
            }
        }
        // El chat de YouTube sólo se ve en directo: un error que impide
        // encontrar ese directo se avisa aunque su pestaña no esté.
        let m = self.main.read(cx);
        let youtube_on = !m.stats.streaming || m.config.destinations.iter().any(|d| d.enabled && d.platform == Platform::YouTube);
        statuses.retain(|(platform, _, _)| shown.contains(platform) || (*platform == Platform::YouTube && youtube_on));
        statuses
    }

    fn chat_tab(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let statuses = self.chat_statuses(cx);
        let c = self.chat.read(cx);
        let empty = c.lines().is_empty();
        // Los avisos del moderador cuya línea no se ve entera se fijan encima del chat. Se decide
        // al colocar la lista, en el mismo frame: `alert_rows` apunta dónde ha quedado cada línea.
        let alert_rows: Rc<RefCell<HashMap<u64, Bounds<Pixels>>>> = Rc::default();
        let alerts: Vec<(u64, AnyElement)> = c
            .alerts()
            .iter()
            .map(|(key, message)| (*key, chat::pinned_alert(c, *key, message, self.chat.downgrade(), cx)))
            .collect();
        let rows = alert_rows.clone();
        let scroller_state = c.scroller.clone();
        let writable = self.writable(cx).iter().any(|p| match p {
            Platform::Twitch => self.twitch.read(cx).chat_status == ChatStatus::Connected,
            Platform::YouTube => self.youtube.read(cx).is_live(),
            _ => true,
        });
        let (weak_chat, weak_twitch) = (self.chat.downgrade(), self.twitch.downgrade());
        let scroller = MessageScroller::new("live-chat", scroller_state, move |ix, _, cx| {
            let (Some(chat), Some(twitch)) = (weak_chat.upgrade(), weak_twitch.upgrade()) else {
                return div().into_any_element();
            };
            let c = chat.read(cx);
            let Some(line) = c.lines().get(ix) else { return div().into_any_element() };
            let row = chat::chat_line(c, line, twitch.read(cx), chat.downgrade(), cx);
            let key = line.key;
            if !c.alerts().iter().any(|(alert, _)| *alert == key) {
                return row;
            }
            let rows = rows.clone();
            let note_bounds = canvas(move |bounds, _, _| _ = rows.borrow_mut().insert(key, bounds), |_, _, _, _| {});
            div().relative().child(row).child(note_bounds.absolute().top_0().left_0().size_full()).into_any_element()
        })
        .with_jump_button_label(tr("Ir a lo último", "Jump to latest"))
        .with_row_style(StyleRefinement::default().px_2().pb(px(2.)))
        .size_full();
        let send = Button::new("chat-send")
            .primary()
            .icon(AppIcon::Send.icon())
            .tooltip(tr("Enviar (Intro)", "Send (Return)"))
            .disabled(!writable)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send(window, cx)));
        v_flex()
            .flex_1()
            .min_h_0()
            .children(statuses.into_iter().map(|(platform, text, color)| {
                h_flex()
                    .flex_none()
                    .gap_1p5()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(color)
                    .child(super::platform_logo_sized(platform, 12., theme.muted_foreground))
                    .child(div().flex_1().min_w_0().truncate().child(text))
            }))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    // Si el panel es muy bajo, el aviso de chat vacío no se sale por debajo.
                    .overflow_hidden()
                    .debug_selector(|| "chat-messages".into())
                    .child(scroller)
                    .when(empty, |el| {
                        el.child(
                            // Sin `top_0`/`left_0` el bloque absoluto queda en su posición
                            // estática, debajo del scroller: fuera del panel, encima del dock.
                            v_flex()
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full()
                                .debug_selector(|| "chat-empty".into())
                                .items_center()
                                .justify_center()
                                .gap_1()
                                .text_color(theme.muted_foreground)
                                .child(AppIcon::MessageSquare.icon().with_size(px(24.)))
                                .child(div().text_sm().child(tr("Bienvenido al chat", "Welcome to the chat")))
                                .child(
                                    div()
                                        .text_xs()
                                        .child(tr(
                                            "Haz clic en un mensaje para mostrarlo en el directo",
                                            "Click a message to show it on stream",
                                        )),
                                ),
                        )
                    })
                    .child(
                        canvas(
                            move |area, window, cx| {
                                let rows = alert_rows.borrow();
                                let mut top = area.top();
                                let mut pinned = Vec::new();
                                for (key, mut alert) in alerts {
                                    let seen = |row: &Bounds<Pixels>| row.top() >= top - px(1.) && row.bottom() <= area.bottom() + px(1.);
                                    if rows.get(&key).is_some_and(seen) {
                                        continue;
                                    }
                                    let space = size(AvailableSpace::Definite(area.size.width), AvailableSpace::MinContent);
                                    let height = alert.layout_as_root(space, window, cx).height;
                                    alert.prepaint_at(point(area.left(), top), window, cx);
                                    top += height;
                                    pinned.push(alert);
                                }
                                pinned
                            },
                            |_, pinned, window, cx| {
                                for mut alert in pinned {
                                    alert.paint(window, cx);
                                }
                            },
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .p_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .relative()
                    .when_some(self.target_selector(cx), |el, selector| el.child(selector))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_suggestion(-1, cx)))
                            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_suggestion(1, cx)))
                            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                                if let Some(command) = this.selected_suggestion(cx) {
                                    this.complete(command, window, cx);
                                    cx.stop_propagation();
                                }
                            }))
                            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                                if !this.suggestions(cx).is_empty() {
                                    this.suggestions_dismissed = true;
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                            }))
                            .child(Input::new(&self.message).disabled(!writable)),
                    )
                    .child(send)
                    .when_some(self.command_popup(cx), |el, popup| el.child(popup)),
            )
    }

    /// A qué chat va el mensaje: con dos o más, un menú para elegir; con uno,
    /// su logo; si sólo se leen, sus logos y por qué no se puede escribir.
    fn target_selector(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let writable = self.writable(cx);
        let muted = cx.theme().muted_foreground;
        let badge = |platforms: &[Platform], tip: String| {
            div()
                .id("chat-target")
                .flex_none()
                .px_1()
                .child(h_flex().h_full().items_center().gap_0p5().children(platforms.iter().map(|p| super::platform_logo_sized(*p, 14., muted))))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .into_any_element()
        };
        match target_control(&self.shown(cx), &writable) {
            TargetControl::Hidden => return None,
            TargetControl::Fixed(p) => {
                return Some(badge(&[p], trf!("Escribes en el chat de {}", "You're writing in the {} chat", p.label())));
            }
            TargetControl::ReadOnly(platforms) => {
                let names = platforms.iter().map(|p| p.label()).collect::<Vec<_>>().join(", ");
                return Some(badge(
                    &platforms,
                    trf!(
                        "Se lee el chat de {}, pero para escribir conecta tu cuenta en Ajustes → Emisión",
                        "The {} chat is read-only: connect your account in Settings → Stream to write",
                        names
                    ),
                ));
            }
            TargetControl::Menu => {}
        }
        let route = self.targets(cx);
        let logos = h_flex().gap_0p5().children(route.iter().map(|p| super::platform_logo_sized(*p, 14., muted)));
        let weak = cx.entity().downgrade();
        let current = self.target;
        let options: Vec<SendTarget> = std::iter::once(SendTarget::All).chain(writable.into_iter().map(SendTarget::Only)).collect();
        Some(
            Button::new("chat-target")
                .ghost()
                .small()
                .child(logos)
                .tooltip(trf!("Enviar a: {}", "Send to: {}", current.label()))
                .dropdown_menu(move |mut menu, _, _| {
                    for target in options.iter().copied() {
                        let weak = weak.clone();
                        menu = menu.item(PopupMenuItem::new(target.label()).checked(target == current).on_click(move |_, _, cx| {
                            weak.update(cx, |this, cx| {
                                this.target = target;
                                cx.notify();
                            })
                            .ok();
                        }));
                    }
                    menu
                })
                .into_any_element(),
        )
    }

    /// Comandos que encajan con lo escrito (vacío si no se está escribiendo uno).
    fn suggestions(&self, cx: &App) -> Vec<&'static commands::CommandInfo> {
        if self.suggestions_dismissed {
            return Vec::new();
        }
        commands::suggestions(&self.message.read(cx).value())
    }

    fn selected_suggestion(&self, cx: &App) -> Option<&'static commands::CommandInfo> {
        let suggestions = self.suggestions(cx);
        suggestions.get(self.suggestion_ix.min(suggestions.len().saturating_sub(1))).copied()
    }

    fn move_suggestion(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.suggestions(cx).len();
        if count == 0 {
            return;
        }
        let ix = self.suggestion_ix.min(count - 1) as isize + delta;
        self.suggestion_ix = ix.rem_euclid(count as isize) as usize;
        cx.stop_propagation();
        cx.notify();
    }

    /// Escribe «/comando » en el campo, con el cursor al final.
    fn complete(&mut self, command: &commands::CommandInfo, window: &mut Window, cx: &mut Context<Self>) {
        let text = format!("/{} ", command.name);
        let end = text.len() as u32;
        self.message.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.set_cursor_position(Position::new(0, end), window, cx);
        });
        self.suggestion_ix = 0;
        cx.notify();
    }

    /// Intro: si hay sugerencias, completa el comando; si ya está completo y
    /// no necesita argumentos, lo ejecuta.
    fn on_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = self.selected_suggestion(cx) {
            let typed = self.message.read(cx).value().trim().to_lowercase();
            let exact = typed == format!("/{}", command.name);
            if !exact || command.args.starts_with('<') {
                self.complete(command, window, cx);
                return;
            }
        }
        self.send(window, cx);
    }

    /// Lista de comandos sobre el campo de mensaje, o la ayuda del comando que se está escribiendo.
    fn command_popup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let suggestions = self.suggestions(cx);
        let popup = || {
            v_flex()
                .absolute()
                .bottom_full()
                .left_2()
                .right_2()
                .mb_1()
                .p_1()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_lg()
        };
        if suggestions.is_empty() {
            // Ya escrito el comando: recuerda sus argumentos.
            let text = self.message.read(cx).value();
            let name = text.strip_prefix('/')?.split_whitespace().next()?.to_lowercase();
            let command = commands::COMMANDS.iter().find(|c| c.name == name && !c.args.is_empty())?;
            return Some(
                popup()
                    .px_2()
                    .child(
                        h_flex()
                            .gap_1()
                            .text_xs()
                            .child(div().font_semibold().child(format!("/{}", command.name)))
                            .child(div().text_color(theme.muted_foreground).child(command.args)),
                    )
                    .into_any_element(),
            );
        }
        // Ventana de 8 sugerencias que contiene la seleccionada.
        const VISIBLE: usize = 8;
        let selected = self.suggestion_ix.min(suggestions.len() - 1);
        let first = selected.saturating_sub(VISIBLE - 1);
        let rows = suggestions.iter().enumerate().skip(first).take(VISIBLE).map(|(ix, command)| {
            let command: &'static commands::CommandInfo = command;
            v_flex()
                .id(("twitch-command", ix))
                .px_2()
                .py_1()
                .rounded(theme.radius)
                .cursor_pointer()
                .when(ix == selected, |el| el.bg(palette::row_selected()))
                .hover(|s| s.bg(palette::row_hover()))
                .child(
                    h_flex()
                        .gap_1()
                        .text_sm()
                        .child(div().font_semibold().child(format!("/{}", command.name)))
                        .child(div().text_xs().text_color(theme.muted_foreground).child(command.args)),
                )
                .child(div().text_xs().text_color(theme.muted_foreground).child(command.help))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.complete(command, window, cx);
                    this.message.update(cx, |s, cx| s.focus(window, cx));
                }))
        });
        Some(
            popup()
                .children(rows)
                .child(
                    div()
                        .px_2()
                        .pt_1()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tr(
                            "↑↓ elegir · Tab o Intro completar · Esc cerrar",
                            "↑↓ select · Tab or Return complete · Esc close",
                        )),
                )
                .into_any_element(),
        )
    }

    fn info_tab(&self, cx: &mut Context<Self>) -> Div {
        let targets = self.info_platforms(cx);
        let report = self.report_line(cx);
        let t = self.twitch.read(cx);
        let twitch_on = t.user.is_some();
        // Mientras algo se guarda, no se puede volver a pulsar (doble envío).
        let busy = t.channel_busy || others_pending(&self.report);
        let error = self.form_error.clone().or_else(|| t.channel_error.clone().filter(|_| report.is_none()));
        let ready = save_ready(busy, t.channel.is_some(), &targets);
        let notification_url = t.user.as_ref().map(|u| u.edit_stream_info_url());
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let label = |text: &'static str| div().text_xs().font_semibold().text_color(muted).child(text);
        let title_len = self.title.read(cx).value().chars().count();

        let mut languages: Vec<(String, String)> =
            languages().iter().map(|(code, name)| (code.to_string(), name.to_string())).collect();
        if !languages.iter().any(|(code, _)| *code == self.language) {
            languages.push((self.language.clone(), self.language.to_uppercase()));
        }
        let current = languages.iter().find(|(code, _)| *code == self.language).map(|(_, n)| n.clone()).unwrap_or_default();
        let weak = cx.entity().downgrade();
        let selected = self.language.clone();
        let language = Button::new("twitch-language").outline().small().label(current).dropdown_caret(true).dropdown_menu(
            move |mut menu, _, _| {
                for (code, name) in languages.iter().cloned() {
                    let weak = weak.clone();
                    let checked = code == selected;
                    menu = menu.item(PopupMenuItem::new(name).checked(checked).on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| {
                            this.language = code.clone();
                            cx.notify();
                        })
                        .ok();
                    }));
                }
                menu
            },
        );

        let results = self.results.iter().enumerate().map(|(ix, category)| {
            let category = category.clone();
            div()
                .id(("twitch-category", ix))
                .px_2()
                .py_1p5()
                .rounded(theme.radius)
                .text_sm()
                .cursor_pointer()
                .hover(|s| s.bg(palette::row_hover()))
                .child(category.name.clone())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.pick(category.clone(), window, cx)))
        });
        let no_results = !self.searching && self.search_error.is_none() && self.results.is_empty() && self.category_pick.is_none() && {
            !self.category.read(cx).value().trim().is_empty()
        };
        let body = v_flex()
            .gap_4()
            .p_3()
            .child(
                v_flex()
                    .gap_1p5()
                    .child(h_flex().justify_between().child(label(tr("TÍTULO", "TITLE"))).child(
                        div().text_xs().text_color(if title_len > 140 { palette::live() } else { muted }).child(format!("{title_len}/140")),
                    ))
                    .child(Input::new(&self.title).small()),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(label(tr("CATEGORÍA", "CATEGORY")))
                    .child(Input::new(&self.category).small().prefix(lucide("search").small().text_color(muted)))
                    .when(self.searching, |el| el.child(div().text_xs().text_color(muted).child(tr("Buscando…", "Searching…"))))
                    .when(no_results, |el| el.child(div().text_xs().text_color(muted).child(tr("Sin resultados", "No results"))))
                    .when_some(self.search_error.clone().filter(|_| !self.searching), |el, error| {
                        el.child(div().text_xs().text_color(palette::warn()).child(error))
                    })
                    .when(!self.results.is_empty(), |el| {
                        el.child(
                            v_flex()
                                .p_1()
                                .rounded(theme.radius)
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.popover)
                                .children(results),
                        )
                    }),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(label(tr("ETIQUETAS", "TAGS")))
                    .child(Input::new(&self.tags).small())
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr(
                                "Separadas por comas. Hasta 10, sólo letras y números (máx. 25 caracteres).",
                                "Comma-separated. Up to 10, letters and numbers only (max. 25 characters).",
                            )),
                    ),
            )
            .when(twitch_on, |el| el.child(v_flex().gap_1p5().child(label(tr("IDIOMA", "LANGUAGE"))).child(h_flex().child(language))))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(label(tr("APLICAR EN", "APPLY TO")))
                    .when(targets.is_empty(), |el| {
                        let hint = if !twitch_on && !self.kick.read(cx).connected(cx) && self.youtube.read(cx).channel.is_some() {
                            tr("YouTube necesita un directo activo para actualizar el título.", "YouTube needs an active broadcast to update the title.")
                        } else {
                            self.category_connection_hint(cx)
                        };
                        el.when(self.search_error.as_deref() != Some(hint), |el| {
                            el.child(div().text_xs().text_color(palette::warn()).child(hint))
                        })
                        .child(h_flex().child(
                            Button::new("stream-info-settings")
                                .small()
                                .outline()
                                .label(tr("Ajustes de emisión", "Stream settings"))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.main.update(cx, |m, cx| super::settings::open_tab(m, 0, window, cx));
                                })),
                        ))
                    })
                    .child(h_flex().flex_wrap().gap_x_4().gap_y_1().children(targets.iter().map(|(platform, on)| {
                        let platform = *platform;
                        Switch::new(SharedString::from(format!("info-apply-{}", platform.label())))
                            .small()
                            .label(platform.label())
                            .checked(*on)
                            .on_change(cx.listener(move |this, on: &bool, _, cx| {
                                this.apply.retain(|(p, _)| *p != platform);
                                this.apply.push((platform, *on));
                                cx.notify();
                            }))
                    })))
                    .when(targets.iter().any(|(p, on)| *p == Platform::YouTube && *on), |el| {
                        el.child(div().text_xs().text_color(muted).child(tr(
                            "En YouTube sólo se cambia el título: su API no deja elegir el juego.",
                            "On YouTube only the title changes: its API doesn't let apps set the game.",
                        )))
                    }),
            )
            .when_some(report, |el, report| el.child(div().text_xs().text_color(muted).child(report)))
            .when_some(notification_url, |el, url| {
                el.child(
                    v_flex()
                        .gap_1p5()
                        .child(label(tr("NOTIFICACIÓN DE DIRECTO", "GO LIVE NOTIFICATION")))
                        .child(div().text_xs().text_color(muted).child(tr(
                            "Twitch no deja cambiarla desde aplicaciones externas: se edita en su panel, junto al resto de la información.",
                            "Twitch doesn't let external apps change it: edit it in its dashboard, along with the rest of the info.",
                        )))
                        .child(
                            h_flex().child(
                                Button::new("twitch-notification")
                                    .outline()
                                    .small()
                                    .icon(lucide("external-link"))
                                    .label(tr("Editar en Twitch", "Edit on Twitch"))
                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                            ),
                        ),
                )
            })
            .when_some(error, |el, error| {
                el.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded(theme.radius)
                        .bg(palette::live().opacity(0.12))
                        .text_color(palette::live())
                        .text_xs()
                        .child(error),
                )
            });
        v_flex()
            .flex_1()
            .min_h_0()
            .child(div().flex_1().min_h_0().child(v_flex().size_full().overflow_y_scrollbar().child(body)))
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .p_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .when(twitch_on, |el| {
                        el.child(
                            Button::new("twitch-reload")
                                .ghost()
                                .small()
                                .icon(lucide("refresh-cw"))
                                .tooltip(tr("Volver a cargar desde Twitch", "Reload from Twitch"))
                                .disabled(busy)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.twitch.update(cx, |t, cx| t.load_channel(cx));
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("twitch-save")
                            .primary()
                            .small()
                            .label(tr("Actualizar", "Update"))
                            .loading(busy)
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))),
                    ),
            )
    }
}

impl Render for LivePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        self.sync_placeholders(window, cx);
        let theme = cx.theme().clone();
        let (twitch_on, youtube_on) = (self.twitch.read(cx).user.is_some(), self.youtube.read(cx).channel.is_some());
        let dot = |ok: bool, expired: bool| if expired { palette::warn() } else if ok { palette::ok() } else { theme.muted_foreground };
        let t = self.twitch.read(cx);
        let twitch_dot = dot(t.chat_status == ChatStatus::Connected, t.expired);
        let y = self.youtube.read(cx);
        let youtube_dot = dot(y.is_live(), y.expired);
        let platform = |platform: Platform, color: Hsla| {
            h_flex()
                .gap_1()
                .child(super::platform_logo_sized(platform, 16., theme.muted_foreground))
                .child(div().size(px(6.)).rounded_full().bg(color))
        };
        let header = h_flex()
            .flex_none()
            .h(px(36.))
            .pl_3()
            .pr_1()
            .gap_3()
            .border_b_1()
            .border_color(theme.border)
            .child(div().flex_1().min_w_0().text_sm().font_semibold().child("Chat"))
            .when(twitch_on, |el| el.child(platform(Platform::Twitch, twitch_dot)))
            .when(youtube_on, |el| el.child(platform(Platform::YouTube, youtube_dot)))
            .child(
                Button::new("chat-panel-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(tr("Ocultar el panel", "Hide the panel"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx))),
            );
        // Sin ninguna cuenta conectada sólo queda el chat.
        let info_on = self.has_info_tab(cx);
        if !info_on {
            self.tab = 0;
        }
        if self.tab == 1 {
            self.prefill_without_twitch(window, cx);
        }
        let labels = if info_on { vec!["Chat", tr("Información del stream", "Stream info")] } else { vec!["Chat"] };
        let tabs = TabBar::new("chat-panel-tabs")
            .underline()
            .small()
            .px_2()
            .selected_index(self.tab)
            .children(labels.iter().map(|label| Tab::new().label(*label)))
            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                this.tab = *ix;
                cx.notify();
            }));
        let body = if self.tab == 0 { self.chat_tab(cx) } else { self.info_tab(cx) };
        v_flex()
            .w(px(PANEL_WIDTH))
            .flex_none()
            .h_full()
            .min_h_0()
            .bg(palette::panel())
            .border_l_1()
            .border_color(cx.theme().border)
            .child(header)
            .child(div().flex_none().child(tabs))
            .child(body)
    }
}

#[cfg(test)]
impl LivePanel {
    pub fn set_tab(&mut self, tab: usize, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` también exporta un `test`: el atributo que genera `gpui_kit::test` debe ser el de Rust.
    use crate::config::{Config, SourceKind, TwitchAccount, YouTubeAccount};
    use crate::ui::chat::Line;
    use crate::ui::main_view::Shell;
    use crate::ui::settings;
    use core::prelude::v1::test;
    use gpui_kit::component::WindowExt as _;

    fn frame(window: &mut Window, cx: &mut App) {
        window.refresh();
        let _ = window.draw(cx);
    }

    fn config_with_accounts() -> Config {
        let dir = std::env::temp_dir().join(format!("midulive-chat-test-{}", std::process::id()));
        crate::config::use_test_dir(dir);
        let mut config = Config::default();
        config.audio.mic_enabled = false;
        config.audio.system_enabled = false;
        config.ui.twitch_panel = true;
        config.twitch = Some(TwitchAccount {
            user_id: "1".into(),
            login: "midudev".into(),
            display_name: "midudev".into(),
            access_token: "a".into(),
            refresh_token: "r".into(),
        });
        config.youtube = Some(YouTubeAccount {
            channel_id: "UC1".into(),
            title: "midudev".into(),
            access_token: "a".into(),
            refresh_token: "r".into(),
        });
        config
    }

    /// Emitiendo a Kick sin su canal en Ajustes no se lee su chat: el chat lo
    /// dice (una vez) y dónde ponerlo, en vez de quedarse callado.
    #[gpui_kit::test]
    fn kick_without_a_channel_says_where_to_set_it(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let mut config = config_with_accounts();
        config.kick = None;
        config.kick_channel = String::new();
        for dest in &mut config.destinations {
            dest.enabled = dest.platform == Platform::Kick;
        }
        assert!(config.destinations.iter().any(|d| d.enabled), "hay un destino de Kick");
        let (handle, shell) = cx
            .update(|cx| gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
            .expect("open window");
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        let main = shell.read_with(cx, |s, _| s.main().clone());
        let chat = main.read_with(cx, |m, _| m.chat.clone());
        let hint = |cx: &mut TestAppContext| -> Vec<String> {
            chat.read_with(cx, |c, _| {
                c.lines().iter().filter_map(|l| match &l.line {
                    Line::Notice(n) if n.contains("canal de Kick") => Some(n.clone()),
                    _ => None,
                }).collect()
            })
        };
        main.update(cx, |m, cx| {
            m.sync_chats(cx);
            m.sync_chats(cx);
        });
        let text = hint(cx);
        assert_eq!(text.len(), 1, "un solo aviso: {text:?}");
        assert!(text[0].contains("Ajustes") && text[0].contains("Emisión") && text[0].contains("Canal"), "{text:?}");
        // Con el canal puesto no se repite; si se vuelve a borrar, se avisa otra vez.
        main.update(cx, |m, cx| {
            m.config.kick_channel = "brako".into();
            m.sync_chats(cx);
        });
        assert_eq!(hint(cx).len(), 1, "con canal no hace falta otro aviso");
        main.update(cx, |m, cx| {
            m.config.kick_channel = String::new();
            m.sync_chats(cx);
        });
        assert_eq!(hint(cx).len(), 2, "sin canal otra vez, vuelve a decirlo");
        main.update(cx, |m, _| m.engine.shutdown());
    }

    /// Un error de YouTube (cuota agotada, directo no encontrado…) se avisa
    /// aunque su chat aún no se muestre: sin directo no hay pestaña.
    /// Un comando sin ningún chat donde escribir da un solo error, no dos.
    #[gpui_kit::test]
    fn a_command_without_chats_shows_one_error(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let mut config = config_with_accounts();
        config.twitch = None;
        config.youtube = None;
        config.kick = None;
        // Leyendo un canal de Kick el panel se ve, pero no se puede escribir.
        config.kick_channel = "brako".into();
        config.ui.twitch_panel = true;
        let (handle, shell) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| Shell::new(config, window, cx))
                })
            })
            .expect("open window");
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        let (main, panel) = shell.read_with(cx, |s, _| (s.main().clone(), s.chat_panel().cloned()));
        let panel = panel.expect("panel");
        cx.update_window(handle, |_, window, cx| {
            panel.update(cx, |p, cx| {
                p.message.update(cx, |s, cx| s.set_value("/slow 10", window, cx));
                p.send(window, cx);
            });
        })
        .unwrap();
        let errors: Vec<String> = main.read_with(cx, |m, cx| {
            m.chat.read(cx).lines().iter().filter_map(|l| match &l.line {
                Line::Error(e) => Some(e.clone()),
                _ => None,
            }).collect()
        });
        assert_eq!(errors.len(), 1, "{errors:?}");
        main.update(cx, |m, _| m.engine.shutdown());
    }

    #[gpui_kit::test]
    fn a_youtube_error_is_shown_without_its_chat(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let config = config_with_accounts();
        let (handle, shell) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| Shell::new(config, window, cx))
                })
            })
            .expect("open window");
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        let (main, panel) = shell.read_with(cx, |s, _| (s.main().clone(), s.chat_panel().cloned()));
        let panel = panel.expect("panel");
        let youtube = panel.read_with(cx, |p, _| p.youtube.clone());
        youtube.update(cx, |y, cx| {
            y.fake_session(cx);
            y.status = YtStatus::Error("Cuota de YouTube agotada".into());
        });
        let statuses = panel.read_with(cx, |p, cx| p.chat_statuses(cx));
        assert!(
            statuses.iter().any(|(platform, text, _)| *platform == Platform::YouTube && text.contains("Cuota")),
            "{statuses:?}"
        );
        main.update(cx, |m, _| m.engine.shutdown());
    }

    /// El panel está cacheado: los frames del preview (30-60 por segundo) no lo
    /// reconstruyen, pero un mensaje nuevo sí se ve.
    #[gpui_kit::test]
    fn chat_panel_is_rebuilt_only_when_it_changes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let config = config_with_accounts();
        let (handle, shell) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| Shell::new(config, window, cx))
                })
            })
            .expect("open window");
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                let _ = window.draw(cx);
            })
            .unwrap()
        };
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        draw(cx);
        let (main, panel) = shell.read_with(cx, |s, _| (s.main().clone(), s.chat_panel().cloned()));
        let panel = panel.expect("el panel se muestra con una cuenta conectada");
        let chat = main.read_with(cx, |m, _| m.chat.clone());
        let renders = |cx: &mut TestAppContext| panel.read_with(cx, |p, _| p.renders);
        let start = renders(cx);
        for _ in 0..3 {
            shell.update(cx, |s, cx| s.notify_preview(cx));
            draw(cx);
        }
        assert_eq!(renders(cx), start, "los frames del preview no reconstruyen el chat");
        chat.update(cx, |c, cx| c.push(chat::Line::Notice("Hola desde el test".into()), cx));
        draw(cx);
        assert_eq!(renders(cx), start + 1, "un mensaje nuevo repinta el chat");
        main.update(cx, |m, _| m.engine.shutdown());
    }

    #[gpui_kit::test]
    #[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
    fn empty_chat_notice_stays_inside_the_panel(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let config = config_with_accounts();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(1320.), px(860.)),
            })),
            ..WindowOptions::default()
        };
        let (handle, shell) = cx
            .update(|cx| gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
            .expect("open window");
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        let main = shell.read_with(cx, |s, _| s.main().clone());
        let mut cx = VisualTestContext::from_window(handle, cx);
        let area = cx.debug_bounds("chat-messages").expect("zona de mensajes del chat");
        let notice = cx.debug_bounds("chat-empty").expect("aviso de chat vacío");
        // Antes quedaba justo debajo de la zona de mensajes, pintado encima del dock.
        assert_eq!(notice, area, "el aviso ocupa la zona de mensajes: {notice:?} vs {area:?}");
        main.update(&mut cx, |m, _| m.engine.shutdown());
    }

    #[gpui_kit::test]
    fn clicking_anywhere_on_a_message_toggles_it_on_stream(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let config = config_with_accounts();
        let (handle, shell) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| Shell::new(config, window, cx))
                })
            })
            .expect("open window");
        let main = shell.read_with(cx, |s, _| s.main().clone());
        let (twitch, chat) = main.read_with(cx, |m, _| (m.twitch.clone(), m.chat.clone()));
        twitch.update(cx, |t, cx| t.fake_session(cx));
        let key = chat.read_with(cx, |c, _| c.lines()[1].key);
        chat.update(cx, |c, cx| c.toggle_on_stream(key, cx));
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        let mut cx = VisualTestContext::from_window(handle, cx);
        let line = cx.debug_bounds("chat-line-on-stream").expect("línea en el directo");
        let icon = cx.debug_bounds("chat-on-stream-icon").expect("icono de la línea");
        assert_eq!(icon.size.height, line.size.height, "la caja del icono ocupa la altura de la línea");
        assert!(icon.right() <= line.right() && icon.top() >= line.top(), "{icon:?} dentro de {line:?}");
        // Sobre el logo, el texto o el icono: cada clic lo quita o lo vuelve a poner.
        let y = line.center().y;
        for (x, shown) in [(line.left() + px(6.), false), (line.center().x, true), (icon.center().x, false)] {
            cx.simulate_click(point(x, y), Modifiers::default());
            assert_eq!(chat.read_with(&cx, |c, _| c.on_stream == Some(key)), shown, "clic en x = {x:?}");
        }
        // Un enlace se abre sin poner el mensaje en el directo, y no se sale de la fila.
        chat.update(&mut cx, |c, cx| {
            let chat::Line::Message(message) = &c.lines()[1].line else { unreachable!() };
            let mut message = message.clone();
            message.text = format!("mira esto tan largo que se parte en varias líneas https://midu.dev/{} y fin", "a".repeat(120));
            c.push(chat::Line::Message(message), cx);
        });
        cx.run_until_parked();
        let link = cx.debug_bounds("chat-link").expect("enlace del mensaje");
        assert!(link.left() >= line.left() && link.right() <= line.right(), "{link:?} dentro de {line:?}");
        assert!(link.size.height > px(30.), "un enlace largo se parte: {link:?}");
        cx.simulate_click(link.center(), Modifiers::default());
        assert!(cx.opened_url().is_some_and(|url| url.starts_with("https://midu.dev/aaa")));
        assert!(chat.read_with(&cx, |c, _| c.on_stream.is_none()));
        main.update(&mut cx, |m, _| m.engine.shutdown());
    }

    /// Las suscripciones de Twitch salen de una en una en las fuentes «Alertas de
    /// Twitch», marcadas en el preview; sin esa fuente no se encolan.
    #[gpui_kit::test]
    #[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
    fn twitch_subscriptions_show_one_alert_at_a_time(cx: &mut TestAppContext) {
        use crate::config::{TwitchAlertEvent, TwitchAlertStyle};
        use crate::twitch::chat::{ChatEvent, ChatMessage, NoticeKind};
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let config = config_with_accounts();
        let (handle, shell) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| Shell::new(config, window, cx))
                })
            })
            .expect("open window");
        let main = shell.read_with(cx, |s, _| s.main().clone());
        let (twitch, chat) = main.read_with(cx, |m, _| (m.twitch.clone(), m.chat.clone()));
        twitch.update(cx, |t, cx| t.fake_session(cx));
        let notice = |cx: &mut TestAppContext, login: &str, kind: NoticeKind, text: &str| {
            let message = ChatMessage {
                id: format!("{login}-{text}"),
                login: login.into(),
                display_name: login.into(),
                color: None,
                text: "¡gracias!".into(),
                action: false,
                badges: Vec::new(),
                emotes: Vec::new(),
                notice: Some((kind, text.into())),
            };
            twitch.update(cx, |t, cx| t.on_chat_event(ChatEvent::Message(message), cx));
        };
        let shown = |cx: &mut TestAppContext| chat.read_with(cx, |c, _| c.shown_twitch_alert());
        let sub = NoticeKind::Subscription { renewal: false };

        notice(cx, "ana", sub, "Suscripción");
        assert!(shown(cx).is_none(), "sin la fuente no hay alertas");

        main.update(cx, |m, cx| m.add_source("Alertas".into(), SourceKind::TwitchAlerts(TwitchAlertStyle::default()), cx));
        notice(cx, "ana", sub, "Suscripción");
        let alert = shown(cx).expect("alerta");
        assert_eq!((alert.name.as_str(), alert.title.as_str(), alert.event), ("ana", "Suscripción", TwitchAlertEvent::Subscription));
        assert_eq!(alert.text, "¡gracias!");
        assert!(!alert.test);
        // Las suscripciones de un regalo múltiple no avisan una a una; la renovación espera.
        notice(cx, "luis", NoticeKind::Gift { bundled: true }, "Regala una suscripción a Ana");
        notice(cx, "eva", NoticeKind::Subscription { renewal: true }, "Suscripción · 3 meses");
        notice(cx, "raider", NoticeKind::Raid, "Raid con 10 espectadores");
        assert_eq!(chat.read_with(cx, |c, _| c.queued_twitch_alerts()), 1);
        assert_eq!(shown(cx).unwrap().name, "ana");

        let duration = Duration::from_secs(TwitchAlertStyle::default().duration_secs.into());
        cx.executor().advance_clock(duration + Duration::from_millis(100));
        cx.run_until_parked();
        assert_eq!(shown(cx).map(|a| (a.name, a.event)), Some(("eva".into(), TwitchAlertEvent::Resubscription)));
        cx.executor().advance_clock(duration + Duration::from_millis(100));
        cx.run_until_parked();
        assert!(shown(cx).is_none(), "sin más en la cola, se quita");

        // La prueba se ve enseguida y no se emite.
        chat.update(cx, |c, cx| c.test_twitch_alert(cx));
        assert!(shown(cx).expect("prueba").test);

        // En el preview, la fuente va marcada como «Sólo Twitch».
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        let mut cx = VisualTestContext::from_window(handle, cx);
        assert!(cx.debug_bounds("twitch-only").is_some());
        main.update(&mut cx, |m, _| m.engine.shutdown());
    }

    #[test]
    fn saving_waits_for_twitch_only_when_twitch_is_checked() {
        use Platform::*;
        // Twitch conectado pero sin cargar (sesión caducada, sin red…): Kick sí se puede guardar.
        assert!(save_ready(false, false, &[(Twitch, false), (Kick, true)]));
        assert!(!save_ready(false, false, &[(Twitch, true), (Kick, true)]));
        assert!(save_ready(false, true, &[(Twitch, true)]));
        assert!(!save_ready(true, true, &[(Twitch, true)]), "mientras guarda, no");
        assert!(!save_ready(false, false, &[(Twitch, false), (Kick, false)]), "nada marcado");
        let saving = [(Twitch, SaveState::Done), (Kick, SaveState::Pending)];
        assert!(others_pending(&saving), "Kick aún guardando: no se puede volver a pulsar");
        assert!(!others_pending(&[(Twitch, SaveState::Pending), (Kick, SaveState::Done)]), "lo de Twitch lo dice channel_busy");
    }

    #[test]
    fn info_targets_follow_accounts_and_destinations() {
        use Platform::*;
        assert_eq!(info_targets(&[Twitch, Kick], &[Twitch, Kick], false), vec![(Twitch, true), (Kick, true)]);
        assert_eq!(info_targets(&[Twitch, Kick, YouTube], &[Kick], true), vec![(Twitch, false), (Kick, true), (YouTube, false)]);
        assert_eq!(info_targets(&[Twitch, YouTube], &[], false), vec![(Twitch, true)], "YouTube sin directo no sale");
        assert_eq!(info_targets(&[YouTube, Kick], &[], true), vec![(Kick, true), (YouTube, true)], "orden fijo");
    }

    #[gpui_kit::test]
    fn category_search_without_a_client_stops_and_explains_how_to_reconnect(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let mut config = config_with_accounts();
        config.youtube = None;
        let (handle, shell) = cx
            .update(|cx| gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
            .unwrap();
        let (main, panel) = shell.read_with(cx, |s, _| (s.main().clone(), s.chat_panel().cloned().unwrap()));
        cx.update_window(handle, |_, window, cx| {
            panel.update(cx, |p, cx| {
                p.set_tab(1, cx);
                assert!(p.info_platforms(cx).is_empty());
                p.category.update(cx, |s, cx| s.set_value("Fortnite", window, cx));
                p.category_changed(window, cx);
            });
            frame(window, cx);
        }).unwrap();
        let mut cx = VisualTestContext::from_window(handle, cx);
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(400));
        cx.run_until_parked();
        panel.read_with(&cx, |p, cx| {
            assert!(!p.searching, "sin cliente se quedó buscando");
            assert!(p.search_error.as_deref().is_some_and(|e| e.contains("Twitch")));
            assert_eq!(p.category.read(cx).value().as_ref(), "Fortnite");
        });
        main.update(&mut cx, |m, _| m.engine.shutdown());
    }

    #[gpui_kit::test]
    fn stream_info_tab_shows_with_only_kick_connected(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let mut config = config_with_accounts();
        config.twitch = None;
        config.youtube = None;
        config.kick = Some(crate::config::KickAccount {
            slug: "brako".into(),
            broadcaster_user_id: 1,
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_at: 0,
        });
        let (handle, shell) = cx
            .update(|cx| gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
            .expect("open window");
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        let panel = shell.read_with(cx, |s, _| s.chat_panel().cloned()).expect("panel");
        panel.read_with(cx, |p, cx| {
            assert!(p.has_info_tab(cx), "con Kick conectado hay pestaña de información");
            assert_eq!(p.info_platforms(cx), vec![(Platform::Kick, true)]);
        });
        let main = shell.read_with(cx, |s, _| s.main().clone());
        main.update(cx, |m, _| m.engine.shutdown());
    }

    /// Abre la ventana con Twitch conectado y la fuente «Alertas de Twitch» (con `follows`).
    fn follow_setup(cx: &mut TestAppContext, follows: bool) -> (Entity<MainView>, Entity<Twitch>, Entity<Chat>) {
        use crate::config::TwitchAlertStyle;
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let config = config_with_accounts();
        let (_, shell) = cx
            .update(|cx| gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
            .expect("open window");
        let main = shell.read_with(cx, |s, _| s.main().clone());
        let (twitch, chat) = main.read_with(cx, |m, _| (m.twitch.clone(), m.chat.clone()));
        twitch.update(cx, |t, cx| t.fake_session(cx));
        let style = TwitchAlertStyle { follows, ..Default::default() };
        main.update(cx, |m, cx| m.add_source("Alertas".into(), SourceKind::TwitchAlerts(style), cx));
        (main, twitch, chat)
    }

    fn follow(login: &str, name: &str) -> crate::twitch::eventsub::EventSubStatus {
        crate::twitch::eventsub::EventSubStatus::Follow { login: login.into(), name: name.into() }
    }

    fn notices(chat: &Entity<Chat>, cx: &mut TestAppContext, needle: &str) -> usize {
        chat.read_with(cx, |c, _| c.lines().iter().filter(|l| matches!(&l.line, Line::Notice(n) if n.contains(needle))).count())
    }

    #[gpui_kit::test]
    fn a_follow_shows_an_alert_and_a_chat_line_once(cx: &mut TestAppContext) {
        use crate::config::TwitchAlertEvent;
        let (main, twitch, chat) = follow_setup(cx, true);
        twitch.update(cx, |t, cx| {
            t.on_eventsub(follow("ana", "Ana"), cx);
            // Dejar de seguir y volver a seguir no repite la alerta.
            t.on_eventsub(follow("ana", "Ana"), cx);
        });
        assert_eq!(notices(&chat, cx, "Ana"), 1);
        let alert = chat.read_with(cx, |c, _| c.shown_twitch_alert()).expect("alerta");
        assert_eq!((alert.name.as_str(), alert.event), ("Ana", TwitchAlertEvent::Follow));
        assert_eq!(alert.title, "¡Nuevo seguidor!");
        assert_eq!(chat.read_with(cx, |c, _| c.queued_twitch_alerts()), 0);
        main.update(cx, |m, _| m.engine.shutdown());
    }

    #[gpui_kit::test]
    fn follows_off_in_the_source_shows_no_alert(cx: &mut TestAppContext) {
        let (main, twitch, chat) = follow_setup(cx, false);
        twitch.update(cx, |t, cx| t.on_eventsub(follow("ana", "Ana"), cx));
        assert_eq!(notices(&chat, cx, "Ana"), 1, "en el chat sí");
        assert!(chat.read_with(cx, |c, _| c.shown_twitch_alert()).is_none());
        main.update(cx, |m, _| m.engine.shutdown());
    }

    #[gpui_kit::test]
    fn an_old_twitch_login_asks_to_reconnect_for_follows(cx: &mut TestAppContext) {
        use crate::twitch::eventsub::EventSubStatus;
        let (main, twitch, chat) = follow_setup(cx, true);
        twitch.update(cx, |t, cx| {
            t.on_eventsub(EventSubStatus::MissingScope, cx);
            t.on_eventsub(EventSubStatus::MissingScope, cx);
        });
        assert_eq!(notices(&chat, cx, "seguidores"), 1);
        assert!(twitch.read_with(cx, |t, _| t.user.is_some() && !t.expired), "el chat de Twitch sigue");
        main.update(cx, |m, _| m.engine.shutdown());
    }

    #[gpui_kit::test]
    fn an_expired_twitch_session_stops_eventsub_and_says_so(cx: &mut TestAppContext) {
        use crate::twitch::eventsub::EventSubStatus;
        let (main, twitch, _chat) = follow_setup(cx, true);
        twitch.update(cx, |t, cx| t.on_eventsub(EventSubStatus::Expired, cx));
        assert!(twitch.read_with(cx, |t, _| t.expired), "se marca caducada para volver a conectar");
        main.update(cx, |m, _| m.engine.shutdown());
    }

    /// El aviso del moderador se fija cuando su línea deja de verse; se quita con un clic o solo.
    #[gpui_kit::test]
    #[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
    fn moderator_alerts_are_pinned_once_out_of_view(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let config = config_with_accounts();
        let (handle, shell) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| Shell::new(config, window, cx))
                })
            })
            .expect("open window");
        let main = shell.read_with(cx, |s, _| s.main().clone());
        let (twitch, chat) = main.read_with(cx, |m, _| (m.twitch.clone(), m.chat.clone()));
        twitch.update(cx, |t, cx| t.fake_session(cx));
        main.update(cx, |m, cx| m.sync_chats(cx));
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        let mut cx = VisualTestContext::from_window(handle, cx);
        let alert = |cx: &mut VisualTestContext| {
            chat.update(cx, |c, cx| {
                let Line::Message(message) = &c.lines()[0].line else { unreachable!() };
                let message = chat::Message {
                    name: "pheralb".into(),
                    text: "@midudev no se te oye".into(),
                    badges: vec![chat::Badge::Twitch(("moderator".into(), "1".into()))],
                    ..message.clone()
                };
                c.push(Line::Message(message), cx);
            });
            cx.run_until_parked();
        };
        let fill = |cx: &mut VisualTestContext| {
            chat.update(cx, |c, cx| c.push_batch((0..80).map(|i| Line::Notice(format!("línea {i}"))), cx));
            cx.run_until_parked();
        };
        alert(&mut cx);
        assert!(cx.debug_bounds("chat-alert").is_none(), "con la línea a la vista no se fija");
        fill(&mut cx);
        let area = cx.debug_bounds("chat-messages").unwrap();
        let pinned = cx.debug_bounds("chat-alert").expect("aviso fijado");
        assert!(pinned.top() >= area.top() && pinned.bottom() < area.center().y, "{pinned:?} arriba de {area:?}");
        cx.simulate_click(pinned.center(), Modifiers::default());
        assert!(cx.debug_bounds("chat-alert").is_none(), "un clic lo descarta");

        alert(&mut cx);
        fill(&mut cx);
        assert!(cx.debug_bounds("chat-alert").is_some());
        cx.executor().advance_clock(chat::ALERT_TIME + Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-alert").is_none(), "se quita solo");
        main.update(&mut cx, |m, _| m.engine.shutdown());
    }

    #[gpui_kit::test]
    #[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
    fn zooms_the_chat_and_hides_the_message_from_the_preview(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            crate::ui::bind_keys(cx, &Default::default());
        });
        let config = config_with_accounts();
        let (handle, shell) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| Shell::new(config, window, cx))
                })
            })
            .expect("open window");
        let main = shell.read_with(cx, |s, _| s.main().clone());
        let (twitch, chat) = main.read_with(cx, |m, _| (m.twitch.clone(), m.chat.clone()));
        twitch.update(cx, |t, cx| t.fake_session(cx));
        let key = chat.read_with(cx, |c, _| c.lines()[1].key);
        chat.update(cx, |c, cx| c.toggle_on_stream(key, cx));
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        let mut cx = VisualTestContext::from_window(handle, cx);
        let height = |cx: &mut VisualTestContext| cx.debug_bounds("chat-line-on-stream").unwrap().size.height;
        let normal = height(&mut cx);
        // Los atajos van con ⌘ en macOS y con Ctrl en Linux («secondary»).
        let m = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        cx.simulate_keystrokes(&format!("{m}-+ {m}-= {m}-+"));
        assert!(height(&mut cx) > normal, "⌘+ agranda la letra");
        cx.simulate_keystrokes(&format!("{m}-- {m}-- {m}--"));
        assert_eq!(height(&mut cx), normal, "⌘- la reduce");

        // La X de la tarjeta, cuando el motor ya la ha colocado en el lienzo.
        let start = std::time::Instant::now();
        let button = loop {
            cx.update(|window, cx| frame(window, cx));
            if let Some(bounds) = cx.debug_bounds("hide-chat") {
                break bounds;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "no aparece la X sobre el mensaje");
            std::thread::sleep(Duration::from_millis(20));
        };
        cx.simulate_click(button.center(), Modifiers::default());
        assert!(main.read_with(&cx, |m, _| m.chat_highlight.is_none() && m.selected.is_none()));
        assert!(cx.debug_bounds("hide-chat").is_none());
        main.update(&mut cx, |m, _| m.engine.shutdown());
    }

    #[gpui_kit::test]
    fn combined_chat_info_on_stream_and_settings(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let config = config_with_accounts();
        let (handle, shell) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| Shell::new(config, window, cx))
                })
            })
            .expect("open window");
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        let (main, panel) = shell.read_with(cx, |s, _| (s.main().clone(), s.chat_panel().cloned()));
        let panel = panel.expect("el panel se muestra con una cuenta conectada");
        let (twitch, youtube, chat) = main.read_with(cx, |m, _| (m.twitch.clone(), m.youtube.clone(), m.chat.clone()));
        // Sin Client ID (tests) las sesiones guardadas quedan caducadas, sin red.
        assert!(twitch.read_with(cx, |t, _| t.expired && t.user.is_some()));
        assert!(youtube.read_with(cx, |y, _| y.expired && y.channel.is_some()));

        twitch.update(cx, |t, cx| t.fake_session(cx));
        youtube.update(cx, |y, cx| y.fake_session(cx));
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        chat.read_with(cx, |c, _| {
            assert_eq!(c.lines().len(), 6, "4 líneas de Twitch y 2 de YouTube en el mismo chat");
            // El mensaje del usuario baneado queda marcado como eliminado.
            assert!(c.lines()[2].deleted);
            // Las fuentes «Chat» reciben los mensajes de ambos, sin los eliminados ni los avisos.
            let deleted = c.lines()[2].key;
            let feed = main.read_with(cx, |m, _| m.engine.chat_messages());
            assert!([Platform::Twitch, Platform::YouTube].iter().all(|p| feed.iter().any(|m| m.platform == *p)));
            assert!(feed.iter().all(|m| m.content.key != deleted) && feed.is_sorted_by_key(|m| m.content.key));
        });
        // Los dos conectados: aparece el selector de destino.
        assert_eq!(panel.read_with(cx, |p, cx| p.writable(cx)), vec![Platform::Twitch, Platform::YouTube]);

        // Mostrar un mensaje en el directo añade la fuente «Chat individual» a la escena.
        let key = chat.read_with(cx, |c, _| c.lines()[1].key);
        chat.update(cx, |c, cx| c.toggle_on_stream(key, cx));
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        main.read_with(cx, |m, _| {
            let sources = &m.config.active_scene().sources;
            assert_eq!(sources.iter().filter(|s| matches!(s.kind, SourceKind::Chat(_))).count(), 1);
            assert_eq!(m.chat_highlight.as_ref().map(|h| h.name.as_str()), Some("viewer"));
        });
        // Otro mensaje lo sustituye sin duplicar la fuente; repetir lo quita.
        let other = chat.read_with(cx, |c, _| c.lines()[4].key);
        chat.update(cx, |c, cx| c.toggle_on_stream(other, cx));
        chat.update(cx, |c, cx| c.toggle_on_stream(other, cx));
        main.read_with(cx, |m, _| {
            assert_eq!(m.config.active_scene().sources.iter().filter(|s| matches!(s.kind, SourceKind::Chat(_))).count(), 1);
            assert!(m.chat_highlight.is_none());
        });
        // Un Super Chat sale en el directo con su importe y su color.
        let paid = chat.read_with(cx, |c, _| c.lines()[5].key);
        chat.update(cx, |c, cx| c.toggle_on_stream(paid, cx));
        main.read_with(cx, |m, _| {
            let shown = m.chat_highlight.as_ref().unwrap();
            assert_eq!((shown.name.as_str(), shown.background), ("Pedro · 5,00 €", Some(0x1DE9B6)));
        });
        // Con mucho chat la línea sale del historial, pero sigue en el directo
        // y moderar a su autor la quita.
        chat.update(cx, |c, cx| c.toggle_on_stream(key, cx));
        chat.update(cx, |c, cx| {
            for i in 0..600 {
                c.push(super::chat::Line::Notice(format!("línea {i}")), cx);
            }
        });
        assert!(chat.read_with(cx, |c, _| c.lines().iter().all(|l| l.key != key)));
        assert!(main.read_with(cx, |m, _| m.chat_highlight.is_some()));
        chat.update(cx, |c, cx| c.mark_deleted(|m| m.author == "viewer", cx));
        assert!(chat.read_with(cx, |c, _| c.on_stream.is_none()));
        assert!(main.read_with(cx, |m, _| m.chat_highlight.is_none()));
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();

        // El formulario se rellena con la información del canal de Twitch.
        panel.read_with(cx, |p, cx| {
            assert_eq!(p.title.read(cx).value().as_ref(), "Programando Midulive");
            assert_eq!(p.tags.read(cx).value().as_ref(), "Español, programacion");
            assert_eq!(p.category_pick.as_ref().map(|c| c.id.as_str()), Some("1469308723"));
        });
        panel.update(cx, |p, cx| p.set_tab(1, cx));
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        let info = panel.read_with(cx, |p, cx| p.form_info(cx)).unwrap();
        assert_eq!(info.tags, ["Español", "programacion"]);

        // Ajustes → Emisión con las dos cuentas vinculadas.
        cx.update_window(handle, |_, window, cx| {
            main.update(cx, |m, cx| settings::open_tab(m, 0, window, cx));
            frame(window, cx);
            assert!(window.has_active_dialog(cx));
            window.close_dialog(cx);
        })
        .unwrap();

        // Autocompletado de comandos: «/ba» sugiere /ban; Tab/Intro lo completa.
        panel.update(cx, |p, cx| p.set_tab(0, cx));
        cx.update_window(handle, |_, window, cx| {
            panel.update(cx, |p, cx| {
                p.message.update(cx, |s, cx| s.set_value("/ba", window, cx));
                let names: Vec<_> = p.suggestions(cx).iter().map(|c| c.name).collect();
                assert_eq!(names, ["ban"]);
                p.on_enter(window, cx);
                assert_eq!(p.message.read(cx).value().as_ref(), "/ban ");
                assert!(p.suggestions(cx).is_empty());
            });
            frame(window, cx);
            // Un comando incompleto no se envía: avisa en el chat.
            panel.update(cx, |p, cx| p.on_enter(window, cx));
            frame(window, cx);
        })
        .unwrap();
        chat.read_with(cx, |c, _| {
            assert!(matches!(&c.lines().back().unwrap().line, Line::Error(e) if e.starts_with("Uso: /ban")));
        });

        // Ocultar el panel lo quita de la ventana.
        main.update(cx, |m, cx| m.toggle_chat_panel(cx));
        cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
        assert!(shell.read_with(cx, |s, _| s.chat_panel().is_none()));
    }

    fn avail(platform: Platform, connected: bool, writable: bool) -> ChatAvailability {
        ChatAvailability { platform, connected, writable, live_only: false, live: false }
    }

    fn yt(connected: bool, live: bool) -> ChatAvailability {
        ChatAvailability { platform: Platform::YouTube, connected, writable: connected, live_only: true, live }
    }

    /// Con un solo chat también se ve a cuál se escribe (antes, con Kick solo,
    /// no aparecía nada y parecía que su chat no estaba).
    #[test]
    fn the_chat_box_always_says_where_messages_go() {
        use Platform::*;
        assert_eq!(target_control(&[Kick], &[Kick]), TargetControl::Fixed(Kick));
        assert_eq!(target_control(&[Twitch, Kick], &[Twitch, Kick]), TargetControl::Menu);
        assert_eq!(target_control(&[Twitch, Kick], &[Kick]), TargetControl::Fixed(Kick));
        assert_eq!(target_control(&[Kick], &[]), TargetControl::ReadOnly(vec![Kick]), "se lee pero no se puede escribir");
        assert_eq!(target_control(&[], &[]), TargetControl::Hidden);
    }

    #[test]
    fn streaming_shows_only_active_destinations() {
        use Platform::*;
        let c = [avail(Twitch, true, true), avail(Kick, true, true), yt(true, false)];
        assert_eq!(shown_chats(&c, true, &[Twitch, Kick]), vec![Twitch, Kick]);
        assert_eq!(shown_chats(&c, true, &[Kick]), vec![Kick]);
        let live = [avail(Twitch, true, true), avail(Kick, false, false), yt(true, true)];
        assert_eq!(shown_chats(&live, true, &[Twitch, Kick, YouTube]), vec![Twitch, YouTube], "Kick sin canal no se muestra");
    }

    #[test]
    fn offline_shows_every_connected_chat_but_youtube_needs_a_live() {
        use Platform::*;
        let c = [avail(Twitch, true, true), avail(Kick, true, false), yt(true, false)];
        assert_eq!(shown_chats(&c, false, &[]), vec![Twitch, Kick]);
        let c = [avail(Twitch, true, true), avail(Kick, true, false), yt(true, true)];
        assert_eq!(shown_chats(&c, false, &[]), vec![Twitch, Kick, YouTube]);
    }

    #[test]
    fn streaming_hides_platforms_without_an_active_destination() {
        use Platform::*;
        assert_eq!(hidden_chats(true, &[Kick]), vec![Twitch, YouTube]);
        assert_eq!(hidden_chats(true, &[Twitch, Kick, YouTube]), Vec::<Platform>::new());
        assert_eq!(hidden_chats(false, &[Kick]), Vec::<Platform>::new(), "sin emitir no se oculta nada");
    }

    #[test]
    fn all_sends_only_to_shown_writable_chats() {
        use Platform::*;
        assert_eq!(send_route(SendTarget::All, &[Twitch, Kick], &[Twitch, Kick, YouTube]), vec![Twitch, Kick]);
        assert_eq!(send_route(SendTarget::All, &[Kick], &[Twitch, Kick]), vec![Kick]);
        assert_eq!(send_route(SendTarget::Only(Kick), &[Twitch, Kick], &[Twitch]), Vec::<Platform>::new(), "Kick sin cuenta: no se envía (y se avisa)");
        assert_eq!(send_route(SendTarget::Only(Twitch), &[Kick], &[Twitch, Kick]), vec![Kick], "el elegido ya no se muestra: el que quede");
        assert_eq!(send_route(SendTarget::Only(YouTube), &[Twitch, YouTube], &[Twitch, YouTube]), vec![YouTube]);
    }

    #[gpui_kit::test]
    fn on_stream_chat_feed_includes_kick(cx: &mut TestAppContext) {
        let (_, main) = crate::ui::ui_tests::open(cx);
        main.update(cx, |m, cx| {
            let message = |platform: Platform, id: &str, text: &str| {
                Line::Message(chat::Message {
                    platform,
                    id: id.into(),
                    author: id.into(),
                    name: id.into(),
                    color: None,
                    text: text.into(),
                    action: false,
                    badges: Vec::new(),
                    label: None,
                    super_chat: None,
                    emotes: Vec::new(),
                    avatar: None,
                })
            };
            m.chat.update(cx, |c, cx| {
                c.push(message(Platform::Twitch, "t1", "hola desde Twitch"), cx);
                c.push(message(Platform::Kick, "k1", "hola desde Kick"), cx);
            });
            let feed = m.engine.chat_messages();
            let platforms: Vec<_> = feed.iter().map(|f| f.platform).collect();
            assert_eq!(platforms, vec![Platform::Twitch, Platform::Kick]);
            // Emitiendo sólo a Kick, lo nuevo de Twitch deja de llegar (lo de antes se queda).
            m.chat.update(cx, |c, cx| {
                c.set_hidden(vec![Platform::Twitch, Platform::YouTube], cx);
                c.push(message(Platform::Twitch, "t2", "no llega"), cx);
                assert_eq!(c.lines().len(), 2);
            });
            m.engine.shutdown();
        });
    }
}
