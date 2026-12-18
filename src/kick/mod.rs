//! Kick: el chat (lectura por su canal en tiempo real, como la web) y la
//! cuenta del streamer (API oficial, para escribir y cambiar el canal).

/// Kick sólo responde a su web y a su canal en tiempo real desde un navegador.
pub const BROWSER_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";
pub mod feed;
pub mod api;
pub mod live;

use crate::config::KickClient;

/// App de Kick de la build: su Client ID y el servidor que canjea con su
/// secreto (`server/kick-token`). Se fijan al compilar
/// (`MIDULIVE_KICK_CLIENT_ID`, `MIDULIVE_KICK_TOKEN_URL` en el entorno o en
/// `.env.local`) o al ejecutar con esas variables. Hacen falta las dos.
pub fn built_in() -> Option<KickClient> {
    if cfg!(test) {
        return None;
    }
    let var = |name: &str, built: Option<&'static str>| std::env::var(name).ok().or_else(|| built.map(str::to_string));
    from_build(
        var("MIDULIVE_KICK_CLIENT_ID", option_env!("MIDULIVE_KICK_CLIENT_ID")).as_deref(),
        var("MIDULIVE_KICK_TOKEN_URL", option_env!("MIDULIVE_KICK_TOKEN_URL")).as_deref(),
    )
}

fn from_build(id: Option<&str>, token_url: Option<&str>) -> Option<KickClient> {
    let value = |v: Option<&str>| v.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    Some(KickClient { id: value(id)?, secret: String::new(), token_url: value(token_url)? })
}

/// La app integrada o, si no hay, la pegada en Ajustes.
pub fn resolve(built: Option<KickClient>, saved: &KickClient) -> KickClient {
    built.unwrap_or_else(|| saved.clone())
}

/// La app con la que se inicia sesión.
pub fn app(saved: &KickClient) -> KickClient {
    resolve(built_in(), saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::KickClient;

    #[test]
    fn the_built_in_app_wins_over_a_pasted_one() {
        let pasted = KickClient { id: "mia".into(), secret: "s".into(), ..Default::default() };
        let built = KickClient { id: "streamlet".into(), token_url: "https://k/token".into(), ..Default::default() };
        assert_eq!(resolve(Some(built.clone()), &pasted), built);
        assert_eq!(resolve(None, &pasted), pasted);
    }

    #[test]
    fn a_build_needs_both_the_id_and_the_relay() {
        assert_eq!(from_build(Some("id"), Some("https://k/token")).map(|c| c.token_url), Some("https://k/token".into()));
        assert_eq!(from_build(Some("id"), None), None);
        assert_eq!(from_build(None, Some("https://k/token")), None);
        assert_eq!(from_build(Some(" "), Some("https://k/token")), None);
    }
}
