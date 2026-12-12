//! Los atajos que se pueden cambiar (Ajustes → General) y, si se activa, que
//! funcionan con la ventana en segundo plano. Se guardan como las teclas de
//! GPUI («ctrl-shift-s»); el portal del escritorio y Windows usan los suyos.

use crate::i18n::tr;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ShortcutAction {
    ToggleStream,
    ToggleRecord,
    ToggleMic,
    SaveClip,
    SaveShort,
    /// Modo estudio: la escena preparada pasa a directo.
    StudioGoLive,
}

impl ShortcutAction {
    pub const ALL: [ShortcutAction; 6] = [
        ShortcutAction::ToggleStream,
        ShortcutAction::ToggleRecord,
        ShortcutAction::ToggleMic,
        ShortcutAction::SaveClip,
        ShortcutAction::SaveShort,
        ShortcutAction::StudioGoLive,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ShortcutAction::ToggleStream => tr("Emitir o parar", "Go live or stop"),
            ShortcutAction::ToggleRecord => tr("Grabar o parar", "Record or stop"),
            ShortcutAction::ToggleMic => tr("Silenciar el micrófono", "Mute the microphone"),
            ShortcutAction::SaveClip => tr("Guardar el último minuto (clip)", "Save the last minute (clip)"),
            ShortcutAction::SaveShort => tr("Guardar el último minuto (short)", "Save the last minute (short)"),
            ShortcutAction::StudioGoLive => tr("Pasar a directo (modo estudio)", "Go live with it (studio mode)"),
        }
    }

    /// Nombre estable (para el portal del escritorio).
    pub fn id(self) -> &'static str {
        match self {
            ShortcutAction::ToggleStream => "toggle-stream",
            ShortcutAction::ToggleRecord => "toggle-record",
            ShortcutAction::ToggleMic => "toggle-mic",
            ShortcutAction::SaveClip => "save-clip",
            ShortcutAction::SaveShort => "save-short",
            ShortcutAction::StudioGoLive => "studio-go-live",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }

    /// El de siempre: Ctrl (⌘ en macOS) + Mayús + una letra.
    pub fn default_keys(self) -> String {
        let letter = match self {
            ShortcutAction::ToggleStream => "s",
            ShortcutAction::ToggleRecord => "r",
            ShortcutAction::ToggleMic => "m",
            ShortcutAction::SaveClip => "c",
            ShortcutAction::SaveShort => "x",
            // T de transición.
            ShortcutAction::StudioGoLive => "t",
        };
        format!("{}-shift-{letter}", primary())
    }
}

/// La tecla de los atajos: ⌘ en macOS, Ctrl en los demás.
fn primary() -> &'static str {
    if cfg!(target_os = "macos") { "cmd" } else { "ctrl" }
}

/// Atajos que la app usa para otras cosas y no se pueden tomar.
fn reserved() -> Vec<String> {
    let p = primary();
    let mut keys: Vec<String> = ["q", ",", "+", "=", "-", "z", "shift-z", "y", "c", "v", "f", "up", "down", "shift-up", "shift-down", "a", "x"]
        .iter()
        .map(|k| format!("{p}-{k}"))
        .collect();
    keys.extend((1..=9).map(|n| format!("{p}-{n}")));
    keys
}

/// Los atajos elegidos: lo que no está aquí lleva el de siempre; uno vacío,
/// ninguno.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shortcuts {
    pub keys: BTreeMap<ShortcutAction, String>,
    /// También con la ventana en segundo plano (portal del escritorio o Windows).
    pub global: bool,
}

impl Shortcuts {
    pub fn get(&self, action: ShortcutAction) -> Option<String> {
        match self.keys.get(&action) {
            Some(keys) if keys.is_empty() => None,
            Some(keys) => Some(keys.clone()),
            None => Some(action.default_keys()),
        }
    }

    /// Todos los que tienen teclas.
    pub fn active(&self) -> Vec<(ShortcutAction, String)> {
        ShortcutAction::ALL.into_iter().filter_map(|a| Some((a, self.get(a)?))).collect()
    }

    /// Cambia el de `action` si vale (`None`: quitarlo). Si no, por qué.
    pub fn set(&mut self, action: ShortcutAction, keys: Option<&str>) -> Result<(), String> {
        let Some(keys) = keys else {
            self.keys.insert(action, String::new());
            return Ok(());
        };
        let keys = normalize(keys)?;
        if reserved().contains(&keys) {
            return Err(tr("La app ya usa ese atajo para otra cosa", "The app already uses that shortcut for something else").into());
        }
        if let Some(other) = ShortcutAction::ALL.into_iter().find(|a| *a != action && self.get(*a).as_deref() == Some(&keys)) {
            return Err(trf!("Ya lo usa «{}»", "Already used by “{}”", other.label()));
        }
        if keys == action.default_keys() {
            self.keys.remove(&action);
        } else {
            self.keys.insert(action, keys);
        }
        Ok(())
    }
}

const MODIFIERS: [&str; 5] = ["ctrl", "alt", "shift", "cmd", "super"];

/// «shift-ctrl-K» → «ctrl-shift-k». Hace falta Ctrl, Alt o ⌘ (o una tecla F):
/// una letra sola se escribiría en el chat.
pub fn normalize(keys: &str) -> Result<String, String> {
    let parts: Vec<String> = keys.trim().split('-').filter(|p| !p.is_empty()).map(|p| p.to_lowercase()).collect();
    let Some((key, mods)) = parts.split_last() else {
        return Err(tr("Pulsa una combinación de teclas", "Press a key combination").into());
    };
    if MODIFIERS.contains(&key.as_str()) {
        return Err(tr("Falta una tecla además de Ctrl, Alt o Mayús", "Add a key besides Ctrl, Alt or Shift").into());
    }
    let function = key.len() >= 2 && key.starts_with('f') && key[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n));
    let strong = mods.iter().any(|m| matches!(m.as_str(), "ctrl" | "alt" | "cmd" | "super"));
    if !strong && !function {
        return Err(tr("Usa Ctrl o Alt con la tecla (o una tecla F)", "Use Ctrl or Alt with the key (or an F key)").into());
    }
    let mut out: Vec<&str> = MODIFIERS.iter().copied().filter(|m| mods.iter().any(|x| x == m)).collect();
    out.push(key);
    Ok(out.join("-"))
}

/// Cómo se ve en pantalla: «Ctrl+Mayús+S».
pub fn display(keys: &str) -> String {
    keys.split('-')
        .map(|part| match part {
            "ctrl" => tr("Ctrl", "Ctrl").to_string(),
            "shift" => tr("Mayús", "Shift").to_string(),
            "alt" => if cfg!(target_os = "macos") { "⌥".into() } else { "Alt".into() },
            "cmd" => "⌘".into(),
            "super" => "Super".into(),
            "space" => tr("Espacio", "Space").to_string(),
            key => key.to_uppercase(),
        })
        .collect::<Vec<_>>()
        .join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_usual_ones_and_can_be_removed() {
        let mut s = Shortcuts::default();
        let p = primary();
        assert_eq!(s.get(ShortcutAction::ToggleStream), Some(format!("{p}-shift-s")));
        s.set(ShortcutAction::ToggleMic, None).unwrap();
        assert_eq!(s.get(ShortcutAction::ToggleMic), None, "sin atajo");
        assert_eq!(s.active().len(), ShortcutAction::ALL.len() - 1);
        s.set(ShortcutAction::ToggleMic, Some(&format!("{p}-shift-m"))).unwrap();
        assert!(s.keys.is_empty(), "volver al de siempre no guarda nada");
    }

    #[test]
    fn a_shortcut_needs_a_modifier_and_cannot_clash() {
        let mut s = Shortcuts::default();
        assert!(s.set(ShortcutAction::ToggleMic, Some("m")).is_err(), "una letra sola se escribiría");
        assert!(s.set(ShortcutAction::ToggleMic, Some("shift-m")).is_err());
        assert!(s.set(ShortcutAction::ToggleMic, Some("ctrl")).is_err(), "sólo modificadores");
        s.set(ShortcutAction::ToggleMic, Some("F9")).unwrap();
        assert_eq!(s.get(ShortcutAction::ToggleMic).as_deref(), Some("f9"), "las teclas F valen solas");
        let p = primary();
        let e = s.set(ShortcutAction::SaveClip, Some(&format!("{p}-shift-s"))).unwrap_err();
        assert!(e.contains(ShortcutAction::ToggleStream.label()), "{e}");
        assert!(s.set(ShortcutAction::SaveClip, Some(&format!("{p}-z"))).is_err(), "deshacer es de la app");
        s.set(ShortcutAction::SaveClip, Some("shift-alt-K")).unwrap();
        assert_eq!(s.get(ShortcutAction::SaveClip).as_deref(), Some("alt-shift-k"), "en orden fijo y minúsculas");
    }

    #[test]
    fn shortcuts_read_well() {
        assert_eq!(display("ctrl-shift-s"), format!("Ctrl+{}+S", tr("Mayús", "Shift")));
        assert_eq!(ShortcutAction::from_id("save-short"), Some(ShortcutAction::SaveShort));
    }
}
