//! Las preguntas de confirmación (`window.prompt`) con el aspecto de la app.
//!
//! En macOS salen las del sistema. En Linux y Windows GPUI dibuja una de
//! reserva blanca que no sigue el tema; con [`install`] se dibujan como los
//! demás diálogos de la app: mismo fondo, borde, radio y botones. Intro
//! elige el botón principal y Escape cancela.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

/// Usa estas preguntas en vez de la de reserva de GPUI (no en macOS).
pub fn install(cx: &mut App) {
    if cfg!(not(target_os = "macos")) {
        cx.set_prompt_builder(build);
    }
}

fn build(
    level: PromptLevel,
    message: &str,
    detail: Option<&str>,
    actions: &[PromptButton],
    handle: PromptHandle,
    window: &mut Window,
    cx: &mut App,
) -> RenderablePromptHandle {
    let view = cx.new(|cx| ThemedPrompt {
        level,
        message: message.to_string().into(),
        detail: detail.map(|d| SharedString::from(d.to_string())),
        actions: actions.to_vec(),
        focus: cx.focus_handle(),
    });
    handle.with_view(view, window, cx)
}

/// Qué botón cancela (el marcado como tal o, si ninguno, el último) y cuál es
/// el principal (el primero que no cancela). Las llamadas de la app pasan
/// los botones como texto, con «Cancelar» al final.
pub fn roles(actions: &[PromptButton]) -> (Option<usize>, Option<usize>) {
    let cancel = actions.iter().position(PromptButton::is_cancel).or_else(|| (actions.len() > 1).then(|| actions.len() - 1));
    let primary = (0..actions.len()).find(|ix| Some(*ix) != cancel);
    (cancel, primary)
}

struct ThemedPrompt {
    level: PromptLevel,
    message: SharedString,
    detail: Option<SharedString>,
    actions: Vec<PromptButton>,
    focus: FocusHandle,
}

impl EventEmitter<PromptResponse> for ThemedPrompt {}

impl Focusable for ThemedPrompt {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ThemedPrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (cancel, primary) = roles(&self.actions);
        let (icon, tint) = match self.level {
            PromptLevel::Info => (IconName::Info, theme.primary),
            PromptLevel::Warning => (IconName::TriangleAlert, super::palette::warn()),
            PromptLevel::Critical => (IconName::CircleX, super::palette::live()),
        };
        // Los botones van como en los demás diálogos: cancelar a la izquierda.
        let mut order: Vec<usize> = (0..self.actions.len()).filter(|ix| Some(*ix) != primary).collect();
        order.extend(primary);
        let buttons = order.into_iter().map(|ix| {
            let label = self.actions[ix].label().clone();
            let button = Button::new(("prompt-button", ix)).small().label(label);
            let button = if Some(ix) == primary {
                if self.level == PromptLevel::Critical { button.danger() } else { button.primary() }
            } else {
                button.ghost()
            };
            button.on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(PromptResponse(ix));
                cx.stop_propagation();
            }))
        });
        let card = v_flex()
            .id("prompt")
            .debug_selector(|| "prompt".into())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(move |_, event: &KeyDownEvent, _, cx| {
                let answer = match event.keystroke.key.as_str() {
                    "escape" => cancel.or(primary),
                    "enter" => primary,
                    _ => None,
                };
                if let Some(ix) = answer {
                    cx.emit(PromptResponse(ix));
                    cx.stop_propagation();
                }
            }))
            .occlude()
            .w(px(440.))
            .p_5()
            .gap_4()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius_lg)
            .shadow_lg()
            .child(
                h_flex()
                    .items_start()
                    .gap_3()
                    .child(Icon::new(icon).with_size(px(18.)).text_color(tint).flex_none().mt_0p5())
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap_1p5()
                            .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(self.message.clone()))
                            .children(self.detail.clone().map(|detail| {
                                div().text_sm().text_color(theme.muted_foreground).whitespace_normal().child(detail)
                            })),
                    ),
            )
            .child(h_flex().justify_end().gap_2().children(buttons));
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            // Como el fondo de los diálogos de la app: oscurece sin taparlo todo.
            .bg(theme.overlay)
            .child(card)
    }
}

#[cfg(test)]
mod tests {
    // Sin `super::*`: el `test` de gpui_kit taparía el de la biblioteca estándar.
    use super::roles;
    use gpui_kit::PromptButton;

    #[test]
    fn cancel_is_the_marked_button_or_else_the_last() {
        let texts = [PromptButton::new("Emitir igualmente"), PromptButton::new("Cancelar")];
        assert_eq!(roles(&texts), (Some(1), Some(0)));
        let marked = [PromptButton::cancel("Cancelar"), PromptButton::new("Detener y salir")];
        assert_eq!(roles(&marked), (Some(0), Some(1)));
        assert_eq!(roles(&[PromptButton::new("Vale")]), (None, Some(0)), "un solo botón es el principal");
        assert_eq!(roles(&[]), (None, None));
    }
}
