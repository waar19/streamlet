//! Cliente WebSocket (wss) sobre el mismo TLS que el resto de la app:
//! EventSub de Twitch y el canal en tiempo real de Kick.

use crate::i18n::tr;
use anyhow::{Context, Result, anyhow, bail};
use std::time::Duration;
use tungstenite::client::IntoClientRequest;

pub type Socket = tungstenite::WebSocket<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>>;

/// `wss://host[:puerto]/ruta` → (host, puerto).
fn split_wss(url: &str) -> Result<(&str, u16)> {
    let rest = url.strip_prefix("wss://").ok_or_else(|| anyhow!(tr("Sólo se admiten URLs wss", "Only wss URLs are supported")))?;
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().context(tr("Puerto inválido", "Invalid port"))?),
        None => (authority, 443),
    };
    if host.is_empty() {
        bail!("{}", tr("URL sin servidor", "URL without a server"));
    }
    Ok((host, port))
}

/// Abre la conexión y hace el saludo WebSocket; `headers` va en la petición
/// (Kick pide `Origin` y un `User-Agent` de navegador).
pub fn connect(url: &str, headers: &[(&str, &str)], timeout: Duration) -> Result<Socket> {
    let (host, port) = split_wss(url)?;
    let mut request = url.into_client_request().context(tr("URL de WebSocket inválida", "Invalid WebSocket URL"))?;
    for (name, value) in headers {
        let name = tungstenite::http::HeaderName::try_from(*name).context(tr("Cabecera inválida", "Invalid header"))?;
        let value = tungstenite::http::HeaderValue::try_from(*value).context(tr("Cabecera inválida", "Invalid header"))?;
        request.headers_mut().insert(name, value);
    }
    let stream = crate::twitch::http::tls_connect(host, port, timeout)?;
    let (socket, response) = tungstenite::client(request, stream).map_err(|e| match e {
        tungstenite::HandshakeError::Failure(tungstenite::Error::Http(response)) => {
            anyhow!(trf!("{host} rechazó la conexión ({})", "{host} refused the connection ({})", response.status()))
        }
        tungstenite::HandshakeError::Failure(e) => anyhow!(trf!("No se pudo abrir {host}: {e}", "Could not open {host}: {e}")),
        tungstenite::HandshakeError::Interrupted(_) => anyhow!(trf!("{host} no respondió a tiempo", "{host} didn't answer in time")),
    })?;
    log::debug!("WebSocket {host}: {}", response.status());
    Ok(socket)
}

/// Un `read` que vuelve sin datos por el tiempo de espera del socket: no es
/// un error, la conexión sigue.
/// Cuánto esperar antes de reintentar y la espera siguiente. Si la conexión
/// llegó a funcionar, el corte es nuevo: se vuelve a empezar desde 1 s.
pub fn retry_delay(backoff: Duration, connected: bool, max: Duration) -> (Duration, Duration) {
    let wait = if connected { Duration::from_secs(1) } else { backoff.min(max) };
    (wait, (wait * 2).min(max))
}

pub fn is_timeout(error: &tungstenite::Error) -> bool {
    matches!(error, tungstenite::Error::Io(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut))
}

#[cfg(test)]
mod tests {
    #[test]
    fn backoff_restarts_after_a_good_connection() {
        use super::retry_delay;
        use std::time::Duration;
        let max = Duration::from_secs(60);
        // Fallando sin llegar a conectar, cada espera dobla la anterior.
        assert_eq!(retry_delay(Duration::from_secs(8), false, max), (Duration::from_secs(8), Duration::from_secs(16)));
        assert_eq!(retry_delay(Duration::from_secs(60), false, max), (Duration::from_secs(60), max));
        // Si la conexión llegó a funcionar, se vuelve a empezar desde 1 s.
        assert_eq!(retry_delay(Duration::from_secs(60), true, max), (Duration::from_secs(1), Duration::from_secs(2)));
    }
    use super::*;

    #[test]
    fn wss_urls_give_host_and_port() {
        assert_eq!(split_wss("wss://eventsub.wss.twitch.tv/ws").unwrap(), ("eventsub.wss.twitch.tv", 443));
        assert_eq!(split_wss("wss://h.example:8443/a?b=c").unwrap(), ("h.example", 8443));
        assert_eq!(split_wss("wss://solo-host").unwrap(), ("solo-host", 443));
        assert!(split_wss("ws://inseguro/").is_err());
        assert!(split_wss("wss:///sin-host").is_err());
    }

    #[test]
    fn timeouts_are_not_errors() {
        let timeout = tungstenite::Error::Io(std::io::Error::from(std::io::ErrorKind::WouldBlock));
        assert!(is_timeout(&timeout));
        assert!(is_timeout(&tungstenite::Error::Io(std::io::Error::from(std::io::ErrorKind::TimedOut))));
        assert!(!is_timeout(&tungstenite::Error::ConnectionClosed));
    }

    /// `cargo test -- --ignored eventsub_socket_opens` (necesita red).
    #[test]
    #[ignore]
    fn eventsub_socket_opens() {
        let mut socket = connect("wss://eventsub.wss.twitch.tv/ws", &[], Duration::from_secs(10)).unwrap();
        // Antes del primer texto puede llegar un Ping.
        let first = std::iter::from_fn(|| Some(socket.read().unwrap())).find(|m| m.is_text()).unwrap();
        assert!(first.to_text().unwrap().contains("session_welcome"), "{first:?}");
    }
}
