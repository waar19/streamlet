//! Claves de un solo directo (Instagram, TikTok): antes de emitir, si la
//! clave ya se usó, se pide la nueva con un enlace a la página donde sale.

use super::main_view::MainView;
use crate::config::Platform;
use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

struct Row {
    id: u64,
    platform: Platform,
    name: String,
    input: Entity<InputState>,
}

pub struct SessionKeys {
    main: WeakEntity<MainView>,
    rows: Vec<Row>,
}

/// Destinos de `config` con id en `ids`, como los pide `open`.
pub fn targets(config: &crate::config::Config, ids: &[u64]) -> Vec<(u64, Platform, String)> {
    config.destinations.iter().filter(|d| ids.contains(&d.id)).map(|d| (d.id, d.platform, d.name.clone())).collect()
}

/// Abre la ventana con esos destinos (id, plataforma, nombre). Al aceptar se
/// guardan las claves pegadas y empieza el directo.
pub fn open(
    main: WeakEntity<MainView>,
    dests: Vec<(u64, Platform, String)>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SessionKeys> {
    let rows: Vec<Row> = dests
        .into_iter()
        .map(|(id, platform, name)| {
            let input = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr("Pega la clave nueva", "Paste the new key")));
            Row { id, platform, name, input }
        })
        .collect();
    let view = cx.new(|_| SessionKeys { main, rows });
    let body = view.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(tr("Clave nueva para este directo", "New key for this stream")).w(px(520.)).child(body.clone())
    });
    view
}

impl SessionKeys {
    /// Guarda lo pegado; lo vacío deja la clave anterior.
    fn save(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<(u64, String)> =
            self.rows.iter().map(|r| (r.id, r.input.read(cx).value().trim().to_string())).collect();
        let Some(main) = self.main.upgrade() else { return };
        main.update(cx, |m, cx| {
            for (id, key) in keys.iter().filter(|(_, k)| !k.is_empty()) {
                m.config.set_session_key(*id, key);
            }
            m.settings_changed(cx);
        });
    }

    /// Guarda y emite.
    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save(cx);
        window.close_dialog(cx);
        if let Some(main) = self.main.upgrade() {
            main.update(cx, |m, cx| m.check_and_start_stream(window, cx));
        }
    }

    /// Pruebas: escribe `key` en cada campo y guarda, sin emitir.
    #[cfg(test)]
    pub fn fill_for_test(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        for row in &self.rows {
            row.input.update(cx, |s, cx| s.set_value(key.to_string(), window, cx));
        }
        self.save(cx);
    }
}

impl Render for SessionKeys {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .debug_selector(|| "session-keys".into())
            .gap_3()
            .child(div().text_sm().text_color(muted).child(tr(
                "Instagram y TikTok dan una clave distinta en cada directo y la anterior ya se usó. Abre su página, copia la clave nueva y pégala aquí. Si lo dejas vacío, se usa la anterior.",
                "Instagram and TikTok give a different key for each stream, and the previous one was already used. Open their page, copy the new key and paste it here. Leave it empty to use the previous one.",
            )))
            .children(self.rows.iter().map(|row| {
                let page = row.platform.live_page();
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().text_sm().font_medium().child(row.name.clone()))
                            .when_some(page, |el, page| {
                                el.child(
                                    Button::new(SharedString::from(format!("session-key-open-{}", row.id)))
                                        .ghost()
                                        .xsmall()
                                        .label(tr("Abrir su página", "Open its page"))
                                        .on_click(move |_, _, cx| cx.open_url(page)),
                                )
                            }),
                    )
                    .child(Input::new(&row.input).small())
            }))
            .child(
                h_flex()
                    .gap_2()
                    .pt_1()
                    .child(div().flex_1())
                    .child(Button::new("session-keys-cancel").ghost().small().label(tr("Cancelar", "Cancel")).on_click(
                        |_, window, cx| window.close_dialog(cx),
                    ))
                    .child(
                        Button::new("session-keys-go")
                            .primary()
                            .small()
                            .label(tr("Emitir", "Go live"))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.go(window, cx))),
                    ),
            )
    }
}
