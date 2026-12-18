# Seguidores de Twitch, chat de Kick e información del stream en todas las plataformas — plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Alertas de seguidores de Twitch (en su emisión y en el panel), chat de Kick (leer y escribir) junto al de Twitch, panel de chat según los destinos activos, y título/categoría/etiquetas aplicados a Twitch, Kick y YouTube desde un mismo formulario.

**Architecture:** Hilos propios con E/S bloqueante, como el IRC de Twitch. Un cliente WebSocket común (`tungstenite` sobre el `tls_connect` existente) sirve a EventSub de Twitch y al canal en tiempo real de Kick. Kick escribe y cambia el canal por su API oficial (OAuth con PKCE + secreto, vuelta a `localhost:51847`). El panel decide qué chats mostrar y a dónde enviar con funciones puras.

**Tech Stack:** Rust 2024, GPUI, rustls 0.23, `tungstenite` (nuevo, sin TLS propio), serde_json.

**Spec:** `docs/superpowers/specs/2026-12-11-seguidores-y-chat-kick-design.md`

## Global Constraints

- Textos siempre en español e inglés con `tr`/`trf`.
- Nada de red en el hilo de la interfaz; todo fallo de Kick o EventSub queda en su chat/aviso y nunca afecta a la emisión ni a los otros chats.
- Ni tokens ni el secreto de Kick en el registro, avisos o errores.
- Debe compilar para Windows: `PATH=$S/winbin:$PATH PKG_CONFIG_ALLOW_CROSS=1 CARGO_TARGET_DIR=$S/wintarget cargo check --workspace --all-targets --target x86_64-pc-windows-gnu`.
- Pruebas: `S=/tmp/claude-1000/s/511588626992/scratchpad; MIDULIVE_CONFIG_DIR=$S/run/testcfg MIDULIVE_LOG_DIR=$S/run/testlogs cargo test -p midulive <filtro>` (el crate es un binario: sin `--lib`). Sin red en las pruebas normales; las de red van con `#[ignore]`.
- Sin `rustfmt`. **Sin commits** salvo que el usuario lo pida (los pasos «Commit» de este plan se sustituyen por una línea en el ledger).
- Kick: vuelta `http://localhost:51847/callback`; permisos `user:read channel:read channel:write chat:write`; lectura con cabecera `Origin: https://kick.com` y User-Agent de navegador `Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36`.
- Twitch: añadir `moderator:read:followers` a `SCOPES`; EventSub `wss://eventsub.wss.twitch.tv/ws`, `channel.follow` versión `"2"`.

## Review Focus

1. Cuenta de Twitch conectada antes de este cambio (sin `moderator:read:followers`): todo sigue funcionando y se pide reconectar sólo para seguidores — test en Task 6.
2. Configs viejas sin los campos nuevos (`follows`, `kick_*`) se cargan con sus valores por defecto — tests en Tasks 3 y 6.
3. Kick devuelve HTML de Cloudflare o un 403 en vez de JSON: error legible en el chat, reintento espaciado, sin pánico — test en Task 2.
4. Mensaje de Kick con emotes al principio/final, texto vacío o emojis multibyte: rangos de emote correctos en bytes — test en Task 2.
5. Emitiendo sólo a Kick con Twitch conectado: el panel oculta Twitch y «Todos» no envía a Twitch — test en Task 5.

---

### Task 1: Cliente WebSocket y User-Agent propio (con la comprobación de Kick)

**Files:**
- Modify: `Cargo.toml` (`tungstenite = { version = "0.26", default-features = false, features = ["handshake"] }`)
- Modify: `src/twitch/http.rs` (cabecera de la petición en una función aparte)
- Create: `src/ws.rs`; Modify: `src/main.rs` (`mod ws;`)

**Interfaces:**
- Produces: `pub fn request_head(method: &str, host: &str, path: &str, headers: &[(&str, &str)]) -> String` en `http.rs` (usada por `request`); un `User-Agent` en `headers` sustituye al de la app.
- Produces: `pub type Socket = tungstenite::WebSocket<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>>;` y `pub fn connect(url: &str, headers: &[(&str, &str)], timeout: Duration) -> anyhow::Result<Socket>` en `src/ws.rs` (wss únicamente; usa `http::tls_connect` y `tungstenite::client`).

- [ ] **Step 1: Tests**
```rust
#[test] fn custom_user_agent_replaces_the_apps() {
    let head = request_head("GET", "kick.com", "/api/v2/channels/x", &[("User-Agent", "Mozilla/5.0 X")]);
    assert_eq!(head.matches("User-Agent:").count(), 1);
    assert!(head.contains("User-Agent: Mozilla/5.0 X\r\n"));
}
#[test] fn default_user_agent_stays() {
    let head = request_head("GET", "api.twitch.tv", "/helix/users", &[]);
    assert!(head.contains(&format!("User-Agent: {APP_NAME}/")));
}
#[test] #[ignore] fn kick_feed_is_reachable_with_the_apps_client() {
    // Paso 1 del flujo de lectura de Kick (spec) con este cliente y el UA de navegador.
    let r = request("GET", "https://kick.com/api/v2/channels/xqc", &[("User-Agent", BROWSER_UA), ("Accept", "application/json")], Body::None).unwrap();
    assert_eq!(r.status, 200, "{}", r.error_message());
    // y luego ws::connect a la URL que devuelve web.kick.com con Origin: https://kick.com
}
```
- [ ] **Step 2:** Ejecutar → no compila (`request_head` no existe).
- [ ] **Step 3:** Implementar `request_head` y `ws::connect`.
- [ ] **Step 4:** Tests verdes; **ejecutar el ignorado a mano** (`-- --ignored kick_feed_is_reachable`). Esperado: 200 y conexión WebSocket abierta. **Si Cloudflare bloquea al cliente propio, parar y consultar** (spec).
- [ ] **Step 5:** Ledger.

### Task 2: Lectura del chat de Kick

**Files:**
- Create: `src/kick/mod.rs`, `src/kick/feed.rs`; Modify: `src/main.rs` (`mod kick;`)

**Interfaces:**
- Produces (puras, en `feed.rs`):
  - `pub struct Channel { pub id: u64, pub chatroom_id: u64 }` y `pub fn parse_channel(body: &[u8]) -> anyhow::Result<Channel>` (JSON de `kick.com/api/v2/channels/{slug}`; HTML o JSON sin `chatroom.id` → error «Kick no devolvió el canal…»).
  - `pub struct KickMessage { pub id: String, pub user_id: u64, pub username: String, pub color: Option<u32>, pub content: String, pub emotes: Vec<(std::ops::Range<usize>, String)> }` (rango en bytes del texto ya sin `[emote:…]`, id del emote).
  - `pub enum FeedEvent { Message(KickMessage), Deleted(String) }`.
  - `pub fn parse_frame(text: &str) -> Vec<Frame>` con `pub enum Frame { Ping, Connected { ttl_secs: u64 }, Event(FeedEvent), Other }` (un mensaje puede traer varias líneas JSON; `{}` es ping).
  - `pub fn split_emotes(content: &str) -> (String, Vec<(std::ops::Range<usize>, String)>)` (`[emote:ID:nombre]` → `nombre` en el texto).
  - `pub fn emote_url(id: &str) -> String` = `https://files.kick.com/emotes/{id}/fullsize`.
- Produces (hilo): `pub struct Feed` con `pub fn start(slug: String, tx: async_channel::Sender<FeedStatus>) -> Feed` (se para al soltarlo) y `pub enum FeedStatus { Connecting, Connected, Event(FeedEvent), Error(String) }`. Flujo y endpoints exactos: spec, «Lo que se averiguó», pasos 1–5. Reconexión con espera creciente (1, 2, 4… hasta 60 s); al acercarse el `ttl`, pedir token nuevo y reconectar. `App\Events\MessageDeletedEvent` → `Deleted(id)`; el resto → `Other` (log `debug`).

- [ ] **Step 1: Tests** (`feed.rs`), con ejemplos reales recortados de la prueba:
```rust
#[test] fn channel_from_kick_json() { let c = parse_channel(br#"{"id":668,"chatroom":{"id":669}}"#).unwrap(); assert_eq!((c.id, c.chatroom_id), (668, 669)); }
#[test] fn cloudflare_page_is_a_readable_error() { let e = parse_channel(b"<!DOCTYPE html><title>Just a moment...</title>").unwrap_err(); assert!(format!("{e:#}").contains("Kick")); }
#[test] fn chat_message_frame() {
    let f = parse_frame(r#"{"push":{"channel":"chatrooms.668.v2","pub":{"data":{"event":"App\\Events\\ChatMessageEvent","data":"{\"id\":\"a1\",\"content\":\"hola [emote:37226:KEKW]\",\"sender\":{\"id\":7,\"username\":\"pepe\",\"identity\":{\"color\":\"#FF0000\",\"badges\":[]}}}"}}}}"#);
    let Frame::Event(FeedEvent::Message(m)) = &f[0] else { panic!("{f:?}") };
    assert_eq!((m.username.as_str(), m.content.as_str(), m.color), ("pepe", "hola KEKW", Some(0xFF0000)));
    assert_eq!(m.emotes, vec![(5..9, "37226".to_string())]);
}
#[test] fn ping_and_connect_frames() { let f = parse_frame("{}\n{\"id\":1,\"connect\":{\"ttl\":2700,\"ping\":25}}"); assert!(matches!(f[..], [Frame::Ping, Frame::Connected { ttl_secs: 2700 }])); }
#[test] fn emotes_at_edges_and_multibyte_text() {
    let (t, e) = split_emotes("[emote:1:a]ñandú[emote:2:bb]");
    assert_eq!(t, "añandúbb"); assert_eq!(e, vec![(0..1, "1".into()), (8..10, "2".into())]);
    assert_eq!(split_emotes(""), (String::new(), vec![]));
    assert_eq!(split_emotes("[emote:roto"), ("[emote:roto".into(), vec![]));
}
```
- [ ] **Step 2:** Ejecutar → no compila.
- [ ] **Step 3:** Implementar parsers y `Feed` (el hilo usa `ws::connect` de Task 1 y `http::request` con `BROWSER_UA` y `Origin`).
- [ ] **Step 4:** Tests verdes. Añadir un `#[ignore]` `feed_reads_a_live_channel` que arranque `Feed` sobre `xqc` 10 s y espere ≥ 1 `Message`; ejecutarlo a mano.
- [ ] **Step 5:** Ledger.

### Task 3: Cuenta de Kick (OAuth) y su API oficial

**Files:**
- Create: `src/kick/api.rs`; Modify: `src/config.rs`; Modify: `src/youtube/pkce.rs` sólo si hace falta exponer el verificador/desafío PKCE (reutilizarlo, no copiarlo).

**Interfaces:**
- Config (todos `#[serde(default)]`): `pub kick_client: KickClient { pub id: String, pub secret: String }`, `pub kick_channel: String`, `pub kick: Option<KickAccount { pub slug: String, pub broadcaster_user_id: u64, pub access_token: String, pub refresh_token: String, pub expires_at: u64 }>`. Se guardan como la cuenta de YouTube (archivo 600).
- `pub const REDIRECT: &str = "http://localhost:51847/callback";` `pub const SCOPES: &str = "user:read channel:read channel:write chat:write";`
- `pub struct Login { pub url: String, … }` y `pub fn start_login(client: &KickClient) -> anyhow::Result<Login>` (escucha en `127.0.0.1:51847`, PKCE S256, `state`); `impl Login { pub fn wait(self, client: &KickClient) -> anyhow::Result<Tokens> }` (intercambio en `https://id.kick.com/oauth/token` con `client_secret`).
- `pub struct Client` (como `twitch::api::Client`: renueva con `refresh_token` + `client_secret` al recibir 401 y llama `on_refresh`) con: `me() -> Result<Me { slug, broadcaster_user_id }>` (`GET /public/v1/channels`), `send_chat(broadcaster_user_id: u64, text: &str) -> Result<()>` (`POST /public/v1/chat`, `type: "user"`), `update_channel(title: &str, category_id: Option<u64>, tags: &[String]) -> Result<()>` (`PATCH /public/v1/channels`), `search_categories(query: &str) -> Result<Vec<Category { id: u64, name: String }>>` (verificar la ruta en docs.kick.com al implementar; dejar la URL en una constante).
- Funciones puras para probar: `authorize_url(client_id, challenge, state) -> String`, `token_form(client, code, verifier) -> String`, `chat_body(broadcaster_user_id, text) -> serde_json::Value`, `channel_patch(title, category_id, tags) -> serde_json::Value`.

- [ ] **Step 1: Tests**
```rust
#[test] fn authorize_url_has_pkce_and_fixed_redirect() { let u = authorize_url("cid", "chal", "st"); for p in ["response_type=code","client_id=cid","code_challenge=chal","code_challenge_method=S256","state=st","redirect_uri=http%3A%2F%2Flocalhost%3A51847%2Fcallback","scope=user%3Aread"] { assert!(u.contains(p), "{p}"); } assert!(u.starts_with("https://id.kick.com/oauth/authorize?")); }
#[test] fn token_form_sends_secret_and_verifier() { let f = token_form(&KickClient{id:"c".into(),secret:"s".into()}, "code", "ver"); for p in ["grant_type=authorization_code","client_secret=s","code_verifier=ver","redirect_uri="] { assert!(f.contains(p)); } }
#[test] fn chat_body_is_a_user_message() { assert_eq!(chat_body(42, "hola"), json!({"content":"hola","type":"user","broadcaster_user_id":42})); }
#[test] fn channel_patch_caps_tags_and_skips_missing_category() { let tags: Vec<String> = (0..12).map(|i| format!("t{i}")).collect(); let v = channel_patch("T", None, &tags); assert_eq!(v["custom_tags"].as_array().unwrap().len(), 10); assert!(v.get("category_id").is_none()); }
#[test] fn old_config_without_kick_loads() { let c: Config = serde_json::from_str("{}").unwrap(); assert!(c.kick.is_none() && c.kick_channel.is_empty() && c.kick_client.id.is_empty()); }
#[test] fn secret_is_not_in_debug_output() { let a = KickClient{id:"c".into(), secret:"supersecreto".into()}; assert!(!format!("{a:?}").contains("supersecreto")); }
```
- [ ] **Step 2:** Ejecutar → no compila.
- [ ] **Step 3:** Implementar (`Debug` a mano para `KickClient` y `KickAccount` ocultando secreto y tokens).
- [ ] **Step 4:** Tests verdes.
- [ ] **Step 5:** Ledger.

### Task 4: Kick en la interfaz: Ajustes → Emisión y entidad del chat

**Files:**
- Create: `src/ui/kick.rs`; Modify: `src/ui/mod.rs`, `src/ui/settings.rs` (sección Kick bajo la de Twitch en `stream_tab`), `src/ui/main_view.rs` (crear la entidad), `src/ui/chat.rs` (`Message::author` = id de usuario de Kick; foto no), `src/ui/ui_tests.rs`.

**Interfaces:**
- Consumes: `kick::feed::{Feed, FeedStatus, FeedEvent}`, `kick::api::{Client, start_login}`.
- Produces: `pub struct Kick` (entidad) con `pub status: KickStatus { Off, Connecting, Connected, Error(String) }`, `pub fn connected(&self) -> bool` (hay cuenta), `pub fn can_write(&self) -> bool`, `pub fn send_message(&mut self, text: &str, cx) -> bool`, `pub fn set_reading(&mut self, on: bool, cx)` (arranca/para `Feed` según el panel, Task 5). Los mensajes llegan a `Chat` como `Line::Message` con `Platform::Kick`; emotes con `emote_url`. Error persistente → una sola `Line::Error` «Kick: no se puede leer el chat (puede que Kick haya cambiado su web)».
- Ajustes: campos «Canal», «Client ID», «Client secret» (enmascarado), texto de ayuda con la dirección de vuelta y los permisos de Global Constraints, botón «Conectar» / «Desconectar». Con cuenta: «Canal» = `slug` y deshabilitado. Al desconectar, «Canal» queda editable con el mismo valor.

- [ ] **Step 1: Tests (ui_tests)**
```rust
#[gpui::test] fn kick_settings_show_channel_and_app_fields(cx) { /* abrir Ajustes → Emisión: selectores "kick-channel", "kick-client-id", "kick-client-secret", "kick-connect" existen */ }
#[gpui::test] fn connected_kick_locks_the_channel_to_the_account(cx) { /* config.kick = Some(slug "brako"), kick_channel "otro" → campo muestra "brako" y está deshabilitado */ }
#[gpui::test] fn kick_feed_messages_reach_the_chat(cx) { /* kick.on_feed(FeedStatus::Event(Message{username:"pepe",content:"hola"…})) → chat tiene Line::Message con platform Kick, name "pepe", text "hola" */ }
#[gpui::test] fn a_broken_kick_feed_says_so_once(cx) { /* tres FeedStatus::Error seguidos → una sola Line::Error que contiene "Kick" */ }
```
- [ ] **Step 2:** Ejecutar → fallan.
- [ ] **Step 3:** Implementar (`on_feed(&mut self, status: FeedStatus, cx)` público para los tests).
- [ ] **Step 4:** Tests verdes.
- [ ] **Step 5:** Ledger.

### Task 5: Panel de chat según los destinos activos

**Files:**
- Modify: `src/ui/live_panel.rs`, `src/ui/chat.rs` (`update_feeds` con cupo para Kick), `src/ui/main_view.rs` (avisar a `Kick::set_reading` al empezar/terminar la emisión y al cambiar destinos).

**Interfaces:**
- `pub struct ChatAvailability { pub platform: Platform, pub connected: bool, pub writable: bool, pub live_only: bool /* YouTube: sólo con directo */, pub live: bool }`.
- `fn shown_chats(chats: &[ChatAvailability], streaming: bool, active: &[Platform]) -> Vec<Platform>` — orden Twitch, Kick, YouTube.
- `SendTarget` pasa a `enum SendTarget { All, Only(Platform) }`; `fn send_route(target: SendTarget, shown: &[Platform], writable: &[Platform]) -> Vec<Platform>` sustituye a la versión de 4 booleanos (su test `chat_goes_to_youtube_only_when_it_has_a_live_stream` se reescribe con la nueva firma, mismos casos).
- Cabecera: un punto por chat mostrado; selector: «Todos» + una opción por chat mostrado y con escritura.

- [ ] **Step 1: Tests**
```rust
#[test] fn streaming_shows_only_active_destinations() {
    let c = [avail(Twitch, true, true), avail(Kick, true, true), yt(true, false)];
    assert_eq!(shown_chats(&c, true, &[Platform::Twitch, Platform::Kick]), vec![Platform::Twitch, Platform::Kick]);
    assert_eq!(shown_chats(&c, true, &[Platform::Kick]), vec![Platform::Kick]);
}
#[test] fn offline_shows_every_connected_chat_but_youtube_needs_a_live() {
    let c = [avail(Twitch, true, true), avail(Kick, true, false), yt(true, false)];
    assert_eq!(shown_chats(&c, false, &[]), vec![Platform::Twitch, Platform::Kick]);
}
#[test] fn all_sends_only_to_shown_writable_chats() {
    assert_eq!(send_route(SendTarget::All, &[Twitch, Kick], &[Twitch, Kick, YouTube]), vec![Twitch, Kick]);
    assert_eq!(send_route(SendTarget::All, &[Kick], &[Twitch, Kick]), vec![Kick]);
    assert_eq!(send_route(SendTarget::Only(Kick), &[Twitch, Kick], &[Twitch]), vec![], "Kick sin cuenta: no se envía (y se avisa)");
    assert_eq!(send_route(SendTarget::Only(Twitch), &[Kick], &[Twitch, Kick]), vec![Kick], "el elegido ya no se muestra: el que quede");
}
#[gpui::test] fn on_stream_chat_feed_includes_kick(cx) { /* mensajes de Twitch y Kick → engine.set_chat_messages recibe ambos */ }
```
- [ ] **Step 2:** Ejecutar → fallan.
- [ ] **Step 3:** Implementar; `send` envía a cada plataforma de `send_route` (Kick vía `Kick::send_message`); comandos `/…` sólo a Twitch, como hoy. Sin escritura posible en el chat elegido → `Line::Error` «Conecta tu cuenta de Kick en Ajustes → Emisión para escribir».
- [ ] **Step 4:** Tests verdes (incluido el resto de `live_panel`).
- [ ] **Step 5:** Ledger.

### Task 6: Seguidores de Twitch (EventSub)

**Files:**
- Create: `src/twitch/eventsub.rs`; Modify: `src/twitch/api.rs` (`SCOPES`, `subscribe_follows`), `src/twitch/mod.rs`, `src/ui/twitch.rs`, `src/config.rs` (`TwitchAlertEvent::Follow`, `TwitchAlertStyle.follows`), `src/ui/dialogs.rs` (casilla «Nuevos seguidores» en las propiedades de la fuente), `src/engine/compositor/twitch_alerts.rs` (icono `💜`), `src/ui/chat/twitch_alerts.rs`.

**Interfaces:**
- `pub enum EventSubMessage { Welcome { session_id: String, keepalive_secs: u64 }, Keepalive, Follow { user_id: String, user_login: String, user_name: String }, Reconnect { url: String }, Revocation(String), Other }` y `pub fn parse(text: &str) -> anyhow::Result<EventSubMessage>`.
- `pub struct EventSub` con `pub fn start(client: Arc<api::Client>, user_id: String, tx: async_channel::Sender<EventSubStatus>) -> EventSub` (se para al soltarlo); `pub enum EventSubStatus { Follow { login: String, name: String }, MissingScope, Error(String) }`. Reglas de sesión (welcome → suscribir antes de 10 s; keepalive vencido → reconectar; `session_reconnect`; `revocation`; espera creciente): spec §1.
- `impl api::Client { pub fn subscribe_follows(&self, session_id: &str, user_id: &str) -> Result<()> }` (`POST /eventsub/subscriptions`, `condition: {broadcaster_user_id, moderator_user_id}` = `user_id`, `transport: {method: "websocket", session_id}`).
- `TwitchAlertStyle { …, pub follows: bool }` con `#[serde(default = "yes")]` → `true`. `shows(Follow) => self.follows`.
- En `ui::Twitch`: al llegar `Follow`, si el `login` no está en `followed_this_session: HashSet<String>`: `Line::Notice(trf!("{name} te sigue", "{name} started following"))` y `queue_twitch_alerts(vec![(Follow, message)])` con `label: Label { icon: AppIcon::Users, text: tr("¡Nuevo seguidor!", "New follower!"), color: 0xBF94FF }` y texto vacío. `MissingScope` → una `Line::Notice` «Para ver los seguidores, desconecta y vuelve a conectar Twitch en Ajustes → Emisión» (una vez).

- [ ] **Step 1: Tests**
```rust
// eventsub.rs
#[test] fn welcome_gives_session_and_keepalive() { assert!(matches!(parse(r#"{"metadata":{"message_type":"session_welcome"},"payload":{"session":{"id":"S1","keepalive_timeout_seconds":10}}}"#).unwrap(), EventSubMessage::Welcome{ref session_id, keepalive_secs: 10} if session_id == "S1")); }
#[test] fn follow_notification() { let m = parse(r#"{"metadata":{"message_type":"notification","subscription_type":"channel.follow"},"payload":{"event":{"user_id":"9","user_login":"ana","user_name":"Ana"}}}"#).unwrap(); assert!(matches!(m, EventSubMessage::Follow{ref user_login, ..} if user_login == "ana")); }
#[test] fn reconnect_carries_its_url() { /* session_reconnect → Reconnect{url} */ }
// api.rs
#[test] fn scopes_include_followers() { assert!(SCOPES.split_whitespace().any(|s| s == "moderator:read:followers")); assert_eq!(missing_scopes(&old_scopes()), vec!["moderator:read:followers"]); }
// config.rs
#[test] fn old_alert_sources_show_follows() { let s: TwitchAlertStyle = serde_json::from_str(r#"{"size":40.0}"#).unwrap(); assert!(s.follows && s.shows(TwitchAlertEvent::Follow)); }
// ui (live_panel tests, como twitch_subscriptions_show_one_alert_at_a_time)
#[gpui::test] fn a_follow_shows_an_alert_and_a_chat_line_once(cx) { /* dos Follow{login:"ana"} → una Line::Notice con "Ana" y una sola alerta con título "¡Nuevo seguidor!" */ }
#[gpui::test] fn follows_off_in_the_source_shows_no_alert(cx) { /* follows=false → línea sí, alerta no */ }
#[gpui::test] fn an_old_twitch_login_asks_to_reconnect_for_follows(cx) { /* EventSubStatus::MissingScope dos veces → un solo aviso; el chat de Twitch sigue conectado */ }
```
- [ ] **Step 2:** Ejecutar → no compila.
- [ ] **Step 3:** Implementar (`ui::Twitch` arranca `EventSub` cuando hay `user` y no está `expired`, y lo suelta al desconectar).
- [ ] **Step 4:** Tests verdes. `#[ignore]` `eventsub_welcome_arrives` (conecta y espera `Welcome`); ejecutarlo a mano.
- [ ] **Step 5:** Ledger.

### Task 7: Información del stream en todas las plataformas

**Files:**
- Modify: `src/ui/live_panel.rs` (pestaña y formulario), `src/ui/twitch.rs` (sin cambios de API), `src/ui/kick.rs` (`save_channel`), `src/ui/youtube.rs` + `src/youtube/api.rs` (`update_title`), `src/youtube/chat.rs` (`Status::Live { id: String, title: String }`).

**Interfaces:**
- `fn info_targets(connected: &[Platform], active: &[Platform], youtube_live: bool) -> Vec<(Platform, bool /*marcada*/)>` — Twitch y Kick si conectados; YouTube sólo con directo; marcadas las que están en `active` (o todas si `active` está vacío).
- `fn kick_category<'a>(name: &str, found: &'a [kick::api::Category]) -> Option<&'a kick::api::Category>` — igualdad sin mayúsculas, después de `trim`.
- `pub fn update_title(&self, broadcast_id: &str, title: &str) -> Result<()>` en `youtube::api` (lee el `snippet`, cambia `title`, `PUT /liveBroadcasts?part=snippet` conservando `scheduledStartTime`); pura: `fn retitled_snippet(snippet: &Value, title: &str) -> Value`.
- `Kick::save_channel(&mut self, title: String, category_name: Option<String>, tags: Vec<String>, cx)`: busca la categoría por nombre (Task 3 `search_categories` + `kick_category`); sin coincidencia → actualiza título y etiquetas y avisa «Kick no tiene la categoría {name}».
- La pestaña se muestra si hay alguna cuenta conectada; «Guardar» informa por plataforma en una línea («Twitch ✓ · Kick ✓ · YouTube: …»). Sin Twitch, la búsqueda de categorías usa `kick::api::Client::search_categories`.

- [ ] **Step 1: Tests**
```rust
#[test] fn info_targets_follow_accounts_and_destinations() {
    assert_eq!(info_targets(&[Twitch, Kick], &[Twitch, Kick], false), vec![(Twitch, true), (Kick, true)]);
    assert_eq!(info_targets(&[Twitch, Kick, YouTube], &[Kick], true), vec![(Twitch, false), (Kick, true), (YouTube, false)]);
    assert_eq!(info_targets(&[Twitch, YouTube], &[], false), vec![(Twitch, true)]);
}
#[test] fn kick_category_matches_by_name_ignoring_case() { let f = [cat(1,"Fortnite"), cat(2,"Just Chatting")]; assert_eq!(kick_category(" fortnite ", &f).map(|c| c.id), Some(1)); assert!(kick_category("Valorant", &f).is_none()); }
#[test] fn retitled_snippet_keeps_the_rest() { let s = json!({"title":"a","scheduledStartTime":"2026-12-11T20:00:00Z","description":"d"}); let r = retitled_snippet(&s, "b"); assert_eq!(r["title"], "b"); assert_eq!(r["scheduledStartTime"], s["scheduledStartTime"]); assert_eq!(r["description"], "d"); }
#[gpui::test] fn stream_info_tab_shows_with_only_kick_connected(cx) { /* sin Twitch, con config.kick → la pestaña "Información del stream" existe y «Aplicar en» tiene sólo Kick */ }
```
- [ ] **Step 2:** Ejecutar → fallan.
- [ ] **Step 3:** Implementar.
- [ ] **Step 4:** Tests verdes.
- [ ] **Step 5:** Ledger.

### Task 8: Novedades, batería completa, Windows y prueba con el usuario

**Files:**
- Modify: `src/ui/whats_new.rs` (0.5.0: «Seguidores de Twitch», «Chat de Kick», «Título y categoría en todas las plataformas», «Audio de juegos sin cortes»), test `news_for_0_5_0_tell_about_kick_and_followers`.

- [ ] **Step 1:** Test de novedades (que los textos nombren Kick y seguidores) → rojo → implementar → verde.
- [ ] **Step 2:** Batería completa (`cargo test --workspace`) y comprobación para Windows: 0 errores, 0 avisos.
- [ ] **Step 3:** `./scripts/package-deb.sh`; `sha256sum -c`.
- [ ] **Step 4: Con el usuario (fuera de directo):** registrar su app en Kick con la vuelta `http://localhost:51847/callback` y los permisos de Global Constraints; conectar; enviar un mensaje a Kick; cambiar título/categoría en Twitch + Kick; reconectar Twitch y comprobar una alerta de seguidor (o la de prueba). Si Kick rechaza la vuelta con puerto, volver al diseño (spec).
- [ ] **Step 5:** Ledger.
