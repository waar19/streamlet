//! «Novedades»: lo nuevo de cada versión.
//!
//! Se abre sola la primera vez que arranca una versión nueva sobre una
//! configuración anterior (`UiSettings::seen_version`), no en una instalación
//! nueva, y siempre desde Ajustes. Muestra las versiones que el usuario aún no
//! había visto, de la más nueva a la más antigua.

use super::AppIcon;
use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

/// Una novedad: icono, título y explicación (español, inglés).
struct Item {
    icon: fn() -> Icon,
    title: [&'static str; 2],
    detail: [String; 2],
}

struct Release {
    version: &'static str,
    items: fn() -> Vec<Item>,
}

/// Las versiones con novedades, de la más nueva a la más antigua.
const RELEASES: &[Release] = &[Release { version: "0.4.0", items: release_0_4_0 }];

fn release_0_4_0() -> Vec<Item> {
    // Atajos como se escriben en cada sistema.
    let key = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+" };
    let mut items = vec![
        Item {
            icon: || AppIcon::Volume.icon(),
            title: ["El audio de cada aplicación, aparte", "Each app's audio, on its own"],
            detail: [
                "Con el botón + del mezclador, el navegador, un juego o la música tienen su propio canal y volumen, y dejan de sonar en «Audio del sistema».".into(),
                "Use the mixer's + button to give the browser, a game or your music its own channel and volume; it then leaves “System audio”.".into(),
            ],
        },
        Item {
            icon: || AppIcon::Layers.icon(),
            title: ["Ajustar y ordenar fuentes", "Fit and arrange sources"],
            detail: [
                format!(
                    "Clic derecho sobre una fuente, en la lista o en el lienzo: ajustar al lienzo ({key}F), rellenarlo, centrar, traer al frente o enviar al fondo ({key}↑ y {key}↓; con Mayús, hasta el final)."
                ),
                format!(
                    "Right-click a source, in the list or on the canvas: fit to the canvas ({key}F), fill it, center, bring to front or send to back ({key}↑ and {key}↓; with Shift, all the way)."
                ),
            ],
        },
        Item {
            icon: || Icon::new(IconName::Eye),
            title: ["Ocultar en un solo lienzo", "Hide on one canvas only"],
            detail: [
                "Con el lienzo vertical activo, cada fuente tiene dos ojos, H y V: ocúltala en el horizontal sin tocar el vertical, o al revés.".into(),
                "With the vertical canvas on, each source has two eyes, H and V: hide it on the horizontal canvas and keep it on the vertical one, or the other way round.".into(),
            ],
        },
    ];
    if cfg!(windows) {
        items.push(Item {
            icon: || AppIcon::Monitor.icon(),
            title: ["Primera versión para Windows", "First version for Windows"],
            detail: [
                "Captura de pantallas y ventanas, y codificación por hardware con NVIDIA, AMD e Intel. Es una vista previa: cuéntanos qué falla.".into(),
                "Screen and window capture, and hardware encoding on NVIDIA, AMD and Intel. It is a preview: tell us what breaks.".into(),
            ],
        });
    }
    items
}

/// «1.2.3» → (1, 2, 3); lo que no se entiende cuenta como 0.
fn parse(version: &str) -> (u32, u32, u32) {
    let mut parts = version.trim().split('.').map(|p| p.parse().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

/// Las versiones con novedades posteriores a `seen` y hasta la actual.
fn unseen(seen: &str) -> Vec<&'static Release> {
    let (seen, current) = (parse(seen), parse(env!("CARGO_PKG_VERSION")));
    RELEASES.iter().filter(|r| parse(r.version) > seen && parse(r.version) <= current).collect()
}

/// Si hay novedades que enseñar al arrancar tras actualizar desde `seen`.
pub fn pending(seen: &str) -> bool {
    seen != env!("CARGO_PKG_VERSION") && !unseen(seen).is_empty()
}

/// Abre las novedades desde la versión `seen` (todas las conocidas con `None`).
pub fn open(seen: Option<&str>, window: &mut Window, cx: &mut App) {
    let mut releases = unseen(seen.unwrap_or("0.0.0"));
    if releases.is_empty() {
        // Desde Ajustes: al menos las de la última versión.
        releases.extend(RELEASES.first());
    }
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .w(px(540.))
            .child(body(&releases, cx))
            .footer(DialogFooter::new().child(DialogClose::new().trigger(|b: Button| b.primary().label(tr("Entendido", "Got it")))))
    });
}

fn body(releases: &[&'static Release], cx: &App) -> Div {
    let theme = cx.theme();
    let english = crate::i18n::is_english();
    let pick = |pair: [&'static str; 2]| if english { pair[1] } else { pair[0] };
    v_flex()
        .gap_4()
        .child(
            v_flex()
                .gap_0p5()
                .child(div().text_lg().font_semibold().child(tr("Novedades", "What's new")))
                .child(div().text_sm().text_color(theme.muted_foreground).child(match releases {
                    [only] => trf!("{} {}", "{} {}", crate::APP_NAME, only.version),
                    _ => trf!("Lo nuevo en {} desde tu última versión", "New in {} since your last version", crate::APP_NAME),
                })),
        )
        .children(releases.iter().map(|release| {
            v_flex()
                .gap_3()
                .when(releases.len() > 1, |el| {
                    el.child(div().text_xs().font_medium().text_color(theme.muted_foreground).child(trf!("Versión {}", "Version {}", release.version)))
                })
                .children((release.items)().into_iter().map(|item| {
                    let [es, en] = item.detail;
                    h_flex()
                        .items_start()
                        .gap_3()
                        .child(
                            div()
                                .flex_none()
                                .size(px(30.))
                                .rounded_full()
                                .bg(super::palette::accent().opacity(0.14))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child((item.icon)().size(px(16.)).text_color(super::palette::accent())),
                        )
                        .child(
                            v_flex()
                                .gap_0p5()
                                .min_w_0()
                                .child(div().text_sm().font_medium().child(pick(item.title)))
                                .child(div().text_sm().text_color(theme.muted_foreground).child(if english { en } else { es })),
                        )
                }))
        }))
}

#[cfg(test)]
mod tests {
    use super::{RELEASES, parse, pending};

    #[test]
    fn news_show_once_after_updating() {
        let current = env!("CARGO_PKG_VERSION");
        assert!(!pending(current), "ya vistas");
        assert!(pending(""), "configuración de antes de que existieran las novedades");
        assert!(pending("0.3.0") == (parse(current) >= (0, 4, 0)));
        assert!(!pending("99.0.0"), "una versión más nueva que esta no tiene nada que enseñar");
        assert!(parse("0.10.2") > parse("0.9.9"));
        for release in RELEASES {
            assert!(!(release.items)().is_empty(), "{}", release.version);
        }
    }
}
