//! Ventana «Acerca de»: versión, copyright, licencia y enlaces.
//!
//! Son los avisos legales que pide la GPL-3.0 a una app con interfaz (sección 0,
//! «Appropriate Legal Notices»): el copyright, que no hay garantía, que se puede
//! redistribuir con esa licencia y cómo leerla. Aquí va también la atribución que
//! exigen los términos adicionales de `NOTICE.md` a quien parta de Midulive: en
//! una versión con marca propia, «Based on Midulive by midudev (…)» y que no es la
//! oficial. Los enlaces llevan al código de esta versión (`APP_REPO`).

use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::{APP_NAME, APP_REPO as REPO, ORIGINAL_REPO};

pub fn open(window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    window.open_dialog(cx, |dialog, _, cx| dialog.w(px(460.)).child(body(cx)));
}

fn body(cx: &App) -> Div {
    let theme = cx.theme();
    let link = |id: &'static str, label: &'static str, url: String| {
        Button::new(id).xsmall().ghost().icon(IconName::ExternalLink).label(label).on_click(move |_, _, cx| cx.open_url(&url))
    };
    v_flex()
        .gap_3()
        .items_center()
        .text_center()
        .pb_2()
        .child(
            v_flex()
                .items_center()
                .child(div().text_lg().font_semibold().child(APP_NAME))
                .child(div().text_sm().text_color(theme.muted_foreground).child(if crate::is_derived() {
                    trf!("Versión {}", "Version {}", env!("CARGO_PKG_VERSION"))
                } else {
                    trf!("Versión {} · por midudev", "Version {} · by midudev", env!("CARGO_PKG_VERSION"))
                })),
        )
        .when(crate::is_derived(), |this| {
            this.child(
                v_flex()
                    .items_center()
                    .gap_1()
                    .child(div().text_sm().child(format!("Based on Midulive by midudev ({ORIGINAL_REPO})")))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(trf!(
                        "{APP_NAME} es una versión modificada de Midulive: no es la oficial ni la respalda su autor.",
                        "{APP_NAME} is a modified version of Midulive: it is not the official one, nor endorsed by its author."
                    ))),
            )
        })
        .child(div().text_sm().child("Copyright © 2026 Miguel Ángel Durán (midudev)"))
        .child(div().text_xs().text_color(theme.muted_foreground).child(tr(
            "Software libre: puedes redistribuirlo y modificarlo según la GNU General Public License versión 3, \
             con los términos adicionales de atribución y marca de NOTICE.md. Se ofrece SIN NINGUNA GARANTÍA.",
            "Free software: you can redistribute and modify it under the GNU General Public License version 3, \
             with the additional attribution and trademark terms in NOTICE.md. It comes with ABSOLUTELY NO WARRANTY.",
        )))
        .child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .justify_center()
                .child(link("about-source", tr("Código fuente", "Source code"), REPO.into()))
                .child(link("about-license", tr("Licencia", "License"), format!("{REPO}/blob/main/LICENSE")))
                .child(link("about-notice", tr("Términos adicionales", "Additional terms"), format!("{REPO}/blob/main/NOTICE.md")))
                .child(link(
                    "about-third-party",
                    tr("Licencias de terceros", "Third-party licenses"),
                    format!("{REPO}/blob/main/THIRD_PARTY_LICENSES.md"),
                ))
                .when(crate::is_derived(), |this| {
                    this.child(link("about-original", tr("Midulive original", "Original Midulive"), ORIGINAL_REPO.into()))
                }),
        )
}
