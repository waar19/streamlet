//! Kick en la interfaz: el chat del canal (entidad `Kick`) y su bloque de
//! Ajustes → Emisión. Leer sólo necesita el nombre del canal; escribir (y
//! cambiar el título) necesita conectar la cuenta con una app de Kick.

use super::chat::{self as combined, Chat, Line};
use super::main_view::MainView;
use super::twitch::{blocking, lucide, status_box};
use super::{AppIcon, palette};
use crate::config::{KickAccount, Platform};
use crate::i18n::tr;
use crate::kick::api;
use crate::kick::feed::{self, Feed, FeedEvent, FeedStatus, KickMessage};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub enum KickStatus {
    Off,
    Connecting,
    Connected,
    Error(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Login {
    Idle,
    /// Esperando a que el usuario autorice en el navegador.
    Waiting { url: String },
    /// Autorizado: leyendo el canal de la cuenta.
    Finishing,
    Failed(String),
}

pub struct Kick {
    main: WeakEntity<MainView>,
    chat: Entity<Chat>,
    window: Option<AnyWindowHandle>,
    client: Option<Arc<api::Client>>,
    /// Cambia al conectar o desconectar: descarta lo que llegue de antes.
    session: u64,
    pub login: Login,
    login_attempt: u64,
    cancel: Option<Arc<AtomicBool>>,
    pub expired: bool,
    feed: Option<(String, Feed)>,
    /// Cambia al abrir o cerrar el chat: descarta lo que llegue del anterior.
    feed_session: u64,
    pub status: KickStatus,
    /// Ya se avisó en el chat de que no se puede leer (hasta que vuelva).
    error_shown: bool,
    /// El canal escrito en Ajustes que espera a dejar de cambiar (`settled`).
    pending: Option<(String, Instant)>,
}

impl Kick {
    pub fn new(main: WeakEntity<MainView>, chat: Entity<Chat>) -> Self {
        Self {
            main,
            chat,
            window: None,
            client: None,
            session: 0,
            login: Login::Idle,
            login_attempt: 0,
            cancel: None,
            expired: false,
            feed: None,
            feed_session: 0,
            status: KickStatus::Off,
            error_shown: false,
            pending: None,
        }
    }

    fn account(&self, cx: &App) -> Option<KickAccount> {
        self.main.upgrade()?.read(cx).config.kick.clone()
    }

    /// Hay cuenta conectada.
    pub fn connected(&self, cx: &App) -> bool {
        self.account(cx).is_some()
    }

    pub fn client(&self) -> Option<Arc<api::Client>> {
        self.client.clone().filter(|_| !self.expired)
    }

    /// Se puede escribir en el chat (cuenta conectada y con sesión válida).
    pub fn can_write(&self) -> bool {
        self.client.is_some() && !self.expired
    }

    /// El canal cuyo chat se lee: el de la cuenta o, sin ella, el de Ajustes.
    pub fn channel(&self, cx: &App) -> Option<String> {
        self.main.upgrade()?.read(cx).config.kick_reading_channel()
    }

    /// Al abrir la ventana: retoma la sesión guardada, si la hay.
    pub fn start(&mut self, account: Option<KickAccount>, window: AnyWindowHandle, cx: &mut Context<Self>) {
        self.window = Some(window);
        if let Some(account) = account {
            let app = self.main.upgrade().map(|m| crate::kick::app(&m.read(cx).config.kick_client)).unwrap_or_default();
            self.begin_session(Arc::new(api::Client::new(app, account.access_token, account.refresh_token)), cx);
        }
    }

    fn begin_session(&mut self, client: Arc<api::Client>, cx: &mut Context<Self>) {
        self.session += 1;
        let session = self.session;
        let (tx, rx) = async_channel::bounded::<(String, String)>(8);
        client.set_on_refresh(move |tokens| {
            let _ = tx.try_send((tokens.access_token.clone(), tokens.refresh_token.clone()));
        });
        cx.spawn(async move |this, cx| {
            while let Ok((access, refresh)) = rx.recv().await {
                let alive = this
                    .update(cx, |this, cx| {
                        if this.session != session {
                            return false;
                        }
                        this.update_main(cx, move |m| match m.config.kick.as_mut() {
                            Some(account) => {
                                account.access_token = access;
                                if !refresh.is_empty() {
                                    account.refresh_token = refresh;
                                }
                                true
                            }
                            None => false,
                        });
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        self.client = Some(client);
        self.expired = false;
        cx.notify();
    }

    // ----- lectura del chat -----

    /// Lee el chat de `wanted` (o deja de leer con `None`). Lo decide la
    /// ventana según los destinos activos.
    /// Lo que pide `sync_chats` cada segundo. El canal de la cuenta y dejar de
    /// leer se aplican ya; uno escrito a mano, cuando deja de cambiar.
    /// `account` es el canal de la cuenta conectada (lo pasa `MainView`, que
    /// está ocupado mientras llama).
    pub fn want_reading(&mut self, wanted: Option<String>, account: Option<&str>, cx: &mut Context<Self>) {
        if self.feed.as_ref().map(|(slug, _)| slug) == wanted.as_ref() {
            self.pending = None;
            return;
        }
        match wanted {
            Some(slug) if account != Some(slug.as_str()) => {
                if settled(&mut self.pending, &slug, Instant::now()) {
                    self.set_reading(Some(slug), cx);
                }
            }
            wanted => {
                self.pending = None;
                self.set_reading(wanted, cx);
            }
        }
    }

    pub fn set_reading(&mut self, wanted: Option<String>, cx: &mut Context<Self>) {
        if self.feed.as_ref().map(|(slug, _)| slug) == wanted.as_ref() {
            return;
        }
        self.feed = None;
        self.feed_session += 1;
        self.error_shown = false;
        let Some(slug) = wanted else {
            self.status = KickStatus::Off;
            cx.notify();
            return;
        };
        let (tx, rx) = async_channel::bounded(256);
        // Las pruebas no abren conexiones: los mensajes llegan por `on_feed`.
        #[cfg(not(test))]
        let feed = Feed::start(slug.clone(), tx);
        #[cfg(test)]
        let feed = {
            drop(tx);
            Feed::idle()
        };
        self.feed = Some((slug, feed));
        self.status = KickStatus::Connecting;
        let feed_session = self.feed_session;
        cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                let mut batch = vec![first];
                batch.extend((1..combined::EVENT_BATCH).map_while(|_| rx.try_recv().ok()));
                let alive = this
                    .update(cx, |this, cx| {
                        if this.feed_session != feed_session {
                            return false;
                        }
                        this.on_feed_batch(batch, cx);
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Lo que llegó junto: los mensajes seguidos entran en el chat de una vez
    /// (como los de Twitch), sin cambiar el orden con borrados y estados.
    pub fn on_feed_batch(&mut self, statuses: Vec<FeedStatus>, cx: &mut Context<Self>) {
        let mut lines = Vec::new();
        for status in statuses {
            match status {
                FeedStatus::Event(FeedEvent::Message(message)) => lines.push(Line::Message(to_message(message))),
                other => {
                    if !lines.is_empty() {
                        self.chat.update(cx, |c, cx| c.push_batch(std::mem::take(&mut lines), cx));
                    }
                    self.on_feed(other, cx);
                }
            }
        }
        if !lines.is_empty() {
            self.chat.update(cx, |c, cx| c.push_batch(lines, cx));
        }
    }

    pub fn on_feed(&mut self, status: FeedStatus, cx: &mut Context<Self>) {
        match status {
            FeedStatus::Connecting => {
                if !matches!(self.status, KickStatus::Error(_)) {
                    self.status = KickStatus::Connecting;
                }
            }
            FeedStatus::Connected => {
                self.status = KickStatus::Connected;
                self.error_shown = false;
            }
            FeedStatus::Event(FeedEvent::Message(message)) => self.push(Line::Message(to_message(message)), cx),
            FeedStatus::Event(FeedEvent::Deleted(id)) => {
                self.chat.update(cx, |c, cx| c.mark_deleted(|m| m.platform == Platform::Kick && m.id == id, cx));
            }
            FeedStatus::Error(error) => {
                if !self.error_shown {
                    self.error_shown = true;
                    self.push(
                        Line::Error(trf!(
                            "Kick: no se puede leer el chat ({error}). Se sigue intentando.",
                            "Kick: can't read the chat ({error}). Still trying."
                        )),
                        cx,
                    );
                }
                self.status = KickStatus::Error(error);
            }
        }
        cx.notify();
    }

    fn push(&self, line: Line, cx: &mut App) {
        self.chat.update(cx, |c, cx| c.push(line, cx));
    }

    // ----- escritura -----

    /// Envía un mensaje al chat de la cuenta. Aparece cuando lo devuelve el chat.
    pub fn send_message(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let text = text.trim().to_string();
        if text.is_empty() {
            return false;
        }
        let (Some(client), Some(account)) = (self.client.clone().filter(|_| !self.expired), self.account(cx)) else {
            self.push(
                Line::Error(tr(
                    "Conecta tu cuenta de Kick en Ajustes → Emisión para escribir",
                    "Connect your Kick account in Settings → Stream to write",
                )
                .into()),
                cx,
            );
            return false;
        };
        let session = self.session;
        cx.spawn(async move |this, cx| {
            let result = blocking(move || client.send_chat(account.broadcaster_user_id, &text)).await;
            if let Err(error) = result {
                this.update(cx, |this, cx| {
                    if this.session == session {
                        this.api_error(error, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
        true
    }

    fn api_error(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        if error.downcast_ref::<api::NeedsLogin>().is_some() {
            if !self.expired {
                self.expired = true;
                self.toast(Notification::warning(api::NeedsLogin.to_string()).title("Kick"), cx);
            }
        } else {
            log::warn!("Kick: {error:#}");
            self.push(Line::Error(trf!("Kick: {error:#}", "Kick: {error:#}")), cx);
        }
        cx.notify();
    }

    // ----- inicio de sesión -----

    pub fn begin_login(&mut self, cx: &mut Context<Self>) {
        let Some(app) = self.main.upgrade().map(|m| crate::kick::app(&m.read(cx).config.kick_client)) else { return };
        // Primero se suelta el intento anterior, que tiene el puerto.
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.login_attempt += 1;
        let login = match api::start_login(&app) {
            Ok(login) => login,
            Err(e) => {
                self.login = Login::Failed(format!("{e:#}"));
                cx.notify();
                return;
            }
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        let attempt = self.login_attempt;
        self.login = Login::Waiting { url: login.url.clone() };
        cx.open_url(&login.url);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let app_for_wait = app.clone();
            let tokens = blocking(move || login.wait(&app_for_wait, &cancel)).await;
            let tokens = match tokens {
                Ok(tokens) => tokens,
                Err(e) => {
                    this.update(cx, |this, cx| {
                        if this.login_attempt == attempt {
                            this.login = Login::Failed(format!("{e:#}"));
                            cx.notify();
                        }
                    })
                    .ok();
                    return;
                }
            };
            let active = this
                .update(cx, |this, cx| {
                    let active = this.login_attempt == attempt;
                    if active {
                        this.login = Login::Finishing;
                        cx.notify();
                    }
                    active
                })
                .unwrap_or(false);
            if !active {
                return;
            }
            let client = Arc::new(api::Client::new(app, tokens.access_token.clone(), tokens.refresh_token.clone()));
            let c = client.clone();
            let me = blocking(move || c.me()).await;
            this.update(cx, |this, cx| {
                if this.login_attempt != attempt {
                    return;
                }
                match me {
                    Ok(me) => this.finish_login(client, me, tokens, cx),
                    Err(e) => {
                        this.login = Login::Failed(format!("{e:#}"));
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn cancel_login(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.login_attempt += 1;
        self.login = Login::Idle;
        cx.notify();
    }

    fn finish_login(&mut self, client: Arc<api::Client>, me: api::Me, tokens: api::Tokens, cx: &mut Context<Self>) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let account = KickAccount {
            slug: me.slug.clone(),
            broadcaster_user_id: me.broadcaster_user_id,
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: if tokens.expires_in > 0 { now + tokens.expires_in } else { 0 },
        };
        self.login = Login::Idle;
        self.cancel = None;
        let slug = me.slug.clone();
        self.update_main(cx, move |m| {
            m.config.kick = Some(account);
            // Al desconectar, el canal queda escrito.
            m.config.kick_channel = slug;
            m.config.ui.twitch_panel = true;
            true
        });
        self.begin_session(client, cx);
        // Si se leía otro canal, ahora se lee el de la cuenta.
        if self.feed.is_some() {
            let channel = self.channel(cx);
            self.set_reading(channel, cx);
        }
        self.toast(Notification::success(trf!("Conectado como {}", "Connected as {}", me.slug)).title("Kick"), cx);
    }

    pub fn logout(&mut self, cx: &mut Context<Self>) {
        self.session += 1;
        self.login_attempt += 1;
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.login = Login::Idle;
        self.expired = false;
        if self.client.take().is_some()
            && let Some(account) = self.account(cx)
        {
            ::platform::process::spawn_detached("kick-revoke", move || api::revoke(&account.access_token, &account.refresh_token));
        }
        self.update_main(cx, |m| m.config.kick.take().is_some());
        cx.notify();
    }

    // ----- utilidades -----

    fn update_main(&self, cx: &mut App, f: impl FnOnce(&mut MainView) -> bool) {
        if let Some(main) = self.main.upgrade() {
            main.update(cx, |m, cx| {
                if f(m) {
                    m.settings_changed(cx);
                }
            });
        }
    }

    fn toast(&self, notification: Notification, cx: &mut App) {
        let Some(window) = self.window else { return };
        if window.update(cx, |_, window, cx| window.push_notification(notification, cx)).is_err() {
            log::warn!("No se pudo mostrar el aviso de Kick");
        }
    }
}

/// Mensaje de Kick en el formato del chat combinado.
fn to_message(m: KickMessage) -> combined::Message {
    combined::Message {
        platform: Platform::Kick,
        id: m.id,
        author: m.user_id.to_string(),
        name: m.username,
        color: m.color,
        emotes: m.emotes.into_iter().map(|(range, id)| combined::Emote { range, url: feed::emote_url(&id) }).collect(),
        text: m.content,
        action: false,
        badges: Vec::new(),
        label: None,
        super_chat: None,
        avatar: None,
    }
}

// =====================================================================
// Ajustes → Emisión: bloque de Kick (en la fila del destino Kick)
// =====================================================================

/// Campos que el bloque necesita de la vista de Ajustes.
pub struct Fields<'a> {
    pub channel: &'a Entity<InputState>,
    pub client_id: &'a Entity<InputState>,
    pub secret: &'a Entity<InputState>,
}

pub fn settings_block(kick: &Entity<Kick>, main: &Entity<MainView>, fields: Fields, cx: &App) -> AnyElement {
    let k = kick.read(cx);
    let config = &main.read(cx).config;
    let muted = cx.theme().muted_foreground;
    let act = |f: fn(&mut Kick, &mut Context<Kick>)| {
        let kick = kick.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| kick.update(cx, f)
    };
    let label = |text: &'static str| div().text_xs().text_color(muted).child(text);
    let waiting = matches!(k.login, Login::Waiting { .. } | Login::Finishing);
    let login_error = match &k.login {
        Login::Failed(error) => Some(error.clone()),
        _ => None,
    };
    let progress = move |el: Div| {
        el.when(waiting, |el| {
            el.child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().text_xs().text_color(muted).child(tr("Autoriza la app en el navegador…", "Authorize the app in the browser…")))
                    .child(
                        div()
                            .debug_selector(|| "kick-cancel".into())
                            .child(Button::new("kick-cancel").ghost().small().label(tr("Cancelar", "Cancel")).on_click(act(Kick::cancel_login))),
                    ),
            )
        })
        .when_some(login_error.clone(), |el, error| {
            el.child(div().debug_selector(|| "kick-login-error".into()).text_xs().text_color(palette::live()).child(error))
        })
    };
    if let Some(account) = &config.kick {
        let (color, title, detail) = if k.expired {
            (
                palette::warn(),
                trf!("La sesión de {} ha caducado", "{}'s session has expired", account.slug),
                tr("Vuelve a conectar para escribir en el chat de Kick.", "Reconnect to write in the Kick chat.").to_string(),
            )
        } else {
            (
                palette::ok(),
                trf!("Conectado como {}", "Connected as {}", account.slug),
                tr("Puedes leer y escribir en el chat de Kick desde el panel.", "You can read and write in the Kick chat from the panel.").to_string(),
            )
        };
        return v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(label(tr("Canal", "Channel")))
                    .child(div().debug_selector(|| "kick-channel-locked".into()).min_w_0().truncate().text_sm().child(account.slug.clone())),
            )
            .child(
                status_box(color, cx)
                    .child(div().flex_none().size(px(8.)).rounded_full().bg(color))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().font_semibold().child(title))
                            .child(div().text_xs().text_color(muted).child(detail)),
                    )
                    .when(k.expired, |el| {
                        el.child(
                            Button::new("kick-relogin")
                                .primary()
                                .small()
                                .label(tr("Volver a conectar", "Reconnect"))
                                .loading(waiting)
                                .on_click(act(Kick::begin_login)),
                        )
                    })
                    .child(
                        div()
                            .debug_selector(|| "kick-logout".into())
                            .child(Button::new("kick-logout").ghost().small().label(tr("Desconectar", "Disconnect")).on_click(act(Kick::logout))),
                    ),
            )
            .map(progress)
            .into_any_element();
    }
    v_flex()
        .gap_2()
        .child(
            v_flex()
                .gap_1()
                .child(label(tr("Canal (para leer el chat)", "Channel (to read the chat)")))
                .child(div().debug_selector(|| "kick-channel".into()).child(Input::new(fields.channel).small())),
        )
        // Con la app de la build basta con «Conectar».
        .when(crate::kick::built_in().is_none(), |el| {
            el.child(div().text_xs().text_color(muted).child(trf!(
                "Para escribir en el chat y cambiar el título desde aquí, crea una app en kick.com → Ajustes → Desarrollador \
                 con la dirección de vuelta {} y los permisos {}, y pega su Client ID y su secreto:",
                "To write in the chat and change the title from here, create an app at kick.com → Settings → Developer \
                 with the redirect URL {} and the scopes {}, then paste its Client ID and secret:",
                api::REDIRECT,
                api::SCOPES
            )))
            .child(div().debug_selector(|| "kick-client-id".into()).child(Input::new(fields.client_id).small()))
            .child(div().debug_selector(|| "kick-client-secret".into()).child(Input::new(fields.secret).small().mask_toggle()))
        })
        .child(
            h_flex()
                .gap_2()
                .child(
                    div().debug_selector(|| "kick-connect".into()).child(
                        Button::new("kick-connect")
                            .primary()
                            .small()
                            .icon(AppIcon::LogIn.icon())
                            .label(tr("Conectar", "Connect"))
                            .loading(waiting)
                            .on_click(act(Kick::begin_login)),
                    ),
                )
                .when(!waiting, |el| {
                    el.child(
                        Button::new("kick-dev")
                            .ghost()
                            .small()
                            .icon(lucide("external-link"))
                            .label(tr("Abrir Kick", "Open Kick"))
                            .on_click(|_, _, cx| cx.open_url("https://kick.com/settings/developer")),
                    )
                }),
        )
        .map(progress)
        .into_any_element()
}

/// Cuánto tiene que quedarse quieto un canal escrito antes de leerlo.
const SETTLE: Duration = Duration::from_millis(900);

/// `wanted` lleva `SETTLE` sin cambiar (y se olvida); si no, se apunta.
fn settled(pending: &mut Option<(String, Instant)>, wanted: &str, now: Instant) -> bool {
    match pending {
        Some((slug, since)) if slug == wanted => {
            if now.saturating_duration_since(*since) >= SETTLE {
                *pending = None;
                return true;
            }
            false
        }
        _ => {
            *pending = Some((wanted.to_string(), now));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Escribir «brako» no abre una conexión con «b», «br», «bra»…
    #[core::prelude::v1::test]
    fn a_typed_channel_is_read_once_it_stops_changing() {
        let t0 = Instant::now();
        let mut pending = None;
        assert!(!settled(&mut pending, "b", t0), "la primera vez sólo se apunta");
        assert!(!settled(&mut pending, "bra", t0 + Duration::from_millis(1000)), "cambió: vuelve a esperar");
        assert!(!settled(&mut pending, "brako", t0 + Duration::from_millis(2000)));
        assert!(!settled(&mut pending, "brako", t0 + Duration::from_millis(2500)), "aún no ha pasado SETTLE");
        assert!(settled(&mut pending, "brako", t0 + Duration::from_millis(3000)), "un segundo quieto: se lee");
        assert!(pending.is_none(), "y se olvida");
    }
}
