//! EventSub de Twitch por WebSocket: los nuevos seguidores del canal
//! (`channel.follow` v2, permiso `moderator:read:followers`).

use super::api;
use crate::i18n::tr;
use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const URL: &str = "wss://eventsub.wss.twitch.tv/ws";

#[derive(Clone, Debug, PartialEq)]
pub enum EventSubMessage {
    Welcome { session_id: String, keepalive_secs: u64 },
    Keepalive,
    Follow { user_id: String, user_login: String, user_name: String },
    /// Twitch pide pasar a otra conexión (las suscripciones se conservan).
    Reconnect { url: String },
    /// Twitch anuló la suscripción (motivo).
    Revocation(String),
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EventSubStatus {
    Follow { login: String, name: String },
    /// El token no tiene `moderator:read:followers`: hay que volver a conectar.
    MissingScope,
    /// La sesión de Twitch caducó: no se reintenta, hay que volver a conectar.
    Expired,
    Error(String),
}

/// Qué se avisa tras un error y si se deja de reintentar.
fn after_error(e: anyhow::Error) -> (EventSubStatus, bool) {
    if api::needs_login(&e) {
        (EventSubStatus::Expired, true)
    } else {
        (EventSubStatus::Error(format!("{e:#}")), false)
    }
}

pub fn parse(text: &str) -> Result<EventSubMessage> {
    let value: Value = serde_json::from_str(text).context("EventSub")?;
    let payload = &value["payload"];
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    Ok(match value["metadata"]["message_type"].as_str().unwrap_or_default() {
        "session_welcome" => EventSubMessage::Welcome {
            session_id: text(&payload["session"]["id"]),
            keepalive_secs: payload["session"]["keepalive_timeout_seconds"].as_u64().unwrap_or(10),
        },
        "session_keepalive" => EventSubMessage::Keepalive,
        "session_reconnect" => EventSubMessage::Reconnect { url: text(&payload["session"]["reconnect_url"]) },
        "revocation" => EventSubMessage::Revocation(text(&payload["subscription"]["status"])),
        "notification" if value["metadata"]["subscription_type"] == "channel.follow" => {
            let event = &payload["event"];
            EventSubMessage::Follow {
                user_id: text(&event["user_id"]),
                user_login: text(&event["user_login"]),
                user_name: text(&event["user_name"]),
            }
        }
        _ => EventSubMessage::Other,
    })
}

/// Se para al soltarlo.
pub struct EventSub {
    stop: Arc<AtomicBool>,
}

impl EventSub {
    pub fn start(client: Arc<api::Client>, user_id: String, tx: async_channel::Sender<EventSubStatus>) -> EventSub {
        let stop = Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        let spawned = std::thread::Builder::new().name("twitch-eventsub".into()).spawn(move || run(&client, &user_id, &tx, &running));
        if let Err(e) = spawned {
            log::error!("EventSub: no se pudo crear el hilo: {e}");
        }
        EventSub { stop }
    }
}

impl Drop for EventSub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

const POLL: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(120);

/// Cómo terminó una conexión.
#[derive(Debug, PartialEq)]
enum End {
    Stop,
    /// Pasar a esta URL sin volver a suscribirse.
    Reconnect(String),
    /// Sin permiso: no tiene sentido reintentar.
    Forbidden,
}

fn run(client: &api::Client, user_id: &str, tx: &async_channel::Sender<EventSubStatus>, stop: &AtomicBool) {
    let mut backoff = Duration::from_secs(1);
    let mut url = URL.to_string();
    while !stop.load(Ordering::Relaxed) {
        let mut connected = false;
        match session(client, user_id, &url, tx, stop, &mut connected) {
            Ok(End::Stop) => return,
            Ok(End::Forbidden) => {
                let _ = tx.send_blocking(EventSubStatus::MissingScope);
                return;
            }
            Ok(End::Reconnect(next)) => {
                url = next;
                backoff = Duration::from_secs(1);
                continue;
            }
            Err(e) => {
                log::warn!("EventSub: {e:#}");
                let (status, stop) = after_error(e);
                if tx.send_blocking(status).is_err() || stop {
                    return;
                }
            }
        }
        url = URL.to_string();
        let (wait, next) = crate::ws::retry_delay(backoff, connected, MAX_BACKOFF);
        backoff = next;
        let until = Instant::now() + wait;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// Cómo sigue tras anular Twitch la suscripción. Sólo `moderator_removed` es
/// cosa de permisos; las caídas de entrega y lo desconocido se reintentan.
fn revocation_end(reason: &str) -> Result<End> {
    match reason {
        "moderator_removed" => Ok(End::Forbidden),
        "authorization_revoked" | "user_removed" | "version_removed" => Ok(End::Stop),
        _ => Err(anyhow!("{}", trf!("Twitch anuló la suscripción ({reason})", "Twitch revoked the subscription ({reason})"))),
    }
}

fn session(
    client: &api::Client,
    user_id: &str,
    url: &str,
    tx: &async_channel::Sender<EventSubStatus>,
    stop: &AtomicBool,
    connected: &mut bool,
) -> Result<End> {
    let mut socket = crate::ws::connect(url, &[], Duration::from_secs(15))?;
    socket.get_ref().sock.set_read_timeout(Some(POLL)).context("socket")?;
    // Hasta el primer mensaje, Twitch da 10 s.
    let mut keepalive = Duration::from_secs(10);
    let mut last = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            socket.close(None).ok();
            return Ok(End::Stop);
        }
        if last.elapsed() > keepalive + Duration::from_secs(5) {
            return Err(anyhow!(tr("Twitch dejó de responder (EventSub)", "Twitch stopped answering (EventSub)")));
        }
        let message = match socket.read() {
            Ok(message) => message,
            Err(e) if crate::ws::is_timeout(&e) => continue,
            Err(e) => return Err(e).context(tr("Se cortó la conexión de EventSub", "The EventSub connection dropped")),
        };
        last = Instant::now();
        let tungstenite::Message::Text(body) = message else { continue };
        match parse(body.as_str()) {
            Ok(EventSubMessage::Welcome { session_id, keepalive_secs }) => {
                keepalive = Duration::from_secs(keepalive_secs.clamp(10, 600));
                // También tras `session_reconnect`: si la suscripción sigue, Twitch responde 409.
                match client.subscribe_follows(&session_id, user_id) {
                    Ok(()) => *connected = true,
                    Err(e) if e.downcast_ref::<api::MissingFollowScope>().is_some() => return Ok(End::Forbidden),
                    Err(e) => return Err(e),
                }
            }
            Ok(EventSubMessage::Follow { user_login, user_name, .. }) => {
                if tx.send_blocking(EventSubStatus::Follow { login: user_login, name: user_name }).is_err() {
                    return Ok(End::Stop);
                }
            }
            Ok(EventSubMessage::Reconnect { url }) if !url.is_empty() => return Ok(End::Reconnect(url)),
            Ok(EventSubMessage::Revocation(reason)) => {
                log::warn!("EventSub: suscripción anulada ({reason})");
                return revocation_end(&reason);
            }
            Ok(_) => {}
            Err(e) => log::debug!("EventSub: mensaje inesperado: {e:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    /// Sólo una anulación por permisos pide volver a conectar para seguidores.
    #[test]
    fn each_revocation_reason_ends_as_it_should() {
        assert_eq!(revocation_end("moderator_removed").unwrap(), End::Forbidden);
        assert_eq!(revocation_end("authorization_revoked").unwrap(), End::Stop);
        assert_eq!(revocation_end("user_removed").unwrap(), End::Stop);
        assert_eq!(revocation_end("version_removed").unwrap(), End::Stop);
        assert!(revocation_end("notification_failures_exceeded").is_err(), "se reintenta");
        assert!(revocation_end("algo_nuevo").is_err(), "lo desconocido se reintenta, sin culpar a los permisos");
    }

    #[test]
    fn an_expired_session_ends_eventsub_instead_of_retrying() {
        let (status, stop) = after_error(api::NeedsLogin.into());
        assert_eq!(status, EventSubStatus::Expired);
        assert!(stop);
        let (status, stop) = after_error(anyhow::anyhow!("se cortó la red"));
        assert!(matches!(status, EventSubStatus::Error(_)));
        assert!(!stop, "un corte de red se reintenta");
    }

    use super::*;

    #[test]
    fn welcome_gives_session_and_keepalive() {
        let m = parse(r#"{"metadata":{"message_id":"1","message_type":"session_welcome","message_timestamp":"x"},"payload":{"session":{"id":"S1","status":"connected","keepalive_timeout_seconds":10,"reconnect_url":null}}}"#).unwrap();
        assert_eq!(m, EventSubMessage::Welcome { session_id: "S1".into(), keepalive_secs: 10 });
        assert_eq!(parse(r#"{"metadata":{"message_type":"session_keepalive"},"payload":{}}"#).unwrap(), EventSubMessage::Keepalive);
    }

    #[test]
    fn follow_notification() {
        let m = parse(r#"{"metadata":{"message_type":"notification","subscription_type":"channel.follow","subscription_version":"2"},"payload":{"subscription":{"type":"channel.follow"},"event":{"user_id":"9","user_login":"ana","user_name":"Ana","broadcaster_user_id":"1","followed_at":"2026-12-11T00:00:00Z"}}}"#).unwrap();
        assert_eq!(m, EventSubMessage::Follow { user_id: "9".into(), user_login: "ana".into(), user_name: "Ana".into() });
    }

    #[test]
    fn reconnect_and_revocation() {
        let m = parse(r#"{"metadata":{"message_type":"session_reconnect"},"payload":{"session":{"id":"S1","reconnect_url":"wss://eventsub.wss.twitch.tv/ws?x=1"}}}"#).unwrap();
        assert_eq!(m, EventSubMessage::Reconnect { url: "wss://eventsub.wss.twitch.tv/ws?x=1".into() });
        let m = parse(r#"{"metadata":{"message_type":"revocation"},"payload":{"subscription":{"status":"authorization_revoked"}}}"#).unwrap();
        assert_eq!(m, EventSubMessage::Revocation("authorization_revoked".into()));
        assert_eq!(parse(r#"{"metadata":{"message_type":"notification","subscription_type":"channel.update"},"payload":{}}"#).unwrap(), EventSubMessage::Other);
        assert!(parse("no es json").is_err());
    }

    #[test]
    fn subscribing_again_is_not_an_error() {
        assert!(api::follow_subscribe_result(202, "").is_ok());
        assert!(api::follow_subscribe_result(409, "subscription already exists").is_ok(), "ya suscrito tras reconectar");
        let e = api::follow_subscribe_result(403, "subscription missing proper authorization").unwrap_err();
        assert!(e.downcast_ref::<api::MissingFollowScope>().is_some());
        let e = api::follow_subscribe_result(401, "Missing scope: moderator:read:followers").unwrap_err();
        assert!(e.downcast_ref::<api::MissingFollowScope>().is_some());
        let e = api::follow_subscribe_result(500, "boom").unwrap_err();
        assert!(e.downcast_ref::<api::MissingFollowScope>().is_none());
    }

    #[test]
    fn follow_subscription_asks_for_v2_as_moderator() {
        let body = api::follow_subscription("S1", "42");
        assert_eq!(body["type"], "channel.follow");
        assert_eq!(body["version"], "2");
        assert_eq!(body["condition"]["broadcaster_user_id"], "42");
        assert_eq!(body["condition"]["moderator_user_id"], "42");
        assert_eq!(body["transport"]["method"], "websocket");
        assert_eq!(body["transport"]["session_id"], "S1");
    }
}
