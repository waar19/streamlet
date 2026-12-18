//! Lectura del chat de un canal de Kick por su canal en tiempo real (el mismo
//! que usa su web): no necesita cuenta.
//!
//! 1. `kick.com/api/v2/channels/{slug}` da el id del canal y el de su chat.
//! 2. `web.kick.com/api/v1/realtime/channels/{id}/chat/connection` da la URL wss.
//! 3. `web.kick.com/api/v1/realtime/auth/connection` da un token de sesión.
//! 4. Se conecta (Centrifugo) y se suscribe a `chatrooms.{chat}.v2`.

use super::BROWSER_UA;
use crate::i18n::tr;
use crate::twitch::http::{self, Body};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const ORIGIN: (&str, &str) = ("Origin", "https://kick.com");
const UA: (&str, &str) = ("User-Agent", BROWSER_UA);
/// Cada cuánto se mira si hay que parar mientras no llega nada.
const POLL: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Antes de que caduque la sesión, se abre otra.
const RENEW_BEFORE: Duration = Duration::from_secs(60);
/// Kick manda un ping cada 25 s: tanto tiempo sin recibir nada es una
/// conexión muerta que no llegó a cerrarse (sin esto, el chat se queda
/// callado para siempre sin ningún aviso).
const SILENCE: Duration = Duration::from_secs(75);

/// ¿Lleva la conexión demasiado tiempo sin recibir nada?
fn silent(last_received: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_received) > SILENCE
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel {
    pub id: u64,
    pub chatroom_id: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KickMessage {
    pub id: String,
    pub user_id: u64,
    pub username: String,
    pub color: Option<u32>,
    /// Sin los `[emote:…]`: en su lugar, el nombre del emote.
    pub content: String,
    /// Qué parte de `content` (en bytes) es cada emote, con su id.
    pub emotes: Vec<(Range<usize>, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FeedEvent {
    Message(KickMessage),
    /// Id del mensaje borrado.
    Deleted(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    /// Hay que contestar con otro `{}`.
    Ping,
    Connected { ttl_secs: u64 },
    /// Kick aceptó la suscripción al chat: desde aquí llegan los mensajes.
    Subscribed,
    /// Kick rechazó la conexión o la suscripción (su mensaje).
    Failed(String),
    Event(FeedEvent),
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FeedStatus {
    Connecting,
    Connected,
    Event(FeedEvent),
    Error(String),
}

/// El canal en la respuesta de `kick.com/api/v2/channels/{slug}`.
pub fn parse_channel(body: &[u8]) -> Result<Channel> {
    let unexpected = || anyhow!(tr("Kick no devolvió el canal (puede que haya cambiado su web)", "Kick didn't return the channel (it may have changed its site)"));
    let value: Value = serde_json::from_slice(body).map_err(|_| unexpected())?;
    let id = value["id"].as_u64().ok_or_else(unexpected)?;
    let chatroom_id = value["chatroom"]["id"].as_u64().ok_or_else(unexpected)?;
    Ok(Channel { id, chatroom_id })
}

/// Las líneas de un mensaje del canal en tiempo real (puede traer varias).
pub fn parse_frame(text: &str) -> Vec<Frame> {
    text.lines().filter(|line| !line.trim().is_empty()).map(|line| parse_line(line.trim())).collect()
}

fn parse_line(line: &str) -> Frame {
    if line == "{}" {
        return Frame::Ping;
    }
    let Ok(value) = serde_json::from_str::<Value>(line) else { return Frame::Other };
    if value["error"].is_object() {
        let message = value["error"]["message"].as_str().unwrap_or("?");
        let code = value["error"]["code"].as_u64().unwrap_or(0);
        return Frame::Failed(trf!("Kick rechazó el chat: {message} ({code})", "Kick refused the chat: {message} ({code})"));
    }
    if let Some(ttl) = value["connect"]["ttl"].as_u64() {
        return Frame::Connected { ttl_secs: ttl };
    }
    if value["subscribe"].is_object() {
        return Frame::Subscribed;
    }
    let data = &value["push"]["pub"]["data"];
    let Some(event) = data["event"].as_str() else { return Frame::Other };
    // El evento trae sus datos como texto JSON (herencia de Pusher).
    let payload: Value = match &data["data"] {
        Value::String(text) => serde_json::from_str(text).unwrap_or(Value::Null),
        other => other.clone(),
    };
    match event {
        "App\\Events\\ChatMessageEvent" => parse_message(&payload).map_or(Frame::Other, |m| Frame::Event(FeedEvent::Message(m))),
        "App\\Events\\MessageDeletedEvent" => payload["message"]["id"]
            .as_str()
            .or(payload["id"].as_str())
            .map_or(Frame::Other, |id| Frame::Event(FeedEvent::Deleted(id.to_string()))),
        _ => Frame::Other,
    }
}

fn parse_message(payload: &Value) -> Option<KickMessage> {
    let sender = &payload["sender"];
    let (content, emotes) = split_emotes(payload["content"].as_str()?);
    let color = sender["identity"]["color"].as_str().and_then(|c| u32::from_str_radix(c.trim_start_matches('#'), 16).ok());
    Some(KickMessage {
        id: payload["id"].as_str()?.to_string(),
        user_id: sender["id"].as_u64()?,
        username: sender["username"].as_str()?.to_string(),
        color,
        content,
        emotes,
    })
}

/// `[emote:ID:nombre]` → `nombre`, con su rango en bytes y su id.
pub fn split_emotes(content: &str) -> (String, Vec<(Range<usize>, String)>) {
    const OPEN: &str = "[emote:";
    let mut text = String::with_capacity(content.len());
    let mut emotes = Vec::new();
    let mut rest = content;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let parsed = after.find(']').and_then(|end| {
            let (id, name) = after[..end].split_once(':')?;
            let valid = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && !name.is_empty();
            valid.then_some((id, name, end))
        });
        match parsed {
            Some((id, name, end)) => {
                text.push_str(&rest[..start]);
                let at = text.len();
                text.push_str(name);
                emotes.push((at..text.len(), id.to_string()));
                rest = &after[end + 1..];
            }
            None => {
                text.push_str(&rest[..start + OPEN.len()]);
                rest = after;
            }
        }
    }
    text.push_str(rest);
    (text, emotes)
}

/// Lee el chat de un canal en su hilo; para al soltarlo.
pub struct Feed {
    stop: Arc<AtomicBool>,
}

impl Feed {
    /// Un feed que no lee nada (para las pruebas de la interfaz).
    #[cfg(test)]
    pub fn idle() -> Feed {
        Feed { stop: Arc::new(AtomicBool::new(true)) }
    }

    pub fn start(slug: String, tx: async_channel::Sender<FeedStatus>) -> Feed {
        let stop = Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        let spawned = std::thread::Builder::new().name("kick-chat".into()).spawn(move || run(&slug, &tx, &running));
        if let Err(e) = spawned {
            log::error!("Kick: no se pudo crear el hilo del chat: {e}");
        }
        Feed { stop }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Conecta, lee y vuelve a conectar con espera creciente hasta que se pare.
fn run(slug: &str, tx: &async_channel::Sender<FeedStatus>, stop: &AtomicBool) {
    let mut backoff = Duration::from_secs(1);
    let mut recovering = false;
    while !stop.load(Ordering::Relaxed) {
        if tx.send_blocking(FeedStatus::Connecting).is_err() {
            return;
        }
        let mut connected = false;
        match session(slug, tx, stop, &mut connected, recovering) {
            // Sesión caducada o parada: se abre otra enseguida.
            Ok(()) => {
                backoff = Duration::from_secs(1);
                recovering = false;
            }
            Err(e) => {
                recovering = true;
                log::warn!("Kick ({slug}): {e:#}");
                if tx.send_blocking(FeedStatus::Error(format!("{e:#}"))).is_err() {
                    return;
                }
                let (wait, next) = crate::ws::retry_delay(backoff, connected, MAX_BACKOFF);
                backoff = next;
                let until = Instant::now() + wait;
                while Instant::now() < until && !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        }
    }
}

fn post_json(url: &str, body: &Value) -> Result<Value> {
    let response = http::request("POST", url, &[UA, ORIGIN], Body::Json(body))?;
    if !response.ok() {
        bail!("{}", trf!("Kick respondió {} ({url})", "Kick answered {} ({url})", response.status));
    }
    response.json()
}

/// Una conexión: vuelve con `Ok` cuando la sesión está por caducar o se para.
fn session(slug: &str, tx: &async_channel::Sender<FeedStatus>, stop: &AtomicBool, connected: &mut bool, recovering: bool) -> Result<()> {
    let response = http::request("GET", &format!("https://kick.com/api/v2/channels/{}", http::encode(slug)), &[UA], Body::None)?;
    if response.status == 404 {
        bail!("{}", trf!("El canal de Kick «{slug}» no existe", "The Kick channel “{slug}” doesn't exist"));
    }
    let channel = parse_channel(&response.body)?;
    let client = client_id();
    let caps = serde_json::json!({
        "client": {"id": client, "type": "web"},
        "capabilities": {"accepted_providers": [{"provider": "centrifugo"}]},
    });
    let connection = post_json(&format!("https://web.kick.com/api/v1/realtime/channels/{}/chat/connection", channel.id), &caps)?;
    let url = connection["data"]["connections"][0]["credentials"]["url"]
        .as_str()
        .ok_or_else(|| anyhow!(tr("Kick no devolvió dónde conectar al chat", "Kick didn't say where to connect to the chat")))?;
    let auth = post_json("https://web.kick.com/api/v1/realtime/auth/connection", &serde_json::json!({"client_id": client}))?;
    let token = auth["data"]["token"].as_str().ok_or_else(|| anyhow!(tr("Kick no dio acceso al chat", "Kick didn't grant access to the chat")))?;

    let mut socket = crate::ws::connect(url, &[UA, ORIGIN], Duration::from_secs(15))?;
    socket.get_ref().sock.set_read_timeout(Some(POLL)).context("socket")?;
    socket.send(text(serde_json::json!({"id": 1, "connect": {"token": token, "name": "js"}})))?;
    socket.send(text(serde_json::json!({"id": 2, "subscribe": {"channel": format!("chatrooms.{}.v2", channel.chatroom_id)}})))?;

    let mut renew_at: Option<Instant> = None;
    let mut last_received = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            socket.close(None).ok();
            return Ok(());
        }
        if renew_at.is_some_and(|at| Instant::now() >= at) {
            log::debug!("Kick ({slug}): la sesión caduca; se abre otra");
            socket.close(None).ok();
            return Ok(());
        }
        let message = match socket.read() {
            Ok(message) => {
                last_received = Instant::now();
                message
            }
            Err(e) if crate::ws::is_timeout(&e) => {
                if silent(last_received, Instant::now()) {
                    socket.close(None).ok();
                    bail!("{}", tr("Kick dejó de responder (chat)", "Kick stopped responding (chat)"));
                }
                continue;
            }
            Err(e) => return Err(e).context(tr("Se cortó el chat de Kick", "The Kick chat connection dropped")),
        };
        let tungstenite::Message::Text(body) = message else { continue };
        for frame in parse_frame(body.as_str()) {
            match frame {
                Frame::Ping => socket.send(tungstenite::Message::text("{}"))?,
                Frame::Connected { ttl_secs } => renew_at = Some(Instant::now() + renew_after(ttl_secs)),
                // «Conectado» sólo cuando de verdad van a llegar mensajes.
                Frame::Subscribed => {
                    if recovering && !*connected {
                        log::info!("Kick ({slug}): chat reconectado");
                    }
                    *connected = true;
                    if tx.send_blocking(FeedStatus::Connected).is_err() {
                        return Ok(());
                    }
                }
                Frame::Failed(message) => {
                    socket.close(None).ok();
                    bail!("{message}");
                }
                Frame::Event(event) => {
                    if tx.send_blocking(FeedStatus::Event(event)).is_err() {
                        return Ok(());
                    }
                }
                Frame::Other => {}
            }
        }
    }
}

/// Cuándo renovar la conexión según su ttl: un minuto antes, entre 1 minuto
/// y 1 día (un ttl raro de Kick no debe reconectar sin parar ni desbordar).
fn renew_after(ttl_secs: u64) -> Duration {
    Duration::from_secs(ttl_secs.clamp(120, 86_400)) - RENEW_BEFORE
}

fn text(value: Value) -> tungstenite::Message {
    tungstenite::Message::text(value.to_string())
}

/// Id de cliente al estilo de la web (UUID v4).
fn client_id() -> String {
    let mut b = crate::youtube::pkce::random_bytes::<16>();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

pub fn emote_url(id: &str) -> String {
    format!("https://files.kick.com/emotes/{id}/fullsize")
}

#[cfg(test)]
mod tests {
    /// Kick manda un ping cada 25 s: más de un minuto sin nada es una
    /// conexión muerta que no se cerró, y el chat se vuelve a abrir.
    #[test]
    fn a_silent_chat_is_reconnected() {
        use super::{SILENCE, silent};
        use std::time::{Duration, Instant};
        let t = Instant::now();
        assert!(!silent(t, t + Duration::from_secs(60)), "dos pings perdidos no bastan");
        assert!(silent(t, t + Duration::from_secs(76)));
        assert!(SILENCE >= Duration::from_secs(50) && SILENCE <= Duration::from_secs(90));
    }

    #[test]
    fn odd_ttls_neither_hammer_nor_overflow() {
        assert_eq!(renew_after(2700), Duration::from_secs(2640), "lo normal: un minuto antes");
        assert_eq!(renew_after(10), Duration::from_secs(60), "un ttl corto no reconecta sin parar");
        assert_eq!(renew_after(u64::MAX), Duration::from_secs(86_400 - 60), "uno enorme no desborda");
    }

    use super::*;

    #[test]
    fn channel_from_kick_json() {
        let c = parse_channel(br#"{"id":668,"slug":"xqc","chatroom":{"id":669}}"#).unwrap();
        assert_eq!((c.id, c.chatroom_id), (668, 669));
    }

    #[test]
    fn cloudflare_page_is_a_readable_error() {
        let e = parse_channel(b"<!DOCTYPE html><title>Just a moment...</title>").unwrap_err();
        assert!(format!("{e:#}").contains("Kick"), "{e:#}");
        assert!(parse_channel(br#"{"id":1}"#).is_err());
    }

    /// Una trama real (recortada) del canal xqc.
    #[test]
    fn chat_message_frame() {
        let f = parse_frame(
            r##"{"push":{"channel":"chatrooms.668.v2","pub":{"data":{"event":"App\\Events\\ChatMessageEvent","data":"{\"id\":\"a1\",\"chatroom_id\":668,\"content\":\"hola [emote:37226:KEKW]\",\"type\":\"message\",\"sender\":{\"id\":7,\"username\":\"pepe\",\"slug\":\"pepe\",\"identity\":{\"color\":\"#FF0000\",\"badges\":[]}}}"},"tags":{"event":"App\\Events\\ChatMessageEvent"}}}}"##,
        );
        let [Frame::Event(FeedEvent::Message(m))] = &f[..] else { panic!("{f:?}") };
        assert_eq!((m.id.as_str(), m.user_id, m.username.as_str()), ("a1", 7, "pepe"));
        assert_eq!((m.content.as_str(), m.color), ("hola KEKW", Some(0xFF0000)));
        assert_eq!(m.emotes, vec![(5..9, "37226".to_string())]);
    }

    #[test]
    fn deleted_message_frame() {
        let f = parse_frame(
            r#"{"push":{"channel":"chatrooms.668.v2","pub":{"data":{"event":"App\\Events\\MessageDeletedEvent","data":"{\"id\":\"x\",\"message\":{\"id\":\"a1\"}}"}}}}"#,
        );
        assert_eq!(f, vec![Frame::Event(FeedEvent::Deleted("a1".into()))]);
    }

    #[test]
    fn ping_and_connect_frames() {
        let f = parse_frame("{}\n{\"id\":1,\"connect\":{\"client\":\"c\",\"ttl\":2700,\"ping\":25,\"pong\":true}}");
        assert_eq!(f, vec![Frame::Ping, Frame::Connected { ttl_secs: 2700 }]);
        assert_eq!(parse_frame("{\"id\":2,\"subscribe\":{}}"), vec![Frame::Subscribed]);
        assert_eq!(parse_frame("no es json"), vec![Frame::Other]);
    }

    /// Una suscripción rechazada no puede quedarse en «Conectado» sin mensajes.
    #[test]
    fn a_rejected_subscription_is_an_error() {
        let f = parse_frame("{\"id\":2,\"error\":{\"code\":103,\"message\":\"permission denied\"}}");
        let [Frame::Failed(message)] = &f[..] else { panic!("{f:?}") };
        assert!(message.contains("permission denied"), "{message}");
        let f = parse_frame("{\"id\":1,\"error\":{\"code\":109,\"message\":\"token expired\"}}");
        assert!(matches!(&f[..], [Frame::Failed(m)] if m.contains("token expired")), "{f:?}");
    }

    #[test]
    fn emotes_at_edges_and_multibyte_text() {
        let (t, e) = split_emotes("[emote:1:a]ñandú[emote:2:bb]");
        assert_eq!(t, "añandúbb");
        assert_eq!(e, vec![(0..1, "1".into()), (8..10, "2".into())]);
        assert_eq!(split_emotes(""), (String::new(), vec![]));
        assert_eq!(split_emotes("[emote:roto"), ("[emote:roto".into(), vec![]));
        assert_eq!(split_emotes("[emote::x] y"), ("[emote::x] y".into(), vec![]));
    }

    /// `cargo test -- --ignored feed_reads_a_live_channel` (necesita red y un
    /// canal con chat activo).
    #[test]
    #[ignore]
    fn feed_reads_a_live_channel() {
        let (tx, rx) = async_channel::unbounded();
        let _feed = Feed::start("xqc".into(), tx);
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            if let Ok(status) = rx.try_recv() {
                if matches!(status, FeedStatus::Event(FeedEvent::Message(_))) {
                    return;
                }
                seen.push(status);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("sin mensajes: {seen:?}");
    }
}
