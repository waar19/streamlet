//! Integración con Twitch: inicio de sesión, clave de emisión, información del
//! canal (Helix) y chat (IRC).

pub mod api;
pub mod chat;
pub mod commands;
pub mod eventsub;
pub mod http;

/// Client ID de la aplicación registrada en <https://dev.twitch.tv/console/apps>
/// (tipo de cliente «Público», categoría «Broadcasting Suite»). No es secreto,
/// pero no va en el código: así una copia compilada por otros no se presenta en
/// Twitch como esta app. Se fija al compilar (`MIDULIVE_TWITCH_CLIENT_ID` en el
/// entorno o en `.env.local`, ver `build.rs`) o al ejecutar con esa variable.
pub fn built_in() -> Option<String> {
    // Los tests nunca hablan con Twitch.
    if cfg!(test) {
        return None;
    }
    std::env::var("MIDULIVE_TWITCH_CLIENT_ID")
        .ok()
        .or_else(|| option_env!("MIDULIVE_TWITCH_CLIENT_ID").map(str::to_string))
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}

/// El Client ID integrado o, si no hay, el pegado en Ajustes → Emisión.
pub fn client_id(saved: &str) -> Option<String> {
    built_in().or_else(|| Some(saved.trim().to_string()).filter(|id| !id.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_client_id_is_used_when_none_is_built_in() {
        assert_eq!(client_id(" abc123 "), Some("abc123".into()));
        assert_eq!(client_id("  "), None);
    }
}
