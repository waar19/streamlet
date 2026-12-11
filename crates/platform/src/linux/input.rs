//! Botones extra del ratón. En Linux todavía no se capturan (pendiente: portal
//! GlobalShortcuts o libinput); la configuración se guarda igual.

/// Primer botón que se puede asignar (los dos primeros son el izquierdo y el derecho).
pub const FIRST_EXTRA_BUTTON: i64 = 2;

pub struct MouseButtonHook;

impl MouseButtonHook {
    pub fn start(_on_press: impl Fn(i64) + Send + 'static) -> Self {
        log::info!("Los botones del ratón todavía no se capturan en Linux");
        Self
    }

    pub fn set_buttons(&self, _buttons: impl IntoIterator<Item = i64>) {}

    pub fn set_learning(&self, _on: bool) {}
}

/// En Linux no hace falta un permiso de Accesibilidad.
pub fn has_permission() -> bool {
    true
}

pub const PERMISSION_SETTINGS_URL: &str = "";

pub fn request_permission() {}
