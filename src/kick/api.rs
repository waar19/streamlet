//! API oficial de Kick para la cuenta del streamer: OAuth 2.1 con PKCE y
//! secreto (la vuelta a un puerto fijo del equipo) y lo que usa la app:
//! escribir en el chat y cambiar el título, la categoría y las etiquetas.

use crate::config::KickClient;
use crate::twitch::http::{self, Body, encode, form};
use crate::i18n::tr;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

pub const REDIRECT: &str = "http://localhost:51847/callback";
pub const PORT: u16 = 51847;
pub const SCOPES: &str = "user:read channel:read channel:write chat:write";
const AUTHORIZE: &str = "https://id.kick.com/oauth/authorize";
const TOKEN: &str = "https://id.kick.com/oauth/token";
const REVOKE: &str = "https://id.kick.com/oauth/revoke";
const API: &str = "https://api.kick.com/public/v1";
/// La v2: sin búsqueda por texto, sólo por nombre exacto (de 3 a 100 letras).
const API_V2: &str = "https://api.kick.com/public/v2";
/// Kick admite como mucho 10 etiquetas.
const MAX_TAGS: usize = 10;

pub fn authorize_url(client_id: &str, challenge: &str, state: &str) -> String {
    format!(
        "{AUTHORIZE}?response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
        encode(client_id),
        encode(REDIRECT),
        encode(SCOPES),
        encode(challenge),
        encode(state)
    )
}

/// Dónde se canjea: el servidor de la app integrada o Kick directamente.
pub fn token_endpoint(client: &KickClient) -> &str {
    match client.token_url.trim() {
        "" => TOKEN,
        relay => relay,
    }
}

/// Qué le falta a la app para iniciar sesión, si algo.
pub fn app_problem(client: &KickClient) -> Option<&'static str> {
    let relay = !client.token_url.trim().is_empty();
    (client.id.trim().is_empty() || (!relay && client.secret.trim().is_empty()))
        .then(|| tr("Pega el Client ID y el secreto de tu app de Kick", "Paste your Kick app's Client ID and secret"))
}

/// Con el servidor, el secreto lo pone él: la app no lo manda.
fn with_secret<'a>(client: &'a KickClient, mut fields: Vec<(&'a str, &'a str)>) -> String {
    if client.token_url.trim().is_empty() {
        fields.push(("client_secret", client.secret.trim()));
    }
    form(&fields)
}

pub fn token_form(client: &KickClient, code: &str, verifier: &str) -> String {
    with_secret(
        client,
        vec![
            ("grant_type", "authorization_code"),
            ("client_id", client.id.trim()),
            ("redirect_uri", REDIRECT),
            ("code_verifier", verifier),
            ("code", code),
        ],
    )
}

pub fn refresh_form(client: &KickClient, refresh_token: &str) -> String {
    with_secret(
        client,
        vec![("grant_type", "refresh_token"), ("client_id", client.id.trim()), ("refresh_token", refresh_token)],
    )
}

pub fn chat_body(broadcaster_user_id: u64, text: &str) -> Value {
    json!({"content": text, "type": "user", "broadcaster_user_id": broadcaster_user_id})
}

pub fn channel_patch(title: &str, category_id: Option<u64>, tags: &[String]) -> Value {
    let mut body = json!({"stream_title": title, "custom_tags": tags.iter().take(MAX_TAGS).collect::<Vec<_>>()});
    if let Some(id) = category_id {
        body["category_id"] = json!(id);
    }
    body
}

#[derive(Clone, Debug, PartialEq)]
pub struct Me {
    pub slug: String,
    pub broadcaster_user_id: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Category {
    pub id: u64,
    pub name: String,
}

/// El canal de la cuenta en la respuesta de `GET /channels`.
pub fn parse_me(data: &Value) -> Result<Me> {
    let channel = &data["data"][0];
    let missing = || anyhow!(tr("Kick no devolvió tu canal", "Kick didn't return your channel"));
    Ok(Me {
        slug: channel["slug"].as_str().ok_or_else(missing)?.to_string(),
        broadcaster_user_id: channel["broadcaster_user_id"].as_u64().ok_or_else(missing)?,
    })
}

/// Título, categoría y etiquetas del canal de la cuenta (para el formulario).
#[derive(Clone, Debug, PartialEq)]
pub struct ChannelInfo {
    pub title: String,
    pub category: Option<Category>,
    pub tags: Vec<String>,
}

pub fn parse_channel_info(data: &Value) -> Result<ChannelInfo> {
    let channel = &data["data"][0];
    if !channel.is_object() {
        bail!("{}", tr("Kick no devolvió tu canal", "Kick didn't return your channel"));
    }
    let category = &channel["category"];
    Ok(ChannelInfo {
        title: channel["stream_title"].as_str().unwrap_or_default().to_string(),
        category: category["id"].as_u64().filter(|id| *id > 0).map(|id| Category { id, name: category["name"].as_str().unwrap_or_default().to_string() }),
        tags: channel["stream"]["custom_tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
    })
}

/// La categoría de Kick que se llama igual (sin distinguir mayúsculas).
pub fn kick_category<'a>(name: &str, found: &'a [Category]) -> Option<&'a Category> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    found.iter().find(|c| c.name.trim().eq_ignore_ascii_case(name) || c.name.trim().to_lowercase() == name.to_lowercase())
}

pub fn parse_categories(data: &Value) -> Vec<Category> {
    data["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some(Category { id: c["id"].as_u64()?, name: c["name"].as_str()?.to_string() }))
        .collect()
}

/// Inicio de sesión en curso: el navegador vuelve a `REDIRECT`.
pub struct Login {
    listener: std::net::TcpListener,
    pkce: crate::youtube::pkce::Pkce,
    state: String,
    pub url: String,
}

/// Abre el puerto de vuelta y prepara la dirección que se abre en el navegador.
pub fn start_login(client: &KickClient) -> Result<Login> {
    if let Some(problem) = app_problem(client) {
        bail!("{problem}");
    }
    // Un intento cancelado suelta el puerto en unos 100 ms: se espera un poco.
    let mut bound = std::net::TcpListener::bind(("127.0.0.1", PORT));
    for _ in 0..15 {
        if bound.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        bound = std::net::TcpListener::bind(("127.0.0.1", PORT));
    }
    let listener = bound.map_err(|_| {
        anyhow!(trf!(
            "El puerto {PORT} está ocupado: cierra lo que lo use y vuelve a intentarlo",
            "Port {PORT} is busy: close whatever uses it and try again"
        ))
    })?;
    listener.set_nonblocking(true)?;
    let (pkce, state) = (crate::youtube::pkce::Pkce::new(), crate::youtube::pkce::random_state());
    let url = authorize_url(client.id.trim(), &pkce.challenge, &state);
    Ok(Login { listener, pkce, state, url })
}

impl Login {
    /// Espera la vuelta (o `cancel`) y canjea el código por tokens.
    pub fn wait(self, client: &KickClient, cancel: &std::sync::atomic::AtomicBool) -> Result<Tokens> {
        let code = crate::youtube::api::wait_for_code(&self.listener, &self.state, "Kick", cancel)?;
        let response =
            http::request("POST", token_endpoint(client), &[], Body::Form(token_form(client, &code, &self.pkce.verifier)))?;
        if response.ok() {
            return response.json();
        }
        Err(login_rejection(response.status, &response.error_message()))
    }
}

/// El primer canje del código falló: casi siempre el secreto o la dirección
/// de vuelta de la app no coinciden (no es una sesión caducada).
fn login_rejection(status: u16, message: &str) -> anyhow::Error {
    if matches!(status, 400 | 401) {
        anyhow!(trf!(
            "Kick rechazó el Client ID, el secreto o la dirección de vuelta de tu app ({message}). Revísalos en kick.com → Ajustes → Desarrollador.",
            "Kick rejected your app's Client ID, secret or redirect URL ({message}). Check them at kick.com → Settings → Developer."
        ))
    } else {
        anyhow!(trf!("Kick rechazó el inicio de sesión ({status})", "Kick rejected the sign-in ({status})"))
    }
}

/// El nombre a buscar o, sin él, el aviso: Kick no deja quitar la categoría
/// (Twitch sí), así que se queda la que tenía.
fn category_request(category: Option<&str>) -> std::result::Result<&str, Option<String>> {
    category.map(str::trim).filter(|c| !c.is_empty()).ok_or_else(|| {
        Some(tr("Kick no deja quitar la categoría: se queda la que tenía", "Kick doesn't allow removing the category: it keeps the one it had").to_string())
    })
}

/// La categoría de Kick para `name` según la búsqueda. Si no la tiene o la
/// búsqueda falla, se guarda sin categoría y se devuelve el aviso.
fn category_choice(name: &str, search: Result<Vec<Category>>) -> (Option<u64>, Option<String>) {
    match search {
        Ok(found) => match kick_category(name, &found) {
            Some(c) => (Some(c.id), None),
            None => (None, Some(trf!("Kick no tiene la categoría «{name}»", "Kick has no “{name}” category"))),
        },
        Err(e) => (
            None,
            Some(trf!("no se pudo buscar la categoría «{name}»: {e:#}", "couldn't look up the “{name}” category: {e:#}")),
        ),
    }
}

fn token_request(endpoint: &str, body: String) -> Result<Tokens> {
    let response = http::request("POST", endpoint, &[], Body::Form(body))?;
    if response.ok() {
        return response.json();
    }
    if matches!(response.status, 400 | 401) {
        return Err(NeedsLogin.into());
    }
    bail!("{}", trf!("Kick rechazó el inicio de sesión ({})", "Kick rejected the sign-in ({})", response.status))
}

/// La sesión de Kick ya no vale: hay que volver a conectar.
#[derive(Debug)]
pub struct NeedsLogin;

impl std::fmt::Display for NeedsLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr(
            "La sesión de Kick ha caducado: vuelve a conectar tu cuenta en Ajustes → Emisión",
            "Your Kick session has expired: reconnect your account in Settings → Stream",
        ))
    }
}

impl std::error::Error for NeedsLogin {}

/// Las direcciones para revocar la sesión: el token de acceso y, si lo hay,
/// el de renovación (si no, con él se podría seguir entrando).
fn revoke_urls(access: &str, refresh: &str) -> Vec<String> {
    [(access, "access_token"), (refresh, "refresh_token")]
        .into_iter()
        .filter(|(token, _)| !token.is_empty())
        .map(|(token, hint)| format!("{REVOKE}?token={}&token_hint_type={hint}", encode(token)))
        .collect()
}

pub fn revoke(access: &str, refresh: &str) {
    for url in revoke_urls(access, refresh) {
        if let Err(e) = http::request("POST", &url, &[], Body::Form(String::new())) {
            log::warn!("No se pudo revocar la sesión de Kick: {e:#}");
        }
    }
}

type RefreshCallback = Box<dyn Fn(&Tokens) + Send + Sync>;

/// Cliente de la API con la sesión de la cuenta: renueva el token al recibir
/// un 401 (una sola vez a la vez) y avisa con `on_refresh` para guardarlo.
pub struct Client {
    app: KickClient,
    session: parking_lot::Mutex<(String, String, u64)>,
    refreshing: parking_lot::Mutex<()>,
    on_refresh: parking_lot::Mutex<Option<RefreshCallback>>,
}

impl Client {
    pub fn new(app: KickClient, access: String, refresh: String) -> Self {
        Self {
            app,
            session: parking_lot::Mutex::new((access, refresh, 0)),
            refreshing: parking_lot::Mutex::new(()),
            on_refresh: parking_lot::Mutex::new(None),
        }
    }

    pub fn set_on_refresh(&self, callback: impl Fn(&Tokens) + Send + Sync + 'static) {
        *self.on_refresh.lock() = Some(Box::new(callback));
    }

    fn refresh(&self, generation: u64) -> Result<()> {
        let _one = self.refreshing.lock();
        let refresh = {
            let s = self.session.lock();
            if s.2 != generation {
                return Ok(());
            }
            s.1.clone()
        };
        if refresh.is_empty() {
            return Err(NeedsLogin.into());
        }
        let tokens = token_request(token_endpoint(&self.app), refresh_form(&self.app, &refresh))?;
        {
            let mut s = self.session.lock();
            s.0 = tokens.access_token.clone();
            if !tokens.refresh_token.is_empty() {
                s.1 = tokens.refresh_token.clone();
            }
            s.2 += 1;
        }
        if let Some(callback) = self.on_refresh.lock().as_ref() {
            callback(&tokens);
        }
        Ok(())
    }

    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        self.call_url(method, &format!("{API}{path}"), body)
    }

    fn call_url(&self, method: &str, url: &str, body: Option<&Value>) -> Result<Value> {
        let url = url.to_string();
        let send = |token: &str| {
            let auth = format!("Bearer {token}");
            http::request(method, &url, &[("Authorization", &auth)], body.map_or(Body::None, Body::Json))
        };
        let (token, generation) = {
            let s = self.session.lock();
            (s.0.clone(), s.2)
        };
        let mut response = send(&token)?;
        if response.status == 401 {
            self.refresh(generation)?;
            let token = self.session.lock().0.clone();
            response = send(&token)?;
            if response.status == 401 {
                return Err(NeedsLogin.into());
            }
        }
        if !response.ok() {
            bail!("{}", trf!("Kick respondió {}: {}", "Kick answered {}: {}", response.status, response.error_message()));
        }
        if response.body.is_empty() { Ok(Value::Null) } else { response.json() }
    }

    pub fn me(&self) -> Result<Me> {
        parse_me(&self.call("GET", "/channels", None)?)
    }

    pub fn send_chat(&self, broadcaster_user_id: u64, text: &str) -> Result<()> {
        self.call("POST", "/chat", Some(&chat_body(broadcaster_user_id, text))).map(drop)
    }

    pub fn update_channel(&self, title: &str, category_id: Option<u64>, tags: &[String]) -> Result<()> {
        self.call("PATCH", "/channels", Some(&channel_patch(title, category_id, tags))).map(drop)
    }

    pub fn channel_info(&self) -> Result<ChannelInfo> {
        parse_channel_info(&self.call("GET", "/channels", None)?)
    }

    /// Cambia título, etiquetas y, si Kick la tiene, la categoría (por nombre).
    /// Devuelve un aviso si la categoría no existe en Kick.
    pub fn apply_info(&self, title: &str, category: Option<&str>, tags: &[String]) -> Result<Option<String>> {
        let (category_id, warning) = match category_request(category) {
            Err(warning) => (None, warning),
            Ok(name) => category_choice(name, self.search_categories(name)),
        };
        self.update_channel(title, category_id, tags)?;
        Ok(warning)
    }

    /// Búsqueda por texto: sólo la ofrece la v1 (marcada como obsoleta). Si
    /// falla, el nombre exacto en la v2.
    pub fn search_categories(&self, query: &str) -> Result<Vec<Category>> {
        search_with_fallback(
            query,
            || Ok(parse_categories(&self.call("GET", &format!("/categories?q={}", encode(query)), None)?)),
            |name| Ok(parse_categories(&self.call_url("GET", &v2_category_url(name), None)?)),
        )
    }
}

/// La categoría `name` (nombre exacto) en la v2.
fn v2_category_url(name: &str) -> String {
    format!("{API_V2}/categories?name={}", encode(name))
}

/// Busca con `v1` y, si falla por otra cosa que la sesión, prueba el nombre
/// exacto con `v2` (Kick podría retirar la v1). Si tampoco sirve, el error de la v1.
fn search_with_fallback(
    query: &str,
    v1: impl FnOnce() -> Result<Vec<Category>>,
    v2: impl FnOnce(&str) -> Result<Vec<Category>>,
) -> Result<Vec<Category>> {
    let error = match v1() {
        Ok(found) => return Ok(found),
        Err(e) if e.downcast_ref::<NeedsLogin>().is_some() => return Err(e),
        Err(e) => e,
    };
    let name = query.trim();
    if !(3..=100).contains(&name.chars().count()) {
        return Err(error);
    }
    match v2(name) {
        Ok(found) if !found.is_empty() => {
            log::info!("Búsqueda de categorías de Kick con la v2 (la v1 falló: {error:#})");
            Ok(found)
        }
        _ => Err(error),
    }
}

/// Sin `Debug`: los tokens no deben acabar en un registro.
#[derive(Clone, serde::Deserialize)]
pub struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    /// Segundos.
    #[serde(default)]
    pub expires_in: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Las pruebas que usan el puerto fijo no pueden ir a la vez.
    static PORT_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    use std::io::{Read, Write};

    #[test]
    fn login_waits_on_the_fixed_port_and_takes_the_code() {
        let _port = PORT_LOCK.lock();
        let login = start_login(&client()).unwrap();
        assert!(login.url.contains("client_id=c&") && login.url.contains(&format!("state={}", login.state)));
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", PORT)).unwrap();
        write!(stream, "GET /callback?code=abc&state={} HTTP/1.1\r\nHost: localhost\r\n\r\n", login.state).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let code = crate::youtube::api::wait_for_code(&login.listener, &login.state, "Kick", &cancel).unwrap();
        assert_eq!(code, "abc");
        let mut page = String::new();
        stream.read_to_string(&mut page).unwrap();
        assert!(page.contains("Kick conectado"), "{page}");
    }

    fn client() -> KickClient {
        KickClient { id: "c".into(), secret: "s".into(), ..Default::default() }
    }

    #[test]
    fn authorize_url_has_pkce_and_fixed_redirect() {
        let u = authorize_url("cid", "chal", "st");
        assert!(u.starts_with("https://id.kick.com/oauth/authorize?"));
        for p in [
            "response_type=code",
            "client_id=cid",
            "code_challenge=chal",
            "code_challenge_method=S256",
            "state=st",
            "redirect_uri=http%3A%2F%2Flocalhost%3A51847%2Fcallback",
            "scope=user%3Aread%20channel%3Aread%20channel%3Awrite%20chat%3Awrite",
        ] {
            assert!(u.contains(p), "{p} en {u}");
        }
    }

    #[test]
    fn token_form_sends_secret_and_verifier() {
        let f = token_form(&client(), "code", "ver");
        for p in ["grant_type=authorization_code", "client_id=c", "client_secret=s", "code=code", "code_verifier=ver", "redirect_uri=http%3A%2F%2Flocalhost"] {
            assert!(f.contains(p), "{p} en {f}");
        }
        let r = refresh_form(&client(), "r1");
        for p in ["grant_type=refresh_token", "refresh_token=r1", "client_secret=s"] {
            assert!(r.contains(p), "{p} en {r}");
        }
    }

    fn relay() -> KickClient {
        KickClient { id: "streamlet".into(), secret: String::new(), token_url: "https://kick.example/token".into() }
    }

    #[test]
    fn the_built_in_app_signs_in_through_the_relay_without_a_secret() {
        let app = relay();
        assert_eq!(token_endpoint(&app), "https://kick.example/token");
        let f = token_form(&app, "code", "ver");
        assert!(!f.contains("client_secret"), "{f}");
        for p in ["grant_type=authorization_code", "client_id=streamlet", "code_verifier=ver"] {
            assert!(f.contains(p), "{p} en {f}");
        }
        assert!(!refresh_form(&app, "r1").contains("client_secret"));
        assert_eq!(app_problem(&app), None, "sin secreto vale");
    }

    #[test]
    fn an_own_app_still_goes_straight_to_kick_and_needs_its_secret() {
        assert_eq!(token_endpoint(&client()), TOKEN);
        assert_eq!(app_problem(&client()), None);
        let no_secret = KickClient { secret: String::new(), ..client() };
        assert!(app_problem(&no_secret).is_some());
        assert!(app_problem(&KickClient::default()).is_some());
    }

    #[test]
    fn logging_out_revokes_both_tokens() {
        let urls = revoke_urls("acc", "ref");
        assert_eq!(urls.len(), 2);
        assert!(urls[0].ends_with("token=acc&token_hint_type=access_token"), "{}", urls[0]);
        assert!(urls[1].ends_with("token=ref&token_hint_type=refresh_token"), "{}", urls[1]);
        assert_eq!(revoke_urls("acc", "").len(), 1, "sin refresh token, sólo el de acceso");
    }

    #[test]
    fn a_rejected_first_login_does_not_say_expired() {
        let e = login_rejection(400, "invalid_client: bad secret").to_string();
        assert!(e.contains("Client ID") && e.contains("invalid_client"), "{e}");
        assert!(!e.contains("caducado"), "{e}");
    }

    #[test]
    fn a_failed_category_search_still_saves_the_title() {
        let found = [Category { id: 5, name: "Fortnite".into() }];
        assert_eq!(category_choice("fortnite", Ok(found.to_vec())), (Some(5), None));
        let (id, warning) = category_choice("Valorant", Ok(found.to_vec()));
        assert!(id.is_none() && warning.unwrap().contains("Valorant"));
        let (id, warning) = category_choice("Fortnite", Err(anyhow!("Kick respondió 404")));
        assert!(id.is_none());
        let warning = warning.expect("aviso");
        assert!(warning.contains("Fortnite") && warning.contains("404"), "{warning}");
    }

    #[test]
    fn login_waits_briefly_for_the_port_of_a_cancelled_attempt() {
        let _port = PORT_LOCK.lock();
        let held = std::net::TcpListener::bind(("127.0.0.1", PORT)).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(held);
        });
        assert!(start_login(&client()).is_ok(), "el intento anterior suelta el puerto enseguida");
        release.join().unwrap();
    }

    #[test]
    fn kick_category_matches_by_name_ignoring_case() {
        let f = [Category { id: 1, name: "Fortnite".into() }, Category { id: 2, name: "Just Chatting".into() }];
        assert_eq!(kick_category(" fortnite ", &f).map(|c| c.id), Some(1));
        assert!(kick_category("Valorant", &f).is_none());
        assert!(kick_category("", &f).is_none());
    }

    #[test]
    fn channel_info_from_the_own_channel() {
        let data = json!({"data": [{"broadcaster_user_id": 9, "slug": "b", "stream_title": "Hola", "category": {"id": 3, "name": "Fortnite"},
            "stream": {"custom_tags": ["es", "pc"]}}]});
        let info = parse_channel_info(&data).unwrap();
        assert_eq!((info.title.as_str(), info.category.as_ref().map(|c| c.id), info.tags.clone()), ("Hola", Some(3), vec!["es".to_string(), "pc".to_string()]));
    }

    #[test]
    fn chat_body_is_a_user_message() {
        assert_eq!(chat_body(42, "hola"), json!({"content": "hola", "type": "user", "broadcaster_user_id": 42}));
    }

    #[test]
    fn channel_patch_caps_tags_and_skips_missing_category() {
        let tags: Vec<String> = (0..12).map(|i| format!("t{i}")).collect();
        let v = channel_patch("T", None, &tags);
        assert_eq!(v["custom_tags"].as_array().unwrap().len(), 10);
        assert_eq!(v["stream_title"], "T");
        assert!(v.get("category_id").is_none());
        assert_eq!(channel_patch("T", Some(5), &[])["category_id"], 5);
    }

    /// Twitch quita la categoría si se deja vacía; Kick no deja quitarla, así
    /// que se queda la que tenía y se avisa (en vez de callar).
    #[test]
    fn an_empty_category_keeps_kicks_and_says_so() {
        for empty in [None, Some(""), Some("  ")] {
            let Err(Some(warning)) = category_request(empty) else { panic!("{empty:?}") };
            assert!(warning.contains("Kick"), "{warning}");
        }
        assert_eq!(category_request(Some(" Just Chatting ")), Ok("Just Chatting"));
    }

    #[test]
    fn own_channel_and_categories_from_responses() {
        let me = parse_me(&json!({"data": [{"broadcaster_user_id": 9, "slug": "brako", "stream_title": "x"}], "message": "OK"})).unwrap();
        assert_eq!(me, Me { slug: "brako".into(), broadcaster_user_id: 9 });
        assert!(parse_me(&json!({"data": []})).is_err());
        let cats = parse_categories(&json!({"data": [{"id": 1, "name": "Fortnite", "thumbnail": ""}, {"name": "sin id"}]}));
        assert_eq!(cats, vec![Category { id: 1, name: "Fortnite".into() }]);
    }

    #[test]
    fn category_search_falls_back_to_the_exact_name_in_v2() {
        let found = |name: &str| Ok(vec![Category { id: 7, name: name.into() }]);
        let fail = || -> Result<Vec<Category>> { Err(anyhow::anyhow!("Kick respondió 410")) };
        let v2_called = std::cell::Cell::new(None);
        // Si la v1 funciona, no se toca la v2.
        let r = search_with_fallback("Just Chatting", || found("Just Chatting"), |q| {
            v2_called.set(Some(q.to_string()));
            found(q)
        });
        assert_eq!(r.unwrap().len(), 1);
        assert_eq!(v2_called.take(), None);
        // Si falla, se busca el nombre exacto en la v2.
        let r = search_with_fallback("Just Chatting", fail, |q| {
            v2_called.set(Some(q.to_string()));
            found(q)
        });
        assert_eq!(r.unwrap()[0].name, "Just Chatting");
        assert_eq!(v2_called.take().as_deref(), Some("Just Chatting"));
        // La v2 no acepta nombres de menos de 3 letras: queda el error de la v1.
        assert!(search_with_fallback("ab", fail, found).unwrap_err().to_string().contains("410"));
        // Sin sesión no se insiste.
        let r = search_with_fallback("Just Chatting", || Err(NeedsLogin.into()), found);
        assert!(r.unwrap_err().downcast_ref::<NeedsLogin>().is_some());
        assert_eq!(v2_category_url("Art & Music"), "https://api.kick.com/public/v2/categories?name=Art%20%26%20Music");
    }
}
