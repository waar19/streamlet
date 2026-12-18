//! Fuente de navegador en Linux y Windows: la página la dibuja un navegador de
//! la familia Chromium que ya tenga el equipo (Chrome, Chromium, Brave o Edge;
//! Edge viene con Windows), sin ventana (`--headless`), y se le piden las
//! imágenes por el protocolo de DevTools (`Page.startScreencast`, PNG con
//! transparencia). Así no hay que llevar un navegador dentro del paquete.
//!
//! Un solo proceso del navegador sirve a todas las fuentes (una pestaña cada
//! una) y sólo existe mientras alguna fuente lo usa: al soltar la última se
//! cierra. Si el navegador muere, cada fuente lo vuelve a abrir con espera
//! creciente. Mientras nadie consume frames (`active`), no se confirman los
//! que llegan y el navegador deja de mandarlos.
//!
//! Las URL de los overlays llevan su clave: al registro sólo va el servidor.

use super::capture::FrameSlot;
use super::sys::{BufferPool, ColorMatrix, PixelBuffer};
use crate::config::BrowserSource;
use ::platform::cv::format;
use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Lo que se espera a que el navegador abra su puerto de DevTools.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Respuesta a una orden.
const CALL_TIMEOUT: Duration = Duration::from_secs(15);
/// Entre dos intentos de abrir la página; se dobla en cada fallo seguido.
const RETRY_FIRST: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(120);
/// Lo que se reintenta pedir las imágenes mientras la página cambia de proceso.
const SCREENCAST_WAIT: Duration = Duration::from_secs(5);
/// Sin navegador instalado, cada cuánto se vuelve a buscar.
const MISSING_RETRY: Duration = Duration::from_secs(30);

pub struct BrowserCapture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl BrowserCapture {
    /// `active`: hay alguien consumiendo frames (preview visible o emisión).
    pub fn start(source: &BrowserSource, slot: Arc<FrameSlot>, active: Arc<AtomicBool>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = source.resolved_url().map(|url| {
            let (source, stop) = (source.clone(), stop.clone());
            std::thread::Builder::new()
                .name("midulive-browser".into())
                .spawn(move || run(&source, &url, &slot, &active, &stop))
                .expect("hilo de la fuente de navegador")
        });
        Self { stop, thread }
    }
}

impl Drop for BrowserCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Espera `wait` salvo que se pida parar. Devuelve si hay que seguir.
fn pause(stop: &AtomicBool, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    while Instant::now() < until {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50).min(until - Instant::now()));
    }
    !stop.load(Ordering::Relaxed)
}

fn run(source: &BrowserSource, url: &str, slot: &FrameSlot, active: &AtomicBool, stop: &AtomicBool) {
    let host = host_of(url).to_string();
    let mut retry = RETRY_FIRST;
    let mut missing_logged = false;
    while !stop.load(Ordering::Relaxed) {
        let browser = match Browser::shared() {
            Ok(browser) => browser,
            Err(e) if e.is::<NoBrowser>() => {
                if !missing_logged {
                    log::warn!("Fuente de navegador «{host}»: {e}");
                    missing_logged = true;
                }
                if !pause(stop, MISSING_RETRY) {
                    return;
                }
                continue;
            }
            Err(e) => {
                log::warn!("Fuente de navegador «{host}»: no se pudo abrir el navegador: {e:#}");
                if !pause(stop, retry) {
                    return;
                }
                retry = (retry * 2).min(RETRY_MAX);
                continue;
            }
        };
        match show_page(&browser, source, url, slot, active, stop) {
            Ok(drawn) => {
                if drawn {
                    retry = RETRY_FIRST;
                }
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                log::warn!("Fuente de navegador «{host}»: el navegador se cerró; se vuelve a abrir");
            }
            Err(e) => log::warn!("Fuente de navegador «{host}»: {e:#}"),
        }
        drop(browser);
        if !pause(stop, retry) {
            return;
        }
        retry = (retry * 2).min(RETRY_MAX);
    }
}

/// Abre la página en una pestaña y publica sus imágenes hasta que se pide
/// parar (`Ok`) o el navegador se cierra. Devuelve si llegó a dibujarse.
fn show_page(
    browser: &Arc<Browser>,
    source: &BrowserSource,
    url: &str,
    slot: &FrameSlot,
    active: &AtomicBool,
    stop: &AtomicBool,
) -> Result<bool> {
    let page = browser.open_page(source, url)?;
    let interval = Duration::from_secs_f64(1.0 / f64::from(source.fps.clamp(1, 60)));
    let mut pool: Option<BufferPool> = None;
    let mut pending_ack: Option<u64> = None;
    let mut last_frame = Instant::now() - interval;
    // Lo que tarda el navegador en mandar la imagen siguiente desde que se le
    // confirma la anterior (media móvil). Se confirma ese tiempo antes de que
    // toque, para que las imágenes lleguen a los fps de la fuente.
    let mut latency = Duration::ZERO;
    let mut acked_at: Option<Instant> = None;
    let mut drawn = false;
    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(drawn);
        }
        // Se confirma el frame anterior (y así llega el siguiente) cuando toca
        // y sólo si alguien lo mira.
        let mut wait = Duration::from_millis(20);
        if let Some(ack) = pending_ack
            && active.load(Ordering::Relaxed)
        {
            let due = last_frame + interval.saturating_sub(latency);
            let now = Instant::now();
            if now >= due {
                pending_ack = None;
                acked_at = Some(now);
                browser.send("Page.screencastFrameAck", json!({ "sessionId": ack }), Some(&page.session));
            } else {
                wait = wait.min(due - now);
            }
        }
        let event = match page.events.recv_timeout(wait.max(Duration::from_millis(1))) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break Ok(drawn),
        };
        match event["method"].as_str() {
            Some("Page.screencastFrame") => {
                let now = Instant::now();
                if let Some(acked) = acked_at.take() {
                    latency = ((latency * 3 + (now - acked)) / 4).min(interval);
                }
                last_frame = now;
                let params = &event["params"];
                pending_ack = params["sessionId"].as_u64();
                if let Some(frame) = params["data"].as_str().and_then(|data| decode_frame(data, &mut pool)) {
                    slot.publish(frame);
                    drawn = true;
                }
            }
            Some("Inspector.targetCrashed") => break Err(anyhow!("la página se colgó")),
            _ => {}
        }
    };
    browser.close_page(&page);
    result
}

/// PNG del navegador (en base64) a BGRA con alfa premultiplicado.
fn decode_frame(data: &str, pool: &mut Option<BufferPool>) -> Option<PixelBuffer> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()?.into_rgba8();
    let (w, h) = image.dimensions();
    if pool.as_ref().is_none_or(|p| (p.width, p.height) != (w, h)) {
        *pool = BufferPool::new(w, h, format::BGRA, ColorMatrix::Bt709);
    }
    let mut buffer = pool.as_ref()?.next_mut()?;
    {
        let mut lock = buffer.lock()?;
        let plane = lock.plane_mut(0)?;
        let stride = plane.stride;
        for (y, row) in image.rows().enumerate() {
            let out = plane.data.get_mut(y * stride..y * stride + w as usize * 4)?;
            for (px, dst) in row.zip(out.as_chunks_mut::<4>().0) {
                let [r, g, b, a] = px.0;
                // Casi todo es transparente u opaco: sólo los bordes suaves se
                // multiplican.
                *dst = match a {
                    0 => [0; 4],
                    255 => [b, g, r, 255],
                    _ => {
                        let premultiply = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
                        [premultiply(b), premultiply(g), premultiply(r), a]
                    }
                };
            }
        }
    }
    Some(buffer.into_shared())
}

/// Sólo el servidor de una URL: las de los overlays llevan su clave en la ruta
/// o en los parámetros, y el registro no debe guardarla.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

/// JavaScript que añade `css` a la página como hoja de estilos en cuanto
/// existe el documento.
fn css_script(css: &str) -> String {
    let literal = serde_json::to_string(css).unwrap_or_else(|_| "\"\"".into());
    format!(
        "(function(){{var add=function(){{var s=document.createElement('style');s.textContent={literal};\
         (document.head||document.documentElement).appendChild(s);}};\
         if(document.documentElement){{add();}}else{{document.addEventListener('DOMContentLoaded',add);}}}})();"
    )
}

// ---------- Navegador ----------

/// No hay ningún navegador compatible instalado.
#[derive(Debug)]
struct NoBrowser;

impl std::fmt::Display for NoBrowser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::i18n::tr(
            "hace falta Google Chrome, Chromium, Brave o Microsoft Edge para mostrar páginas web",
            "Google Chrome, Chromium, Brave or Microsoft Edge is needed to show web pages",
        ))
    }
}

impl std::error::Error for NoBrowser {}

/// Programas que sirven, en orden de preferencia. `MIDULIVE_BROWSER` manda.
fn candidates() -> Vec<PathBuf> {
    let mut list: Vec<PathBuf> = std::env::var_os("MIDULIVE_BROWSER").map(PathBuf::from).into_iter().collect();
    #[cfg(windows)]
    {
        let roots = ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        for root in &roots {
            for rel in [
                r"Microsoft\Edge\Application\msedge.exe",
                r"Google\Chrome\Application\chrome.exe",
                r"BraveSoftware\Brave-Browser\Application\brave.exe",
                r"Chromium\Application\chrome.exe",
            ] {
                list.push(root.join(rel));
            }
        }
    }
    #[cfg(not(windows))]
    {
        let path = std::env::var_os("PATH").unwrap_or_default();
        for name in [
            "google-chrome-stable",
            "google-chrome",
            "chromium",
            "chromium-browser",
            "brave-browser",
            "microsoft-edge-stable",
            "microsoft-edge",
        ] {
            list.extend(std::env::split_paths(&path).map(|dir| dir.join(name)));
        }
        list.push("/snap/bin/chromium".into());
        list.push("/snap/bin/brave".into());
    }
    list
}

fn find_browser() -> Option<PathBuf> {
    candidates().into_iter().find(|p| p.is_file())
}

/// Carpeta del perfil (vacío, sólo para estas páginas). Chromium de snap sólo
/// puede escribir en su carpeta de `~/snap`.
fn profile_root(exe: &Path) -> Option<PathBuf> {
    let snap = exe.starts_with("/snap/");
    if snap {
        let name = exe.file_name()?.to_str()?;
        return Some(dirs::home_dir()?.join("snap").join(name).join("common").join(crate::APP_NAME.to_lowercase()));
    }
    Some(dirs::cache_dir()?.join(crate::APP_NAME.to_lowercase()).join("browser"))
}

/// Argumentos del navegador.
fn launch_args(profile: &Path) -> Vec<String> {
    vec![
        "--headless=new".into(),
        "--remote-debugging-port=0".into(),
        format!("--user-data-dir={}", profile.display()),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--hide-scrollbars".into(),
        // Las alertas suenan y animan aunque la pestaña no esté «delante».
        "--autoplay-policy=no-user-gesture-required".into(),
        "--disable-background-timer-throttling".into(),
        "--disable-renderer-backgrounding".into(),
        "--disable-backgrounding-occluded-windows".into(),
        "--disable-features=Translate,MediaRouter,OptimizationHints".into(),
        "--disable-sync".into(),
        "--disable-extensions".into(),
        "about:blank".into(),
    ]
}

/// Mensajes del navegador para una pestaña (por su `sessionId`).
type Sessions = Arc<Mutex<HashMap<String, Sender<Value>>>>;
type Pending = Arc<Mutex<HashMap<u64, Sender<Result<Value>>>>>;

struct Browser {
    child: Mutex<Child>,
    profile: PathBuf,
    outgoing: Sender<String>,
    next_id: AtomicU64,
    pending: Pending,
    sessions: Sessions,
    alive: Arc<AtomicBool>,
}

struct Page {
    target: String,
    session: String,
    events: Receiver<Value>,
}

static SHARED: Mutex<Weak<Browser>> = Mutex::new(Weak::new());
static PROFILES: AtomicU64 = AtomicU64::new(0);

impl Browser {
    /// El navegador en marcha, o uno nuevo.
    fn shared() -> Result<Arc<Self>> {
        let mut shared = SHARED.lock();
        if let Some(browser) = shared.upgrade().filter(|b| b.alive.load(Ordering::Relaxed)) {
            return Ok(browser);
        }
        let browser = Arc::new(Self::launch()?);
        *shared = Arc::downgrade(&browser);
        Ok(browser)
    }

    fn launch() -> Result<Self> {
        let exe = find_browser().ok_or(NoBrowser)?;
        let root = profile_root(&exe).context("sin carpeta para el perfil del navegador")?;
        clean_old_profiles(&root);
        let profile = root.join(format!("profile-{}-{}", std::process::id(), PROFILES.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&profile).with_context(|| format!("no se pudo crear {}", profile.display()))?;
        let mut command = Command::new(&exe);
        command.args(launch_args(&profile)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        // Si la app muere, el navegador no se queda huérfano.
        let mut child =
            ::platform::process::spawn_tied_to_app(command).with_context(|| format!("no se pudo abrir {}", exe.display()))?;
        let name = exe.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let ws_url = match wait_for_port(&profile, &mut child) {
            Ok(url) => url,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&profile);
                return Err(e.context(format!("{name} no abrió DevTools")));
            }
        };
        let (outgoing, rx) = unbounded::<String>();
        let pending: Pending = Arc::default();
        let sessions: Sessions = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        let socket = connect(&ws_url)?;
        {
            let (pending, sessions, alive) = (pending.clone(), sessions.clone(), alive.clone());
            std::thread::Builder::new()
                .name("midulive-browser-io".into())
                .spawn(move || pump(socket, &rx, &pending, &sessions, &alive))
                .context("hilo del navegador")?;
        }
        log::info!("Navegador para las fuentes web: {name}");
        Ok(Self { child: Mutex::new(child), profile, outgoing, next_id: AtomicU64::new(1), pending, sessions, alive })
    }

    /// Manda una orden sin esperar la respuesta.
    fn send(&self, method: &str, params: Value, session: Option<&str>) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        let _ = self.outgoing.send(message.to_string());
        id
    }

    /// Manda una orden y espera su resultado.
    fn call(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        let (tx, rx) = bounded(1);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.pending.lock().insert(id, tx);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        if self.outgoing.send(message.to_string()).is_err() {
            self.pending.lock().remove(&id);
            bail!("el navegador se cerró");
        }
        let result = rx.recv_timeout(CALL_TIMEOUT);
        self.pending.lock().remove(&id);
        match result {
            Ok(result) => result.with_context(|| format!("{method} falló")),
            Err(RecvTimeoutError::Timeout) => bail!("{method}: el navegador no responde"),
            Err(RecvTimeoutError::Disconnected) => bail!("el navegador se cerró"),
        }
    }

    fn open_page(&self, source: &BrowserSource, url: &str) -> Result<Page> {
        // Cada página en su propia ventana (invisible): las pestañas de detrás
        // de una misma ventana apenas se dibujan.
        let target = self.call("Target.createTarget", json!({ "url": "about:blank", "newWindow": true }), None)?["targetId"]
            .as_str()
            .context("sin pestaña")?
            .to_string();
        let session = self.call("Target.attachToTarget", json!({ "targetId": target, "flatten": true }), None)?["sessionId"]
            .as_str()
            .context("sin sesión")?
            .to_string();
        let (tx, events) = unbounded();
        self.sessions.lock().insert(session.clone(), tx);
        let page = Page { target, session, events };
        let setup = || -> Result<()> {
            let s = Some(page.session.as_str());
            let (w, h) = (source.width.clamp(16, 7680), source.height.clamp(16, 4320));
            self.call(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": w, "height": h, "deviceScaleFactor": 1, "mobile": false }),
                s,
            )?;
            self.call("Emulation.setDefaultBackgroundColorOverride", json!({ "color": { "r": 0, "g": 0, "b": 0, "a": 0 } }), s)?;
            self.call("Emulation.setFocusEmulationEnabled", json!({ "enabled": true }), s)?;
            self.call("Inspector.enable", json!({}), s)?;
            self.call("Page.enable", json!({}), s)?;
            if !source.css.trim().is_empty() {
                self.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": css_script(&source.css) }), s)?;
            }
            let navigated = self.call("Page.navigate", json!({ "url": url }), s)?;
            if let Some(error) = navigated["errorText"].as_str().filter(|e| !e.is_empty()) {
                bail!("no se pudo cargar la página ({error})");
            }
            // Al cargar la página Chromium puede cambiarla de proceso: mientras
            // tanto responde «Not attached to an active page». Se reintenta.
            let screencast = json!({ "format": "png", "maxWidth": w, "maxHeight": h, "everyNthFrame": 1 });
            let until = Instant::now() + SCREENCAST_WAIT;
            loop {
                match self.call("Page.startScreencast", screencast.clone(), s) {
                    Ok(_) => return Ok(()),
                    Err(e) if Instant::now() < until && format!("{e:#}").contains("Not attached") => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        if let Err(e) = setup() {
            self.close_page(&page);
            return Err(e);
        }
        Ok(page)
    }

    fn close_page(&self, page: &Page) {
        self.sessions.lock().remove(&page.session);
        self.send("Target.closeTarget", json!({ "targetId": page.target }), None);
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        self.send("Browser.close", json!({}), None);
        let mut child = self.child.lock();
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until && matches!(child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

/// Espera a que el navegador escriba su puerto (`DevToolsActivePort`).
fn wait_for_port(profile: &Path, child: &mut Child) -> Result<String> {
    let file = profile.join("DevToolsActivePort");
    let until = Instant::now() + LAUNCH_TIMEOUT;
    while Instant::now() < until {
        if let Ok(text) = std::fs::read_to_string(&file)
            && let Some(url) = devtools_url(&text)
        {
            return Ok(url);
        }
        if let Ok(Some(status)) = child.try_wait() {
            bail!("terminó al abrirse ({status})");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!("no respondió en {} s", LAUNCH_TIMEOUT.as_secs())
}

/// URL de DevTools a partir del contenido de `DevToolsActivePort` (puerto y
/// ruta, una por línea).
fn devtools_url(text: &str) -> Option<String> {
    let mut lines = text.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    path.starts_with('/').then(|| format!("ws://127.0.0.1:{port}{path}"))
}

/// Borra perfiles de ejecuciones anteriores que ya no están en marcha.
fn clean_old_profiles(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    let me = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.strip_prefix("profile-")).and_then(|r| r.split('-').next()) else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else { continue };
        if pid != me && !::platform::process::is_running(pid) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

type Socket = tungstenite::WebSocket<std::net::TcpStream>;

fn connect(url: &str) -> Result<Socket> {
    let addr = url.strip_prefix("ws://").and_then(|r| r.split('/').next()).context("URL de DevTools")?;
    let stream = std::net::TcpStream::connect(addr).context("no se pudo conectar con DevTools")?;
    stream.set_nodelay(true).ok();
    let (socket, _) = tungstenite::client::client(url, stream).map_err(|e| anyhow!("DevTools: {e}"))?;
    socket.get_ref().set_read_timeout(Some(Duration::from_millis(10))).ok();
    Ok(socket)
}

/// Lleva y trae mensajes: manda lo que haya en `outgoing` y reparte lo que
/// llega (respuestas por `id`, eventos por `sessionId`).
fn pump(mut socket: Socket, outgoing: &Receiver<String>, pending: &Pending, sessions: &Sessions, alive: &AtomicBool) {
    use tungstenite::{Error, Message};
    'outer: while alive.load(Ordering::Relaxed) {
        loop {
            match outgoing.try_recv() {
                Ok(text) => {
                    if socket.send(Message::text(text)).is_err() {
                        break 'outer;
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => break 'outer,
            }
        }
        match socket.read() {
            Ok(Message::Text(text)) => dispatch(&text, pending, sessions),
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    alive.store(false, Ordering::Relaxed);
    // Quien espere una respuesta o eventos se entera de que se acabó.
    pending.lock().clear();
    sessions.lock().clear();
}

fn dispatch(text: &str, pending: &Pending, sessions: &Sessions) {
    let Ok(message) = serde_json::from_str::<Value>(text) else { return };
    if let Some(id) = message["id"].as_u64() {
        if let Some(tx) = pending.lock().remove(&id) {
            let result = match message.get("error") {
                Some(error) => Err(anyhow!("{}", error["message"].as_str().unwrap_or("error"))),
                None => Ok(message["result"].clone()),
            };
            let _ = tx.send(result);
        }
        return;
    }
    let target = message["sessionId"].as_str().and_then(|s| sessions.lock().get(s).cloned());
    if let Some(tx) = target {
        let _ = tx.send(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Las pruebas que abren el navegador comparten proceso: de una en una.
    static REAL_BROWSER: Mutex<()> = Mutex::new(());

    #[test]
    fn logs_never_keep_an_overlay_key() {
        assert_eq!(host_of("https://streamelements.com/overlay/abc123/KEY"), "streamelements.com");
        assert_eq!(host_of("https://example.com?token=KEY"), "example.com");
        assert_eq!(host_of("file:///home/me/alert.html"), "");
    }

    #[test]
    fn the_devtools_port_file_gives_the_socket_url() {
        assert_eq!(
            devtools_url("39123\n/devtools/browser/0b1c-2d\n").as_deref(),
            Some("ws://127.0.0.1:39123/devtools/browser/0b1c-2d")
        );
        assert_eq!(devtools_url("39123\n"), None, "todavía a medio escribir");
        assert_eq!(devtools_url(""), None);
    }

    #[test]
    fn old_profiles_of_closed_runs_are_removed() {
        let root = std::env::temp_dir().join(format!("midulive-profiles-{}", std::process::id()));
        let me = std::process::id();
        for name in [format!("profile-{me}-0"), "profile-4000000000-3".into(), "otra".into()] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        clean_old_profiles(&root);
        let mut left: Vec<_> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        let mut expected = vec![format!("profile-{me}-0"), "otra".to_string()];
        expected.sort();
        assert_eq!(left, expected);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn css_is_escaped_as_a_js_string() {
        let script = css_script("body { content: \"</style>\\n\"; }");
        assert!(script.contains(r#""body { content: \"</style>\\n\"; }""#), "{script}");
    }

    #[test]
    fn frames_arrive_premultiplied_in_bgra() {
        // 2×1: rojo opaco y verde al 50 %.
        let mut png = Vec::new();
        let image = image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 128]).unwrap();
        image.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(&png);
        let frame = decode_frame(&data, &mut None).unwrap();
        let lock = frame.lock_read().unwrap();
        let row = lock.plane(0).unwrap().row(0, 8).to_vec();
        assert_eq!(row, [0, 0, 255, 255, 0, 128, 0, 128]);
    }

    /// Abre una página de verdad con el navegador del equipo (si lo hay): un
    /// cuadrado rojo sobre fondo transparente.
    #[test]
    fn a_page_is_drawn_with_a_transparent_background() {
        let _one = REAL_BROWSER.lock();
        if find_browser().is_none() {
            eprintln!("sin navegador compatible: no se prueba");
            return;
        }
        let html = "<html><body><div style='position:absolute;left:0;top:0;width:100px;height:100px;background:#f00'></div></body></html>";
        let source = BrowserSource {
            url: format!("data:text/html,{}", html.replace('#', "%23")),
            width: 320,
            height: 180,
            fps: 30,
            ..Default::default()
        };
        let slot = Arc::new(FrameSlot::default());
        let active = Arc::new(AtomicBool::new(true));
        let t0 = Instant::now();
        let capture = BrowserCapture::start(&source, slot.clone(), active);
        let until = Instant::now() + Duration::from_secs(30);
        let frame = loop {
            if let Some(frame) = slot.get() {
                break frame;
            }
            assert!(Instant::now() < until, "la página no llegó a dibujarse");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(t0.elapsed() < Duration::from_secs(5), "tardó {:?} en dibujarse", t0.elapsed());
        assert_eq!((frame.width(), frame.height()), (320, 180));
        let lock = frame.lock_read().unwrap();
        let plane = lock.plane(0).unwrap();
        let px = |x: usize, y: usize| plane.row(y, 320 * 4)[x * 4..x * 4 + 4].to_vec();
        assert_eq!(px(50, 50), [0, 0, 255, 255], "rojo opaco dentro del cuadrado");
        assert_eq!(px(200, 120)[3], 0, "transparente fuera");
        drop(capture);
        assert!(SHARED.lock().upgrade().is_none(), "sin fuentes, el navegador se cierra");
    }

    /// Una página animada manda imágenes seguidas, como mucho a los fps de la
    /// fuente, y deja de mandarlas mientras nadie las mira.
    #[test]
    fn an_animated_page_keeps_drawing_only_while_watched() {
        let _one = REAL_BROWSER.lock();
        if find_browser().is_none() {
            eprintln!("sin navegador compatible: no se prueba");
            return;
        }
        let html = "<html><body><script>var n=0;setInterval(function(){n++;document.body.style.background='rgb('+(n%255)+',0,0)';},20);</script></body></html>";
        let source = BrowserSource { url: format!("data:text/html,{html}"), width: 160, height: 90, fps: 10, ..Default::default() };
        let slot = Arc::new(FrameSlot::default());
        let active = Arc::new(AtomicBool::new(true));
        let capture = BrowserCapture::start(&source, slot.clone(), active.clone());
        let until = Instant::now() + Duration::from_secs(10);
        while slot.generation() == 0 {
            assert!(Instant::now() < until, "la página no llegó a dibujarse");
            std::thread::sleep(Duration::from_millis(20));
        }
        let start = slot.generation();
        std::thread::sleep(Duration::from_secs(2));
        let drawn = slot.generation() - start;
        assert!((10..=25).contains(&drawn), "a 10 fps, unas 20 imágenes en 2 s: {drawn}");
        active.store(false, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(300));
        let paused = slot.generation();
        std::thread::sleep(Duration::from_secs(1));
        assert!(slot.generation() - paused <= 1, "sin nadie mirando no se dibuja");
        active.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(1));
        assert!(slot.generation() - paused >= 5, "y vuelve al mirarla");
        drop(capture);
    }

    /// Varias fuentes a la vez (cada una en su pestaña del mismo navegador)
    /// se dibujan todas, no sólo la de delante.
    #[test]
    fn two_pages_draw_at_the_same_time() {
        let _one = REAL_BROWSER.lock();
        if find_browser().is_none() {
            eprintln!("sin navegador compatible: no se prueba");
            return;
        }
        let html = "<html><body><script>var n=0;setInterval(function(){n++;document.body.style.background='rgb(0,'+(n%255)+',0)';},20);</script></body></html>";
        let source = |w| BrowserSource { url: format!("data:text/html,{html}"), width: w, height: 90, fps: 10, ..Default::default() };
        let slots = [Arc::new(FrameSlot::default()), Arc::new(FrameSlot::default())];
        let active = Arc::new(AtomicBool::new(true));
        let captures: Vec<_> =
            slots.iter().zip([160, 170]).map(|(slot, w)| BrowserCapture::start(&source(w), slot.clone(), active.clone())).collect();
        std::thread::sleep(Duration::from_secs(3));
        let start = slots.each_ref().map(|s| s.generation());
        std::thread::sleep(Duration::from_secs(2));
        for (slot, before) in slots.iter().zip(start) {
            let drawn = slot.generation() - before;
            assert!(drawn >= 10, "cada página sigue dibujándose: {drawn} en 2 s");
        }
        drop(captures);
    }

    /// Una página animada llega a los fps de la fuente (no a la mitad por
    /// esperar a pedir cada imagen).
    #[test]
    fn an_animated_page_reaches_the_source_fps() {
        let _one = REAL_BROWSER.lock();
        if find_browser().is_none() {
            eprintln!("sin navegador compatible: no se prueba");
            return;
        }
        let html = "<html><body><script>var n=0;setInterval(function(){n++;document.body.style.background='rgb('+(n%255)+',0,0)';},10);</script></body></html>";
        let source = BrowserSource { url: format!("data:text/html,{}", html.replace('%', "%25")), width: 320, height: 180, fps: 30, ..Default::default() };
        let slot = Arc::new(FrameSlot::default());
        let capture = BrowserCapture::start(&source, slot.clone(), Arc::new(AtomicBool::new(true)));
        std::thread::sleep(Duration::from_secs(2));
        let start = slot.generation();
        std::thread::sleep(Duration::from_secs(3));
        let fps = (slot.generation() - start) as f64 / 3.0;
        assert!((25.0..=34.0).contains(&fps), "unos 30 fps: {fps:.1}");
        drop(capture);
    }

    /// Quitar la fuente que abrió el navegador no lo cierra para las demás.
    #[test]
    fn removing_the_first_source_keeps_the_others_drawing() {
        let _one = REAL_BROWSER.lock();
        if find_browser().is_none() {
            eprintln!("sin navegador compatible: no se prueba");
            return;
        }
        let html = "<html><body><script>var n=0;setInterval(function(){n++;document.body.style.background='rgb(0,0,'+(n%255)+')';},20);</script></body></html>";
        let source = BrowserSource { url: format!("data:text/html,{html}"), width: 160, height: 90, fps: 10, ..Default::default() };
        let active = Arc::new(AtomicBool::new(true));
        let first = BrowserCapture::start(&source, Arc::new(FrameSlot::default()), active.clone());
        std::thread::sleep(Duration::from_secs(1));
        let slot = Arc::new(FrameSlot::default());
        let second = BrowserCapture::start(&source, slot.clone(), active);
        std::thread::sleep(Duration::from_secs(1));
        drop(first);
        std::thread::sleep(Duration::from_millis(500));
        let before = slot.generation();
        std::thread::sleep(Duration::from_secs(2));
        let drawn = slot.generation() - before;
        assert!(drawn >= 10, "la otra fuente sigue dibujándose: {drawn} en 2 s");
        drop(second);
    }

    /// El CSS de la fuente se aplica a la página (aquí, pinta el fondo).
    #[test]
    fn the_source_css_is_applied() {
        let _one = REAL_BROWSER.lock();
        if find_browser().is_none() {
            eprintln!("sin navegador compatible: no se prueba");
            return;
        }
        let source = BrowserSource {
            url: "data:text/html,<html><body style='background:white'>hola</body></html>".into(),
            width: 160,
            height: 90,
            fps: 30,
            css: "body { background: rgb(0, 0, 255) !important; }".into(),
        };
        let slot = Arc::new(FrameSlot::default());
        let capture = BrowserCapture::start(&source, slot.clone(), Arc::new(AtomicBool::new(true)));
        let until = Instant::now() + Duration::from_secs(10);
        let frame = loop {
            if let Some(frame) = slot.get() {
                break frame;
            }
            assert!(Instant::now() < until, "la página no llegó a dibujarse");
            std::thread::sleep(Duration::from_millis(50));
        };
        let lock = frame.lock_read().unwrap();
        let px = lock.plane(0).unwrap().row(80, 160 * 4)[120 * 4..120 * 4 + 4].to_vec();
        assert_eq!(px, [255, 0, 0, 255], "azul del CSS (BGRA)");
        drop(capture);
    }

    /// Una página servida por HTTP que salta a otro sitio (Chromium cambia de
    /// proceso) se sigue viendo, ya con la página nueva.
    #[test]
    fn a_page_that_moves_to_another_site_keeps_drawing() {
        let _one = REAL_BROWSER.lock();
        if find_browser().is_none() {
            eprintln!("sin navegador compatible: no se prueba");
            return;
        }
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut request = [0u8; 2048];
                let n = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..n]);
                let body = if request.starts_with("GET /b") {
                    "<html><body style='background:rgb(0,255,0)'></body></html>".to_string()
                } else {
                    format!(
                        "<html><body style='background:rgb(255,0,0)'><script>setTimeout(function(){{location.href='http://localhost:{port}/b';}},500);</script></body></html>"
                    )
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let source = BrowserSource {
            url: format!("http://127.0.0.1:{port}/a"),
            width: 160,
            height: 90,
            fps: 30,
            ..Default::default()
        };
        let slot = Arc::new(FrameSlot::default());
        let capture = BrowserCapture::start(&source, slot.clone(), Arc::new(AtomicBool::new(true)));
        let pixel = |slot: &FrameSlot| {
            let frame = slot.get()?;
            let lock = frame.lock_read()?;
            Some(lock.plane(0)?.row(45, 160 * 4)[80 * 4..80 * 4 + 4].to_vec())
        };
        let until = Instant::now() + Duration::from_secs(10);
        let mut seen_red = false;
        loop {
            match pixel(&slot).as_deref() {
                Some([0, 0, 255, 255]) => seen_red = true,
                Some([0, 255, 0, 255]) => break,
                _ => {}
            }
            assert!(Instant::now() < until, "la página nueva no se llegó a ver (antes, roja: {seen_red})");
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(seen_red, "primero se vio la página de partida");
        drop(capture);
    }
}
