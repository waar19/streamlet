//! Atajos de teclado que funcionan con la app en segundo plano.
//!
//! - Linux: el portal GlobalShortcuts de xdg-desktop-portal (GNOME 48+, KDE).
//!   La primera vez el escritorio pregunta si se permiten; el usuario puede
//!   cambiar allí las teclas.
//! - Windows: `RegisterHotKey`, en un hilo con su propia cola de mensajes.
//!
//! Las teclas llegan como en GPUI («ctrl-shift-s») y se traducen aquí.

/// Un atajo: su nombre estable, qué hace (lo muestra el escritorio) y sus teclas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub id: String,
    pub description: String,
    pub keys: String,
}

/// Las teclas en la especificación de atajos de XDG: «CTRL+SHIFT+s».
pub fn xdg_trigger(keys: &str) -> String {
    keys.split('-')
        .map(|part| match part {
            "ctrl" => "CTRL".to_string(),
            "shift" => "SHIFT".to_string(),
            "alt" => "ALT".to_string(),
            "super" | "cmd" => "LOGO".to_string(),
            key if is_function_key(key) => key.to_uppercase(),
            key => key.to_string(),
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn is_function_key(key: &str) -> bool {
    key.len() >= 2 && key.starts_with('f') && key[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n))
}

// Valores de la API de Windows (`winuser.h`): aquí para poder probar la
// traducción en cualquier sistema.
const MOD_ALT: u32 = 0x1;
const MOD_CONTROL: u32 = 0x2;
const MOD_SHIFT: u32 = 0x4;
const MOD_WIN: u32 = 0x8;
/// Mantener pulsado no repite el atajo.
const MOD_NOREPEAT: u32 = 0x4000;
const VK_SPACE: u32 = 0x20;
const VK_F1: u32 = 0x70;

/// Modificadores y tecla virtual de Windows; `None` si la tecla no se puede
/// registrar (sólo letras, números, F1-F24 y espacio).
pub fn windows_hotkey(keys: &str) -> Option<(u32, u32)> {
    let parts: Vec<&str> = keys.split('-').collect();
    let (key, mods) = parts.split_last()?;
    let mut flags = MOD_NOREPEAT;
    for m in mods {
        flags |= match *m {
            "ctrl" => MOD_CONTROL,
            "alt" => MOD_ALT,
            "shift" => MOD_SHIFT,
            "super" | "cmd" => MOD_WIN,
            _ => return None,
        };
    }
    let vk = match *key {
        "space" => VK_SPACE,
        k if is_function_key(k) => VK_F1 + k[1..].parse::<u32>().ok()? - 1,
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => u32::from(k.as_bytes()[0].to_ascii_uppercase()),
        _ => return None,
    };
    Some((flags, vk))
}

/// Mientras exista, los atajos funcionan fuera de la app; al soltarlo se quitan.
pub struct GlobalShortcuts {
    #[cfg(target_os = "linux")]
    _stop: futures_channel::oneshot::Sender<()>,
    #[cfg(windows)]
    thread: u32,
}

impl GlobalShortcuts {
    /// Registra `shortcuts`: `on_activate` recibe el id del que se pulse y
    /// `on_error` por qué no se pudieron poner (una vez, desde otro hilo).
    /// `app_id` es el nombre del lanzador (`<app_id>.desktop`), con el que el
    /// portal de Linux recuerda el permiso.
    pub fn start(
        app_id: &str,
        shortcuts: Vec<Shortcut>,
        on_activate: impl Fn(&str) + Send + 'static,
        on_error: impl FnOnce(String) + Send + 'static,
    ) -> Self {
        imp::start(app_id.to_string(), shortcuts, on_activate, on_error)
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{GlobalShortcuts, Shortcut, xdg_trigger};
    use ashpd::desktop::global_shortcuts::{GlobalShortcuts as Portal, NewShortcut};
    use futures_util::{FutureExt as _, StreamExt as _};

    pub fn start(
        app_id: String,
        shortcuts: Vec<Shortcut>,
        on_activate: impl Fn(&str) + Send + 'static,
        on_error: impl FnOnce(String) + Send + 'static,
    ) -> GlobalShortcuts {
        let (stop_tx, stop_rx) = futures_channel::oneshot::channel::<()>();
        super::super::process::spawn_detached("midulive-shortcuts", move || {
            pollster::block_on(async move {
                let result = async {
                    // Fuera de Flatpak, el portal necesita saber qué app es (el
                    // nombre del lanzador) para recordar el permiso.
                    if let Ok(app_id) = app_id.parse() {
                        let _ = ashpd::register_host_app(app_id).await;
                    }
                    let portal = Portal::new().await?;
                    let session = portal.create_session(Default::default()).await?;
                    let wanted: Vec<NewShortcut> = shortcuts
                        .iter()
                        .map(|s| NewShortcut::new(&s.id, &s.description).preferred_trigger(Some(xdg_trigger(&s.keys).as_str())))
                        .collect();
                    portal.bind_shortcuts(&session, &wanted, None, Default::default()).await?.response()?;
                    let activated = portal.receive_activated().await?;
                    Ok::<_, ashpd::Error>((session, activated))
                }
                .await;
                let (session, activated) = match result {
                    Ok(ok) => ok,
                    Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => {
                        return on_error("no se permitieron en el diálogo del sistema".into());
                    }
                    Err(e) => return on_error(format!("el escritorio no ofrece atajos globales: {e}")),
                };
                let mut activated = activated.fuse();
                let mut stop = stop_rx.fuse();
                loop {
                    futures_util::select! {
                        event = activated.next() => match event {
                            Some(event) => on_activate(event.shortcut_id()),
                            None => break,
                        },
                        _ = stop => break,
                    }
                }
                let _ = session.close().await;
            });
        });
        GlobalShortcuts { _stop: stop_tx }
    }
}

#[cfg(windows)]
mod imp {
    use super::{GlobalShortcuts, Shortcut, windows_hotkey};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, PostThreadMessageW, WM_HOTKEY, WM_QUIT};

    pub fn start(
        _app_id: String,
        shortcuts: Vec<Shortcut>,
        on_activate: impl Fn(&str) + Send + 'static,
        on_error: impl FnOnce(String) + Send + 'static,
    ) -> GlobalShortcuts {
        let (tx, rx) = std::sync::mpsc::channel();
        super::super::process::spawn_detached("midulive-shortcuts", move || {
            // SAFETY: llamadas de Win32 sin punteros salvo `msg`, que vive aquí.
            unsafe {
                let _ = tx.send(GetCurrentThreadId());
                let mut failed = Vec::new();
                let mut ids = Vec::new();
                for (ix, s) in shortcuts.iter().enumerate() {
                    let id = ix as i32 + 1;
                    match windows_hotkey(&s.keys) {
                        Some((mods, vk)) if RegisterHotKey(std::ptr::null_mut(), id, mods, vk) != 0 => ids.push((id, s.id.clone())),
                        _ => failed.push(s.keys.clone()),
                    }
                }
                if !failed.is_empty() {
                    on_error(format!("otra app ya usa {}", failed.join(", ")));
                }
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == WM_HOTKEY
                        && let Some((_, name)) = ids.iter().find(|(id, _)| *id as usize == msg.wParam)
                    {
                        on_activate(name);
                    }
                }
                for (id, _) in ids {
                    UnregisterHotKey(std::ptr::null_mut(), id);
                }
            }
        });
        let thread = rx.recv().unwrap_or(0);
        GlobalShortcuts { thread }
    }

    impl Drop for GlobalShortcuts {
        fn drop(&mut self) {
            // SAFETY: sólo despierta la cola de mensajes de ese hilo.
            unsafe {
                PostThreadMessageW(self.thread, WM_QUIT, 0, 0);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{GlobalShortcuts, Shortcut};

    pub fn start(
        _app_id: String,
        _shortcuts: Vec<Shortcut>,
        _on_activate: impl Fn(&str) + Send + 'static,
        on_error: impl FnOnce(String) + Send + 'static,
    ) -> GlobalShortcuts {
        on_error("todavía no en macOS".into());
        GlobalShortcuts {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_translate_for_the_desktop_portal() {
        assert_eq!(xdg_trigger("ctrl-shift-s"), "CTRL+SHIFT+s");
        assert_eq!(xdg_trigger("alt-f9"), "ALT+F9");
        assert_eq!(xdg_trigger("super-k"), "LOGO+k");
    }

    #[test]
    fn keys_translate_for_windows() {
        assert_eq!(windows_hotkey("ctrl-shift-s"), Some((MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT, u32::from(b'S'))));
        assert_eq!(windows_hotkey("f9"), Some((MOD_NOREPEAT, VK_F1 + 8)));
        assert_eq!(windows_hotkey("alt-3"), Some((MOD_NOREPEAT | MOD_ALT, u32::from(b'3'))));
        assert_eq!(windows_hotkey("ctrl-,"), None, "sólo letras, números, F y espacio");
        assert_eq!(windows_hotkey("hyper-k"), None);
    }
}
