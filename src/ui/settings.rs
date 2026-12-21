//! Ventana de ajustes: destinos de emisión, codificador, vídeo, audio y grabación.

use super::main_view::{MainView, UploadTest, on};
use super::twitch::lucide;
use super::{AppIcon, palette};
use crate::i18n::{tr, tr_os};
use crate::shortcuts::ShortcutAction;
use crate::config::{
    AUDIO_BITRATES, Canvas, Destination, EncoderKind, FRAME_RATES, H264Profile, MouseAction, Platform, RESOLUTIONS,
    RateControl,
    Content, RecordCodec, RecordFormat, RecordQuality, VERTICAL_RESOLUTIONS, YouTubeClient,
};
use crate::engine::devices::{self, DeviceInfo};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

struct DestInputs {
    id: u64,
    name: Entity<InputState>,
    server: Entity<InputState>,
    key: Entity<InputState>,
}

pub struct SettingsView {
    main: Entity<MainView>,
    tab: usize,
    /// Destino desplegado en Emisión (sólo uno a la vez).
    expanded: Option<u64>,
    dests: Vec<DestInputs>,
    bitrate: Entity<InputState>,
    vertical_bitrate: Entity<InputState>,
    record_dir: Entity<InputState>,
    /// Cliente OAuth de YouTube: Client ID y secreto.
    youtube_client: [Entity<InputState>; 2],
    /// Canal de Kick, Client ID y secreto de su app.
    kick_fields: [Entity<InputState>; 3],
    twitch_client: Entity<InputState>,
    /// Tamaño de la interfaz: se aplica al soltar el slider (si cambiara mientras
    /// se arrastra, el slider cambiaría de tamaño bajo el ratón).
    zoom: Entity<SliderState>,
    /// Idioma de los textos de ejemplo de los campos (se puede cambiar con Ajustes abierto).
    english: bool,
    /// Por qué no vale lo escrito en un campo (no se guarda hasta que valga).
    errors: InputErrors,
    /// Atajo esperando sus teclas nuevas (las intercepta antes que la app).
    capturing: Option<(ShortcutAction, Subscription)>,
    /// Por qué no se pudo poner el último atajo pulsado.
    shortcut_error: Option<(ShortcutAction, String)>,
    _subs: Vec<Subscription>,
}

#[derive(Default)]
struct InputErrors {
    bitrate: Option<String>,
    vertical_bitrate: Option<String>,
    record_dir: Option<String>,
}

/// Un campo con, debajo, por qué no vale lo escrito.
fn with_error(field: impl IntoElement, error: &Option<String>) -> Div {
    v_flex().gap_1().child(field).when_some(error.clone(), |el, error| {
        el.child(div().text_xs().text_color(palette::warn()).child(error))
    })
}

/// Aviso de un destino cuyo máximo baja el bitrate de su lienzo (todos sus
/// destinos reciben el mismo vídeo).
fn bitrate_cap_note(config: &crate::config::Config, dest: &Destination) -> Option<String> {
    if !dest.enabled || dest.uses_enhanced(config) {
        return None;
    }
    let canvas = config.dest_canvas(dest);
    let wanted = config.canvas_bitrate(canvas);
    let max = dest.platform.max_bitrate_kbps();
    (max < wanted).then(|| {
        trf!(
            "{} admite hasta {max} kbps: este lienzo se emitirá a {max} kbps en vez de {wanted}, también en sus otros destinos.",
            "{} accepts up to {max} kbps: this canvas will stream at {max} kbps instead of {wanted}, on its other destinations too.",
            dest.platform.label()
        )
    })
}

#[cfg(test)]
#[core::prelude::v1::test]
fn a_platform_cap_is_explained() {
    let mut config = crate::config::Config::default();
    config.output.video_bitrate_kbps = 100_000;
    let mut dest = config.destinations[0].clone();
    dest.enabled = true;
    dest.enhanced = false;
    let note = bitrate_cap_note(&config, &dest).expect("100 Mbps supera cualquier máximo");
    assert!(note.contains(&dest.platform.max_bitrate_kbps().to_string()), "{note}");
    config.output.video_bitrate_kbps = 2000;
    assert_eq!(bitrate_cap_note(&config, &dest), None);
}

/// Retrasos del micrófono que se ofrecen (ms), con el actual si es otro.
fn mic_delay_options(current: u32) -> Vec<(String, u32)> {
    let mut options = vec![0, 50, 100, 150, 200, 250, 300, 400, 500, 750, 1000];
    if !options.contains(&current) {
        options.push(current);
        options.sort_unstable();
    }
    options
        .into_iter()
        .map(|ms| (if ms == 0 { tr("Sin retraso", "No delay").to_string() } else { format!("{ms} ms") }, ms))
        .collect()
}

/// Intervalos de keyframe que se ofrecen: 1-4 s y, si es otro (importado de
/// OBS, por ejemplo), también el actual, para que no salga «—».
fn keyframe_options(current: u32) -> Vec<(String, u32)> {
    let mut options: Vec<u32> = (1..=4).collect();
    if !options.contains(&current) {
        options.push(current);
        options.sort_unstable();
    }
    options.into_iter().map(|s| (format!("{s} s"), s)).collect()
}

#[cfg(test)]
#[core::prelude::v1::test]
fn an_imported_keyframe_interval_is_listed() {
    assert_eq!(keyframe_options(2).len(), 4);
    let options = keyframe_options(10);
    assert_eq!(options.last(), Some(&("10 s".to_string(), 10)));
}

/// Textos de ejemplo de los campos de Kick: canal, Client ID y secreto.
fn kick_placeholders() -> [&'static str; 3] {
    [
        tr("Nombre del canal (p. ej. midudev)", "Channel name (e.g. midudev)"),
        "Client ID",
        tr("Secreto del cliente", "Client secret"),
    ]
}

pub fn open(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    open_tab(m, 0, window, cx);
}

pub fn open_tab(m: &mut MainView, tab: usize, window: &mut Window, cx: &mut Context<MainView>) {
    open_with(m, tab, None, window, cx);
}

/// Abre Ajustes → Emisión con el destino `id` desplegado (para ponerle la clave).
pub fn open_destination(m: &mut MainView, id: u64, window: &mut Window, cx: &mut Context<MainView>) {
    open_with(m, 0, Some(id), window, cx);
}

fn open_with(m: &mut MainView, tab: usize, expanded: Option<u64>, window: &mut Window, cx: &mut Context<MainView>) {
    if window.has_active_dialog(cx) {
        return;
    }
    let main = cx.entity();
    let config = m.config.clone();
    let twitch = m.twitch.clone();
    let youtube = m.youtube.clone();
    let live = m.live_signal.clone();
    let view = cx.new(|cx| {
        let mut view = SettingsView::new(main, twitch, youtube, live, &config, window, cx);
        view.tab = tab.min(SECTIONS - 1);
        view.expanded = expanded;
        view
    });
    // La capa del diálogo se reconstruye con cada frame de la ventana (el preview
    // pinta 30-60 por segundo): barra lateral y cuerpo van cacheados y sólo se rehacen al cambiar.
    let nav = cx.new(|cx| SettingsNav { _sub: cx.observe(&view, |_, _, cx| cx.notify()), view: view.clone() });
    window.open_dialog(cx, move |dialog, window, _| {
        // Alto fijo (lo que no cabe se desplaza): al cambiar de sección el diálogo no salta.
        let height = (window.viewport_size().height - px(DIALOG_RESERVED)).min(px(DIALOG_HEIGHT)).max(px(200.));
        // Con la interfaz agrandada, la ventana tiene menos sitio: no se sale de ella.
        let width = px(DIALOG_WIDTH).min(window.viewport_size().width - px(32.));
        dialog.w(width).p_0().child(
            h_flex()
                .debug_selector(|| "settings-dialog".into())
                .h(height)
                .child(AnyView::from(nav.clone()).cached(StyleRefinement::default().flex_none().w(px(NAV_WIDTH)).h_full()))
                .child(AnyView::from(view.clone()).cached(StyleRefinement::default().flex_1().min_w_0().h_full())),
        )
    });
}

const SECTIONS: usize = 6;
const DIALOG_WIDTH: f32 = 880.;
const DIALOG_HEIGHT: f32 = 640.;
/// Lo que queda libre arriba y abajo del diálogo de Ajustes.
const DIALOG_RESERVED: f32 = 80.;
const NAV_WIDTH: f32 = 208.;

/// Secciones de Ajustes, en el idioma actual y en el orden de la barra lateral
/// (`open_tab` recibe su índice).
fn tabs() -> [&'static str; SECTIONS] {
    [
        tr("Emisión", "Stream"),
        tr("Salida", "Output"),
        tr("Vídeo", "Video"),
        tr("Audio", "Audio"),
        tr("Grabación", "Recording"),
        tr("General", "General"),
    ]
}

/// Dónde se apaga la calidad automática, para los avisos del directo.
pub fn auto_quality_place() -> String {
    format!("{} → {} → {}", tr("Ajustes", "Settings"), tabs()[1], network_group())
}

/// Grupo de la pestaña «Salida» con la calidad automática.
fn network_group() -> &'static str {
    tr("Red", "Network")
}

/// La subida con la que decide la calidad automática y cómo medirla otra vez.
pub fn upload_note(upload_kbps: Option<u32>) -> String {
    match upload_kbps {
        Some(kbps) => trf!(
            "La calidad automática usa un presupuesto de {:.1} Mbps. Para actualizarlo pulsa «Medir» fuera del directo.",
            "Automatic quality uses a budget of {:.1} Mbps. Select “Measure” while offline to update it.",
            kbps as f64 / 1000.0
        ),
        None => tr(
            "Aún no hay subida guardada: se aprende en el primer directo o pulsando «Medir» arriba.",
            "No upload saved yet: it's learned in your first stream or by pressing «Measure» above.",
        )
        .into(),
    }
}

/// En Linux: si el sistema usa otro control de congestión pero tiene BBR, cómo
/// activarlo. Con servidores lejanos y pérdidas (Kick desde Latinoamérica, por
/// ejemplo) cubic frena en cada pérdida y BBR no.
pub fn bbr_hint(current: Option<&str>, installed: bool) -> Option<String> {
    let current = current.filter(|c| *c != "bbr" && installed)?;
    Some(trf!(
        "Tu sistema usa «{}» para la red. Si el directo sube y baja de bitrate, BBR suele aguantar mucho más con servidores lejanos: sudo modprobe tcp_bbr && sudo sysctl -w net.ipv4.tcp_congestion_control=bbr",
        "Your system uses «{}» for networking. If the stream's bitrate keeps dropping, BBR usually holds up much better with distant servers: sudo modprobe tcp_bbr && sudo sysctl -w net.ipv4.tcp_congestion_control=bbr",
        current
    ))
}

/// `bbr_hint` con lo que tiene este equipo.
fn bbr_hint_here() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        // Si la app puede elegir BBR por su cuenta, ya lo usa: nada que pedir.
        if ::platform::net::bbr_allowed() {
            return None;
        }
        bbr_hint(::platform::net::congestion_control().as_deref(), ::platform::net::bbr_installed())
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Lo que se ajusta en cada sección, bajo su título.
fn section_lead(ix: usize) -> &'static str {
    match ix {
        0 => tr("Adónde va el directo y con qué clave.", "Where your stream goes, and with which key."),
        1 => tr("Cómo se codifican el vídeo y el audio de la emisión.", "How the stream's video and audio are encoded."),
        2 => tr("Resolución, fotogramas y lienzo vertical.", "Resolution, frame rate and the vertical canvas."),
        3 => tr_os(["Micrófono y sonido del Mac.", "Microphone and Mac sound."], [
            "Micrófono y sonido del ordenador.",
            "Microphone and computer sound.",
        ]),
        4 => tr("Dónde y con qué calidad se guardan las grabaciones.", "Where recordings go, and at what quality."),
        _ => tr_os(
            ["Idioma, tamaño, notificaciones y botones del ratón.", "Language, size, notifications and mouse buttons."],
            ["Idioma y tamaño de la interfaz.", "Language and interface size."],
        ),
    }
}

fn section_icon(ix: usize) -> Icon {
    match ix {
        0 => AppIcon::Radio.icon(),
        1 => lucide("settings-2"),
        2 => AppIcon::Monitor.icon(),
        3 => AppIcon::Volume.icon(),
        4 => AppIcon::Record.icon(),
        _ => lucide("settings"),
    }
}

/// Barra lateral de Ajustes (cacheada aparte del cuerpo).
struct SettingsNav {
    view: Entity<SettingsView>,
    _sub: Subscription,
}

impl Render for SettingsNav {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.view.read(cx);
        let selected = view.tab;
        let active = view.main.read(cx).config.destinations.iter().filter(|d| d.enabled).count();
        let main_weak = view.main.downgrade();
        let theme = cx.theme();
        // El diálogo tiene las esquinas redondeadas y un borde de 1 px: el fondo las sigue.
        let radius = theme.radius_lg - px(1.);
        v_flex()
            .size_full()
            .px_3()
            .pt_5()
            .pb_4()
            .gap_0p5()
            .bg(theme.title_bar)
            .border_r_1()
            .border_color(theme.border)
            .rounded_tl(radius)
            .rounded_bl(radius)
            .child(div().px_2().pb_4().text_lg().font_semibold().child(tr("Ajustes", "Settings")))
            .children((0..SECTIONS).map(|ix| {
                let on = ix == selected;
                let view = self.view.clone();
                h_flex()
                    .id(("settings-section", ix))
                    .debug_selector(move || format!("settings-section-{ix}"))
                    .h(px(34.))
                    .px_2p5()
                    .gap_2p5()
                    .rounded(theme.radius)
                    .text_sm()
                    .cursor_pointer()
                    .map(|el| {
                        if on {
                            el.bg(palette::row_selected()).text_color(theme.foreground).font_medium()
                        } else {
                            el.text_color(theme.muted_foreground).hover(|s| s.bg(palette::row_hover()).text_color(theme.foreground))
                        }
                    })
                    .child(section_icon(ix).size(px(16.)).text_color(if on { palette::accent() } else { theme.muted_foreground }))
                    .child(div().flex_1().child(tabs()[ix]))
                    // Destinos activos: se ve de un vistazo adónde saldría el directo.
                    .when(ix == 0 && active > 0, |el| {
                        el.child(
                            div()
                                .px_1p5()
                                .rounded_full()
                                .bg(palette::ok().opacity(0.14))
                                .text_xs()
                                .font_medium()
                                .text_color(palette::ok())
                                .child(active.to_string()),
                        )
                    })
                    .on_click(move |_, _, cx| view.update(cx, |this, cx| this.set_tab(ix, cx)))
            }))
            .child(div().flex_1())
            .child(
                v_flex()
                    .gap_0p5()
                    .items_start()
                    // Sin barra de menús en Linux y Windows, «Acerca de» se abre desde aquí.
                    .child(
                        div().debug_selector(|| "settings-setup-wizard".into()).child(
                            Button::new("settings-setup-wizard")
                                .ghost()
                                .xsmall()
                                .icon(AppIcon::Wrench.icon())
                                .label(tr("Asistente de configuración", "Setup assistant"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    super::setup_wizard::open(main_weak.clone(), window, cx);
                                }),
                        ),
                    )
                    .child(
                        Button::new("settings-whats-new")
                            .ghost()
                            .xsmall()
                            .icon(AppIcon::Sparkles.icon())
                            .label(tr("Novedades", "What's new"))
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                                super::whats_new::open(None, window, cx);
                            }),
                    )
                    .child(
                        Button::new("settings-about")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Info)
                            .label(tr(concat!("Acerca de ", app_name!()), concat!("About ", app_name!())))
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                                super::about::open(window, cx);
                            }),
                    )
                    .child(div().px_2().text_xs().text_color(theme.muted_foreground).child(concat!(app_name!(), " ", env!("CARGO_PKG_VERSION")))),
            )
    }
}

impl SettingsView {
    fn new(
        main: Entity<MainView>,
        twitch: Entity<super::twitch::Twitch>,
        youtube: Entity<super::youtube::YouTube>,
        live: Entity<super::main_view::Ticker>,
        config: &crate::config::Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subs = vec![
            // Al conectar Twitch la clave cambia fuera de este formulario: se refleja aquí.
            cx.observe_in(&main, window, |this: &mut Self, main, window, cx| {
                this.sync_dest_inputs(&main, window, cx);
                this.sync_placeholders(window, cx);
                cx.notify();
            }),
            cx.observe(&twitch, |_, _, cx| cx.notify()),
            cx.observe(&youtube, |_, _, cx| cx.notify()),
            // Estado de Enhanced Broadcasting durante el directo.
            cx.observe(&live, |_, _, cx| cx.notify()),
            // Al cerrar Ajustes deja de esperar el botón del ratón que se iba a asignar.
            cx.on_release(|this: &mut Self, cx| {
                this.main.update(cx, |m, cx| {
                    if m.mouse_learning {
                        m.learn_mouse_button(false, cx);
                    }
                })
            }),
        ];
        let bitrate = cx.new(|cx| {
            InputState::new(window, cx).default_value(config.output.video_bitrate_kbps.to_string()).placeholder("6000")
        });
        subs.push(cx.subscribe(&bitrate, |this: &mut Self, state, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Change) {
                return;
            }
            let parsed = crate::config::parse_bitrate(&state.read(cx).value(), crate::config::VIDEO_BITRATE_RANGE);
            this.errors.bitrate = parsed.as_ref().err().cloned();
            if let Ok(kbps) = parsed {
                this.main.update(cx, |m, cx| {
                    m.config.output.video_bitrate_kbps = kbps;
                    m.settings_changed(cx);
                });
            }
            cx.notify();
        }));
        let vertical_bitrate = cx.new(|cx| {
            InputState::new(window, cx).default_value(config.vertical.bitrate_kbps.to_string()).placeholder("6000")
        });
        subs.push(cx.subscribe(&vertical_bitrate, |this: &mut Self, state, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Change) {
                return;
            }
            let parsed = crate::config::parse_bitrate(&state.read(cx).value(), crate::config::VERTICAL_BITRATE_RANGE);
            this.errors.vertical_bitrate = parsed.as_ref().err().cloned();
            if let Ok(kbps) = parsed {
                this.main.update(cx, |m, cx| {
                    m.config.vertical.bitrate_kbps = kbps;
                    m.settings_changed(cx);
                });
            }
            cx.notify();
        }));
        let range = crate::config::UiSettings::ZOOM_RANGE;
        let zoom = cx.new(|_| {
            SliderState::new().min(*range.start()).max(*range.end()).step(0.05).default_value(config.ui.zoom())
        });
        subs.push(cx.subscribe_in(&zoom, window, |this: &mut Self, _, ev: &SliderEvent, window, cx| match ev {
            SliderEvent::Change(_) => cx.notify(),
            SliderEvent::Release(value) => {
                let value = value.start();
                this.main.update(cx, |m, cx| m.set_zoom(value, window, cx));
            }
        }));
        let record_dir = cx.new(|cx| InputState::new(window, cx).default_value(config.output.record_dir.clone()));
        subs.push(cx.subscribe(&record_dir, |this: &mut Self, state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let dir = crate::config::record_dir_input(&state.read(cx).value());
                this.errors.record_dir = dir.as_ref().err().cloned();
                if let Ok(dir) = dir {
                    this.main.update(cx, |m, cx| {
                        m.config.output.record_dir = dir;
                        m.settings_changed(cx);
                    });
                }
                cx.notify();
            }
        }));
        let saved = &config.youtube_client;
        let set_id: fn(&mut YouTubeClient, String) = |c, v| c.id = v;
        let set_secret: fn(&mut YouTubeClient, String) = |c, v| c.secret = v;
        let [id_placeholder, secret_placeholder] = youtube_client_placeholders();
        let youtube_client = [
            (&saved.id, id_placeholder, false, set_id),
            (&saved.secret, secret_placeholder, true, set_secret),
        ]
        .map(|(value, placeholder, masked, set)| {
            let state =
                cx.new(|cx| InputState::new(window, cx).default_value(value.clone()).placeholder(placeholder).masked(masked));
            subs.push(cx.subscribe(&state, move |this: &mut Self, state, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let value = state.read(cx).value().trim().to_string();
                    this.main.update(cx, |m, cx| {
                        set(&mut m.config.youtube_client, value);
                        m.settings_changed(cx);
                    });
                }
            }));
            state
        });
        let kick = &config.kick_client;
        let set_channel: fn(&mut crate::config::Config, String) = |c, v| c.kick_channel = v;
        let set_kick_id: fn(&mut crate::config::Config, String) = |c, v| c.kick_client.id = v;
        let set_kick_secret: fn(&mut crate::config::Config, String) = |c, v| c.kick_client.secret = v;
        let [channel_placeholder, id_placeholder, kick_secret_placeholder] = kick_placeholders();
        let kick_fields = [
            (&config.kick_channel, channel_placeholder, false, set_channel),
            (&kick.id, id_placeholder, false, set_kick_id),
            (&kick.secret, kick_secret_placeholder, true, set_kick_secret),
        ]
        .map(|(value, placeholder, masked, set)| {
            let state =
                cx.new(|cx| InputState::new(window, cx).default_value(value.clone()).placeholder(placeholder).masked(masked));
            subs.push(cx.subscribe(&state, move |this: &mut Self, state, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let value = state.read(cx).value().trim().to_string();
                    this.main.update(cx, |m, cx| {
                        set(&mut m.config, value);
                        m.settings_changed(cx);
                    });
                }
            }));
            state
        });
        let twitch_client = cx.new(|cx| {
            InputState::new(window, cx).default_value(config.twitch_client_id.clone()).placeholder(twitch_client_placeholder())
        });
        subs.push(cx.subscribe(&twitch_client, |this: &mut Self, state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let value = state.read(cx).value().trim().to_string();
                this.main.update(cx, |m, cx| {
                    m.config.twitch_client_id = value;
                    m.settings_changed(cx);
                });
            }
        }));
        let mut this = Self {
            main,
            tab: 0,
            expanded: None,
            dests: Vec::new(),
            bitrate,
            vertical_bitrate,
            record_dir,
            youtube_client,
            kick_fields,
            twitch_client,
            zoom,
            english: crate::i18n::is_english(),
            capturing: None,
            shortcut_error: None,
            errors: InputErrors::default(),
            _subs: subs,
        };
        for dest in &config.destinations {
            this.add_dest_inputs(dest, window, cx);
        }
        this
    }

    fn add_dest_inputs(&mut self, dest: &Destination, window: &mut Window, cx: &mut Context<Self>) {
        let id = dest.id;
        let mut field = |value: &str,
                         placeholder: &'static str,
                         masked: bool,
                         set: fn(&mut Destination, String),
                         cx: &mut Context<Self>| {
            let state = cx.new(|cx| {
                InputState::new(window, cx).default_value(value.to_string()).placeholder(placeholder).masked(masked)
            });
            self._subs.push(cx.subscribe(&state, move |this: &mut Self, state, ev: &InputEvent, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                let value = state.read(cx).value().trim().to_string();
                this.main.update(cx, |m, cx| {
                    if let Some(dest) = m.config.destinations.iter_mut().find(|d| d.id == id) {
                        set(dest, value);
                        // Un destino sin clave o servidor no puede quedar activo.
                        if !dest.is_configured() {
                            dest.enabled = false;
                        }
                        m.settings_changed(cx);
                    }
                });
            }));
            state
        };
        let [name_placeholder, server_placeholder, key_placeholder] = dest_placeholders();
        let name = field(&dest.name, name_placeholder, false, |d, v| d.name = if v.is_empty() { d.platform.label().into() } else { v }, cx);
        let server = field(&dest.server, server_placeholder, false, |d, v| d.server = v, cx);
        let key = field(
            &dest.key,
            key_placeholder,
            true,
            |d, v| {
                // Una clave nueva vale para el próximo directo.
                if d.key != v {
                    d.key_used = false;
                }
                d.key = v
            },
            cx,
        );
        self.dests.push(DestInputs { id, name, server, key });
    }

    /// Pone en el idioma actual los textos de ejemplo de los campos.
    fn sync_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let english = crate::i18n::is_english();
        if english == self.english {
            return;
        }
        self.english = english;
        let mut set = |input: &Entity<InputState>, text: &'static str| {
            input.update(cx, |s, cx| s.set_placeholder(text, window, cx));
        };
        for dest in &self.dests {
            for (input, text) in [&dest.name, &dest.server, &dest.key].into_iter().zip(dest_placeholders()) {
                set(input, text);
            }
        }
        for (input, text) in self.youtube_client.iter().zip(youtube_client_placeholders()) {
            set(input, text);
        }
        set(&self.twitch_client, twitch_client_placeholder());
        for (input, text) in self.kick_fields.iter().zip(kick_placeholders()) {
            set(input, text);
        }
    }

    /// Crea los campos de destinos nuevos y actualiza las claves o servidores cambiados desde fuera.
    fn sync_dest_inputs(&mut self, main: &Entity<MainView>, window: &mut Window, cx: &mut Context<Self>) {
        // Se llama con cada cambio de la app: sólo se copia lo que hay que tocar.
        let (mut missing, mut updates) = (Vec::new(), Vec::new());
        for dest in &main.read(cx).config.destinations {
            match self.dests.iter().find(|d| d.id == dest.id) {
                None => missing.push(dest.clone()),
                Some(inputs) => {
                    if inputs.server.read(cx).value().trim() != dest.server {
                        updates.push((inputs.server.clone(), dest.server.clone()));
                    }
                    if inputs.key.read(cx).value().trim() != dest.key {
                        updates.push((inputs.key.clone(), dest.key.clone()));
                    }
                }
            }
        }
        for dest in &missing {
            self.add_dest_inputs(dest, window, cx);
        }
        // El canal de Kick cambia al conectar (queda el de la cuenta).
        let channel = &main.read(cx).config.kick_channel;
        if self.kick_fields[0].read(cx).value().trim() != channel {
            updates.push((self.kick_fields[0].clone(), channel.clone()));
        }
        for (input, value) in updates {
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
    }

    fn set_tab(&mut self, tab: usize, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            cx.notify();
        }
    }

    /// Despliega el destino `id` o, si ya lo estaba, lo pliega.
    fn toggle_dest(&mut self, id: u64, cx: &mut Context<Self>) {
        self.expanded = if self.expanded == Some(id) { None } else { Some(id) };
        cx.notify();
    }

    fn add_vertical(&mut self, platform: Platform, window: &mut Window, cx: &mut Context<Self>) {
        let dest = self.main.update(cx, |m, cx| {
            let dest = m.config.add_vertical_destination(platform);
            m.settings_changed(cx);
            dest
        });
        self.add_dest_inputs(&dest, window, cx);
        // Recién añadido: desplegado, para ponerle la clave.
        self.expanded = Some(dest.id);
    }

    fn add_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dest = Destination::new(Platform::Custom);
        self.add_dest_inputs(&dest, window, cx);
        self.expanded = Some(dest.id);
        self.main.update(cx, |m, cx| {
            m.config.destinations.push(dest);
            m.settings_changed(cx);
        });
    }

    fn remove_dest(&mut self, id: u64, cx: &mut Context<Self>) {
        self.dests.retain(|d| d.id != id);
        self.main.update(cx, |m, cx| {
            m.config.destinations.retain(|d| d.id != id);
            m.settings_changed(cx);
        });
    }
}

/// Textos de ejemplo de los campos de un destino: nombre, servidor y clave.
fn dest_placeholders() -> [&'static str; 3] {
    [tr("Nombre", "Name"), tr("rtmps://servidor/app", "rtmps://server/app"), tr("Clave de emisión", "Stream key")]
}

fn twitch_client_placeholder() -> &'static str {
    tr("Client ID de tu app de Twitch", "Your Twitch app's Client ID")
}

/// Textos de ejemplo del cliente OAuth de YouTube: Client ID y secreto.
fn youtube_client_placeholders() -> [&'static str; 2] {
    ["Client ID (….apps.googleusercontent.com)", tr("Secreto del cliente", "Client secret")]
}

/// Opciones del selector de micrófono: el predeterminado del sistema (con el
/// nombre del que es ahora), los conectados y, si el elegido no está conectado,
/// ese mismo marcado como tal para que se vea cuál era.
pub fn mic_choices(
    mics: &[DeviceInfo],
    default: Option<&DeviceInfo>,
    current: &Option<String>,
) -> Vec<(String, Option<String>)> {
    let default = match default {
        Some(d) => trf!("Predeterminado del sistema ({})", "System default ({})", d.name),
        None => tr("Predeterminado del sistema", "System default").into(),
    };
    let mut out = vec![(default, None)];
    out.extend(mics.iter().map(|d| (d.name.clone(), Some(d.id.clone()))));
    if !out.iter().any(|(_, id)| id == current) {
        let name = current
            .as_deref()
            .and_then(devices::name_from_unique_id)
            .unwrap_or_else(|| tr("Micrófono", "Microphone").into());
        out.push((trf!("{name} (no conectado)", "{name} (not connected)"), current.clone()));
    }
    out
}

/// Selector desplegable de una opción entre varias.
fn choice<T: Clone + PartialEq + 'static>(
    id: impl Into<ElementId>,
    main: &Entity<MainView>,
    options: Vec<(String, T)>,
    current: T,
    disabled: bool,
    apply: fn(&mut MainView, T, &mut Context<MainView>),
) -> AnyElement {
    let label = options.iter().find(|(_, v)| *v == current).map(|(l, _)| l.clone()).unwrap_or_else(|| "—".into());
    let button = Button::new(id).outline().small().label(label).dropdown_caret(true);
    if disabled {
        return button.disabled(true).into_any_element();
    }
    let weak = main.downgrade();
    button
        .dropdown_menu(move |mut menu, _, _| {
            for (label, value) in options.iter().cloned() {
                let weak = weak.clone();
                let checked = value == current;
                menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                    weak.update(cx, |m, cx| apply(m, value.clone(), cx)).ok();
                }));
            }
            menu
        })
        .into_any_element()
}

/// Título de un grupo de ajustes, sobre su tarjeta (sin mayúsculas, como en macOS).
fn group_title(title: &'static str, cx: &App) -> Div {
    div().px_1().text_xs().font_semibold().text_color(cx.theme().muted_foreground).child(title)
}

/// Tarjeta con una fila por ajuste, separadas por una línea.
fn card(rows: impl IntoIterator<Item = AnyElement>, cx: &App) -> Div {
    let theme = cx.theme();
    v_flex().rounded(theme.radius_lg).border_1().border_color(theme.border).bg(palette::panel()).children(
        rows.into_iter()
            .enumerate()
            .map(|(i, row)| div().when(i > 0, |el| el.border_t_1().border_color(theme.border)).child(row)),
    )
}

/// Grupo de ajustes: su título y la tarjeta con sus filas.
fn group(title: &'static str, rows: impl IntoIterator<Item = AnyElement>, cx: &App) -> Div {
    v_flex().gap_2().child(group_title(title, cx)).child(card(rows, cx))
}

/// Fila de un ajuste: el nombre y su explicación a la izquierda, el control a la derecha.
/// Botón «Medir subida» y, al lado, cómo va o cómo acabó.
fn measure_upload_control(main: &Entity<MainView>, test: &UploadTest, live: bool) -> impl IntoElement {
    use crate::setup::speed::Progress;
    let running = matches!(test, UploadTest::Running(_));
    let status: Option<String> = match test {
        UploadTest::Idle => None,
        UploadTest::Running(Progress::Ping | Progress::Download(_)) => Some(tr("Preparando…", "Getting ready…").into()),
        UploadTest::Running(Progress::Upload(mbps)) => Some(trf!("Subida: {:.1} Mbps…", "Upload: {:.1} Mbps…", mbps)),
        UploadTest::Running(Progress::Stability { secs, total, .. }) => {
            Some(trf!("A ritmo de directo: {} de {} s…", "At stream pace: {} of {} s…", secs, total))
        }
        UploadTest::Running(_) => None,
        UploadTest::Done(kbps) => Some(trf!("Guardada: {:.1} Mbps", "Saved: {:.1} Mbps", *kbps as f64 / 1000.)),
        UploadTest::Failed(error) => Some(error.clone()),
    };
    let button = Button::new("measure-upload")
        .outline()
        .small()
        .label(if running { tr("Midiendo…", "Measuring…") } else { tr("Medir", "Measure") })
        .disabled(running || live)
        .when(live, |b| b.tooltip(tr("Detén el directo para medir la subida.", "Stop the stream to measure the upload.")))
        .on_click(on(main, |m, _: &ClickEvent, _, cx| m.measure_upload(cx)));
    h_flex()
        .gap_3()
        .children(status.map(|s| div().text_xs().text_right().child(s)))
        .child(div().debug_selector(|| "measure-upload".into()).child(button))
}

fn row(label: impl Into<SharedString>, hint: Option<&'static str>, control: impl IntoElement, cx: &App) -> AnyElement {
    h_flex()
        .gap_6()
        .px_4()
        .py_3()
        .min_h(px(52.))
        .child(row_label(label, hint, cx).flex_1())
        .child(h_flex().flex_none().max_w(px(340.)).justify_end().child(control))
        .into_any_element()
}

/// Fila de un ajuste con un control ancho (una ruta, por ejemplo): va debajo del nombre.
fn row_stacked(label: impl Into<SharedString>, hint: Option<&'static str>, control: impl IntoElement, cx: &App) -> AnyElement {
    v_flex().gap_2p5().px_4().py_3().child(row_label(label, hint, cx)).child(control).into_any_element()
}

fn row_label(label: impl Into<SharedString>, hint: Option<&'static str>, cx: &App) -> Div {
    v_flex()
        .min_w_0()
        .gap_0p5()
        .child(div().text_sm().child(label.into()))
        .when_some(hint, |el, hint| el.child(div().text_xs().text_color(cx.theme().muted_foreground).child(hint)))
}

/// Campo con su nombre encima, dentro de un destino desplegado.
fn labeled(label: &'static str, control: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .gap_1p5()
        .child(div().text_xs().font_medium().text_color(cx.theme().muted_foreground).child(label))
        .child(control)
}

/// Nota bajo un grupo.
fn footnote(text: impl Into<SharedString>, cx: &App) -> Div {
    div().px_1().text_xs().text_color(cx.theme().muted_foreground).child(text.into())
}

/// Estado de un destino: listo, le falta la clave o está sin configurar.
fn dest_status(dest: &Destination, cx: &App) -> (&'static str, Hsla) {
    // Twitch con Enhanced Broadcasting usa el servidor que le da Twitch.
    let bad_url = !dest.enhanced && !dest.server.trim().is_empty() && crate::engine::rtmp::parse_url(&dest.server).is_err();
    if bad_url {
        (tr("URL no válida: debe empezar por rtmp:// o rtmps://", "Invalid URL: it must start with rtmp:// or rtmps://"), palette::warn())
    } else if dest.is_configured() {
        (tr("Listo", "Ready"), palette::ok())
    } else if dest.server.trim().is_empty() {
        (tr("Sin configurar", "Not set up"), cx.theme().muted_foreground)
    } else {
        (tr("Falta la clave", "Missing key"), palette::warn())
    }
}

/// Etiqueta pequeña de una opción activa en un destino (modo prueba, Enhanced Broadcasting).
fn tag(text: &'static str, color: Hsla) -> Div {
    div().px_1p5().py_0p5().rounded(px(4.)).bg(color.opacity(0.14)).text_xs().font_medium().text_color(color).child(text)
}

/// Lienzo que recibe un destino, con su icono.
fn canvas_chip(canvas: Canvas, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let icon = match canvas {
        Canvas::Main => AppIcon::Monitor.icon(),
        Canvas::Vertical => AppIcon::Smartphone.icon(),
    };
    h_flex()
        .flex_none()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded(px(4.))
        .bg(cx.theme().muted)
        .text_xs()
        .text_color(muted)
        .child(icon.size(px(12.)).text_color(muted))
        .child(canvas.label())
}

#[derive(Clone, Copy)]
enum TwitchOption {
    Enhanced,
    DualFormat,
    TestMode,
}

/// Cambia una opción de Twitch del destino `id`.
fn set_twitch(main: &Entity<MainView>, id: u64, option: TwitchOption) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    on(main, move |m: &mut MainView, on: &bool, _, cx| {
        if let Some(d) = m.config.destinations.iter_mut().find(|d| d.id == id) {
            match option {
                TwitchOption::Enhanced => d.enhanced = *on,
                TwitchOption::DualFormat => d.enhanced_vertical = *on,
                TwitchOption::TestMode => d.bandwidth_test = *on,
            }
            m.settings_changed(cx);
        }
    })
}

/// Opciones propias de Twitch: Enhanced Broadcasting (con Dual Format y su
/// estado en directo) y el modo prueba.
fn twitch_block(ix: usize, dest: &Destination, main: &Entity<MainView>, m: &MainView, cx: &App) -> Div {
    use crate::engine::enhanced::EnhancedState;
    let theme = cx.theme();
    let main = main.clone();
    let id = dest.id;
    let vertical_on = m.config.vertical.enabled;
    let status = (dest.enhanced && m.stats.streaming).then(|| m.stats.enhanced.clone()).flatten().map(|state| match state {
        EnhancedState::Preparing => {
            (tr("Pidiendo las calidades a Twitch…", "Requesting qualities from Twitch…").to_string(), theme.muted_foreground)
        }
        EnhancedState::Active { summary, warning } => (
            match warning {
                Some(w) => trf!("En directo: {summary}. Aviso de Twitch: {w}", "Live: {summary}. Twitch warning: {w}"),
                None => trf!("En directo: {summary}", "Live: {summary}"),
            },
            palette::ok(),
        ),
        EnhancedState::Fallback(reason) => (
            trf!(
                "No disponible ({reason}). Twitch recibe la emisión normal.",
                "Unavailable ({reason}). Twitch gets the regular stream."
            ),
            palette::warn(),
        ),
    });
    let hint = |text: &'static str| div().text_xs().text_color(theme.muted_foreground).child(text);
    v_flex()
        .gap_1p5()
        .pt_1()
        .child(
            h_flex()
                .gap_2()
                .child(div().flex_1().text_sm().child("Enhanced Broadcasting"))
                .child(Switch::new(("enhanced", ix)).small().checked(dest.enhanced).on_change(set_twitch(&main, id, TwitchOption::Enhanced))),
        )
        .child(hint(tr_os(
            [
                concat!(app_name!(), " codifica aquí las calidades que pide Twitch (en el Media Engine, sin CPU) y las envía juntas: \
                 tus espectadores eligen calidad sin depender de la transcodificación de Twitch."),
                concat!(app_name!(), " encodes the qualities Twitch asks for here (on the Media Engine, no CPU) and sends them \
                 together: your viewers pick a quality without relying on Twitch transcoding."),
            ],
            [
                concat!(app_name!(), " codifica aquí las calidades que pide Twitch (con la tarjeta gráfica) y las envía juntas: \
                 tus espectadores eligen calidad sin depender de la transcodificación de Twitch."),
                concat!(app_name!(), " encodes the qualities Twitch asks for here (on the graphics card) and sends them \
                 together: your viewers pick a quality without relying on Twitch transcoding."),
            ],
        )))
        .when(dest.enhanced, |el| {
            el.child(
                h_flex()
                    .gap_2()
                    .pt_1()
                    .child(div().flex_1().text_sm().child(tr("Dual Format: también en vertical", "Dual Format: vertical too")))
                    .child(
                        Switch::new(("enhanced-vertical", ix))
                            .small()
                            .checked(dest.enhanced_vertical && vertical_on)
                            .disabled(!vertical_on)
                            .on_change(set_twitch(&main, id, TwitchOption::DualFormat)),
                    ),
            )
            .child(hint(if vertical_on {
                tr(
                    "Envía también el lienzo vertical: Twitch lo muestra a quien ve el directo en el móvil.",
                    "Also sends the vertical canvas: Twitch shows it to viewers watching on mobile.",
                )
            } else {
                tr(
                    "Activa el lienzo vertical en Ajustes → Vídeo para enviarlo también.",
                    "Turn on the vertical canvas in Settings → Video to send it too.",
                )
            }))
        })
        .when(dest.enhanced && vertical_on && dest.canvas == Canvas::Vertical, |el| {
            el.child(hint(tr(
                "Sólo funciona con Twitch en el lienzo principal; en el vertical emite como siempre.",
                "Only works with Twitch on the main canvas; on the vertical one it streams as usual.",
            )))
        })
        .when(dest.enhanced && m.engine.is_streaming() && status.is_none(), |el| {
            el.child(hint(tr("Se aplicará en la próxima emisión.", "Applies from the next stream.")))
        })
        .when_some(status, |el, (text, color)| el.child(div().text_xs().text_color(color).child(text)))
        .child(
            h_flex()
                .gap_2()
                .pt_2()
                .child(div().flex_1().text_sm().child(tr("Modo prueba: no sale en directo", "Test mode: doesn't go live")))
                .child(
                    Switch::new(("twitch-test", ix))
                        .small()
                        .checked(dest.bandwidth_test)
                        .on_change(set_twitch(&main, id, TwitchOption::TestMode)),
                ),
        )
        .child(hint(tr(
            "Twitch recibe la emisión pero no la publica ni avisa a tus seguidores (bandwidthtest). \
             Sirve para probar la conexión y Enhanced Broadcasting.",
            "Twitch receives the stream but doesn't publish it or notify your followers (bandwidthtest). \
             Useful for testing the connection and Enhanced Broadcasting.",
        )))
        .when(dest.bandwidth_test, |el| {
            el.child(
                h_flex().child(
                    Button::new(("twitch-inspector", ix))
                        .xsmall()
                        .ghost()
                        .icon(IconName::ExternalLink)
                        .label(tr("Ver la prueba en Twitch Inspector", "View the test in Twitch Inspector"))
                        .on_click(|_, _, cx| cx.open_url("https://inspector.twitch.tv")),
                ),
            )
        })
}

pub(super) fn encoder_help() -> &'static str {
    if cfg!(target_os = "macos") {
        tr(
            "El codificador comprime el vídeo. H.264 por hardware usa el chip de vídeo de tu Mac. Por software usa el procesador y deja menos recursos para otras apps. HEVC puede dar mejor imagen al mismo bitrate si el destino lo admite.",
            "The encoder compresses video. Hardware H.264 uses your Mac's video chip. Software encoding uses the CPU and leaves fewer resources for other apps. HEVC can improve image quality at the same bitrate if the destination supports it.",
        )
    } else {
        tr(
            "El codificador comprime el vídeo. NVENC (NVIDIA), AMF (AMD), Quick Sync (Intel) y VA-API usan la gráfica. x264 usa el procesador. Para jugar, empieza con H.264 por hardware. Usa HEVC cuando el destino lo admita.",
            "The encoder compresses video. NVENC (NVIDIA), AMF (AMD), Quick Sync (Intel), and VA-API use the GPU. x264 uses the CPU. For gaming, start with hardware H.264. Use HEVC when the destination supports it.",
        )
    }
}

pub(super) fn dynamic_bitrate_help() -> &'static str {
    tr(
        "Activado: baja los datos de vídeo cuando se atasca la subida y los vuelve a aumentar cuando se recupera. Desactivado: mantiene el objetivo de bitrate aunque se congestione la red, lo que puede causar tirones.",
        "On: reduces video data when upload gets congested and raises it again when the connection recovers. Off: holds the bitrate target during congestion, which can cause stuttering.",
    )
}

pub(super) fn light_mode_help() -> &'static str {
    tr(
        "Activado: aligera la vista previa y limita la cámara a 720p. Si grabas mientras emites, reutiliza el vídeo del directo para ahorrar recursos. Desactivado: permite grabar con más calidad a costa de más carga. La cámara cambia al terminar el directo.",
        "On: lightens the preview and limits the camera to 720p. When recording while streaming, it reuses the stream video to save resources. Off: allows higher-quality recording at the cost of more processing. The camera switches after the stream.",
    )
}

fn notice(text: &'static str, cx: &App) -> Div {
    h_flex()
        .gap_2()
        .px_3()
        .py_2p5()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(palette::warn().opacity(0.25))
        .bg(palette::warn().opacity(0.08))
        .text_color(palette::warn())
        .text_xs()
        .child(Icon::new(IconName::TriangleAlert).size(px(14.)).flex_none())
        .child(div().flex_1().child(text))
}

impl SettingsView {
    fn stream_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = self.main.clone();
        let m = main.read(cx);
        let auto_reconnect = m.config.output.auto_reconnect;
        let dests: Vec<Destination> = m.config.destinations.clone();
        let first_youtube = m.config.primary_destination(Platform::YouTube).map(|d| d.id);
        let has_youtube_vertical = dests.iter().any(|d| d.platform == Platform::YouTube && Some(d.id) != first_youtube);
        let active = dests.iter().filter(|d| d.enabled).count();
        let last = dests.len().saturating_sub(1);
        let rows: Vec<AnyElement> =
            dests.iter().enumerate().filter_map(|(ix, dest)| self.dest_row(ix, ix == 0, ix == last, dest, cx)).collect();
        let add_custom = Button::new("add-custom")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label(tr("Añadir RTMP personalizado", "Add custom RTMP"))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_custom(window, cx)));
        let add_youtube_vertical = Button::new("add-youtube-vertical")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label(tr("Añadir YouTube vertical", "Add YouTube vertical"))
            .tooltip(tr(
                "Un segundo directo en YouTube, con otra clave, que recibe el lienzo vertical",
                "A second YouTube stream, with its own key, that gets the vertical canvas",
            ))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_vertical(Platform::YouTube, window, cx)));
        let cx: &App = cx;
        v_flex()
            .gap_6()
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .child(group_title(tr("Destinos", "Destinations"), cx))
                            .child(div().flex_1())
                            .child(footnote(trf!("{active} de {} activos", "{active} of {} on", dests.len()), cx)),
                    )
                    .child(card(rows, cx))
                    .child(h_flex().gap_2().pt_1().child(add_custom).when(!has_youtube_vertical, |el| el.child(add_youtube_vertical))),
            )
            .child(
                group(
                    tr("General", "General"),
                    [row(
                        tr("Reconexión automática", "Auto reconnect"),
                        Some(tr(
                            "Si un destino se cae, se reintenta sin detener los demás. Un cambio se aplica desde el próximo directo.",
                            "If a destination drops, it retries without stopping the others. A change applies from the next stream.",
                        )),
                        Switch::new("auto-reconnect").checked(auto_reconnect).on_change(on(&main, |m, on: &bool, _, cx| {
                            m.config.output.auto_reconnect = *on;
                            m.settings_changed(cx);
                        })),
                        cx,
                    )],
                    cx,
                )
                .child(footnote(
                    if cfg!(windows) {
                        tr(
                            "Las claves se guardan sólo en este ordenador, en tu carpeta de usuario.",
                            "Keys are stored only on this computer, in your user folder.",
                        )
                    } else {
                        tr_os(
                            [
                                "Las claves se guardan sólo en este Mac (archivo con permisos 600).",
                                "Keys are stored only on this Mac (file with 600 permissions).",
                            ],
                            [
                                "Las claves se guardan sólo en este ordenador (archivo con permisos 600).",
                                "Keys are stored only on this computer (file with 600 permissions).",
                            ],
                        )
                    },
                    cx,
                )),
            )
    }

    /// Fila de un destino: logo, nombre, lienzo, estado e interruptor. Al pulsarla
    /// se despliegan su cuenta, su servidor, su clave y sus opciones.
    fn dest_row(&self, ix: usize, first: bool, last: bool, dest: &Destination, cx: &mut Context<Self>) -> Option<AnyElement> {
        let inputs = self.dests.iter().find(|d| d.id == dest.id)?;
        let id = dest.id;
        let expanded = self.expanded == Some(id);
        let configured = dest.is_configured();
        let toggle = cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_dest(id, cx));
        let switch_changed = cx.listener(move |this, on: &bool, window, cx| {
            if configured {
                this.main.update(cx, |m, cx| m.set_destination_enabled(id, *on, window, cx));
            } else {
                // Sin clave no se puede activar: se despliega para ponérsela.
                this.expanded = Some(id);
                cx.notify();
            }
        });
        let remove = cx.listener(move |this, _: &ClickEvent, _, cx| this.remove_dest(id, cx));
        let cx: &App = cx;
        let main = self.main.clone();
        let m = main.read(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let custom = dest.platform == Platform::Custom;
        // Las cuentas se vinculan al destino principal de su plataforma.
        let primary = m.config.primary_destination(dest.platform).map(|d| d.id) == Some(id);
        let linked = primary && dest.platform == Platform::Twitch;
        let linked_youtube = primary && dest.platform == Platform::YouTube;
        let linked_kick = primary && dest.platform == Platform::Kick;
        // Señal extra de una plataforma (p. ej. YouTube vertical): con nombre propio y se puede borrar.
        let extra = !custom && !primary;
        let named = custom || extra;
        let twitch_options = dest.platform == Platform::Twitch && !extra;
        // Lo que se emite ya salió con su servidor, clave y lienzo: para
        // cambiarlos o quitar el destino, antes se apaga.
        let on_air = m.stats.dests.iter().any(|d| {
            d.id == id && !matches!(d.state, Some(crate::engine::DestState::Failed(_) | crate::engine::DestState::Stopped))
        });
        // En YouTube la clave elige el directo programado: se puede cambiar siempre.
        let key_from_account = linked && m.config.twitch.is_some();
        let vertical_on = m.config.vertical.enabled;
        let twitch = m.twitch.clone();
        let youtube = m.youtube.clone();
        let account = if linked {
            twitch.read(cx).user.as_ref().map(|u| u.display_name.clone())
        } else if linked_youtube {
            youtube.read(cx).channel.as_ref().map(|c| c.title.clone())
        } else {
            None
        };
        let title = if named { dest.name.clone() } else { dest.platform.label().to_string() };
        let (status, status_color) = dest_status(dest, cx);
        // Las esquinas de la tarjeta (radio menos su borde) recortan el fondo al pasar el ratón.
        let radius = theme.radius_lg - px(1.);
        let header = h_flex()
            .id(("settings-dest", ix))
            .debug_selector(move || format!("settings-dest-{ix}"))
            .h(px(56.))
            .px_4()
            .gap_3()
            .cursor_pointer()
            .hover(|s| s.bg(palette::row_hover()))
            .when(first, |el| el.rounded_tl(radius).rounded_tr(radius))
            .when(last && !expanded, |el| el.rounded_bl(radius).rounded_br(radius))
            .on_click(toggle)
            .child(super::platform_logo_sized(dest.platform, 20., muted))
            .child(
                v_flex()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().min_w_0().text_sm().font_medium().truncate().child(title))
                            .child(canvas_chip(dest.canvas, cx)),
                    )
                    .when_some(account, |el, name| {
                        el.child(div().text_xs().text_color(muted).truncate().child(trf!("Conectado como {name}", "Connected as {name}")))
                    }),
            )
            .child(div().flex_1())
            .when(twitch_options && dest.bandwidth_test, |el| el.child(tag(tr("Modo prueba", "Test mode"), palette::warn())))
            .when(twitch_options && dest.enhanced, |el| el.child(tag("Enhanced", palette::accent())))
            .child(
                h_flex()
                    .flex_none()
                    .gap_1p5()
                    .child(div().size(px(6.)).rounded_full().bg(status_color))
                    .child(div().text_xs().text_color(status_color).child(status)),
            )
            // El interruptor no despliega la fila.
            .child(
                div()
                    .debug_selector(move || format!("settings-dest-on-{ix}"))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(Switch::new(("settings-dest-on", ix)).small().checked(dest.enabled).on_change(switch_changed)),
            )
            .child(lucide(if expanded { "chevron-down" } else { "chevron-right" }).size(px(16.)).text_color(muted));
        let details = expanded.then(|| {
            v_flex()
                .gap_3()
                // Alineado con el nombre: margen, logo y hueco de la fila.
                .pl(px(48.))
                .pr_4()
                .pt_1()
                .pb_4()
                .when(linked && twitch.read(cx).asks_client(), |el| {
                    el.child(labeled(
                        tr("Client ID de Twitch", "Twitch Client ID"),
                        div().debug_selector(|| "twitch-client-id".into()).child(Input::new(&self.twitch_client).small()),
                        cx,
                    ))
                })
                .when(linked, |el| el.child(super::twitch::settings_block(&twitch, &main, cx)))
                .when(linked_youtube && youtube.read(cx).asks_client(), |el| {
                    let [client_id, secret] = &self.youtube_client;
                    el.child(labeled(
                        tr("Cliente OAuth de YouTube", "YouTube OAuth client"),
                        v_flex()
                            .gap_2()
                            .child(div().debug_selector(|| "youtube-client-id".into()).child(Input::new(client_id).small()))
                            .child(Input::new(secret).small().mask_toggle()),
                        cx,
                    ))
                })
                .when(linked_youtube, |el| el.child(super::youtube::settings_block(&youtube, &main, cx)))
                .when(linked_kick, |el| {
                    let [channel, client_id, secret] = &self.kick_fields;
                    let fields = super::kick::Fields { channel, client_id, secret };
                    el.child(super::kick::settings_block(&m.kick, &main, fields, cx))
                })
                .when(named, |el| el.child(labeled(tr("Nombre", "Name"), Input::new(&inputs.name).small(), cx)))
                .when(on_air, |el| {
                    el.child(
                        h_flex()
                            .gap_1p5()
                            .text_xs()
                            .text_color(palette::warn())
                            .child(lucide("info").size(px(12.)).flex_none().text_color(palette::warn()))
                            .child(tr(
                                "Está en directo: para cambiar el servidor, la clave o el lienzo, apágalo antes.",
                                "It's live: to change the server, key or canvas, turn it off first.",
                            )),
                    )
                })
                .when_some(bitrate_cap_note(&m.config, dest), |el, note| {
                    el.child(
                        h_flex()
                            .gap_1p5()
                            .text_xs()
                            .text_color(muted)
                            .child(lucide("info").size(px(12.)).flex_none().text_color(muted))
                            .child(note),
                    )
                })
                .child(labeled(tr("Servidor", "Server"), Input::new(&inputs.server).small().disabled(on_air), cx))
                .when(!key_from_account, |el| {
                    el.child(labeled(
                        tr("Clave de emisión", "Stream key"),
                        Input::new(&inputs.key).small().mask_toggle().disabled(on_air),
                        cx,
                    ))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .text_xs()
                                .text_color(muted)
                                .child(lucide("info").size(px(12.)).flex_none().text_color(muted))
                                .child(dest.platform.hint()),
                        )
                })
                .when(vertical_on, |el| {
                    let current = dest.canvas;
                    let weak = main.downgrade();
                    el.child(labeled(
                        tr("Lienzo", "Canvas"),
                        h_flex().child(
                            Button::new(("settings-dest-canvas", ix))
                                .outline()
                                .small()
                                .disabled(on_air)
                                .label(current.label())
                                .dropdown_caret(true)
                                .dropdown_menu(move |mut menu, _, _| {
                                    for canvas in Canvas::ALL {
                                        let weak = weak.clone();
                                        menu = menu.item(PopupMenuItem::new(canvas.label()).checked(canvas == current).on_click(
                                            move |_, _, cx| {
                                                weak.update(cx, |m, cx| {
                                                    if let Some(d) = m.config.destinations.iter_mut().find(|d| d.id == id) {
                                                        d.canvas = canvas;
                                                        m.settings_changed(cx);
                                                    }
                                                })
                                                .ok();
                                            },
                                        ));
                                    }
                                    menu
                                }),
                        ),
                        cx,
                    ))
                })
                .when(dest.needs_vertical() && !vertical_on, |el| {
                    el.child(div().text_xs().text_color(muted).child(tr(
                        "Emite el lienzo vertical: al activar este destino se activa también el lienzo.",
                        "Streams the vertical canvas: turning on this destination turns on the canvas too.",
                    )))
                })
                .when(twitch_options, |el| {
                    el.child(div().pt_3().border_t_1().border_color(theme.border).child(twitch_block(ix, dest, &main, m, cx)))
                })
                .when(named, |el| {
                    el.child(
                        h_flex().justify_end().child(
                            Button::new(("settings-dest-del", ix))
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .label(tr("Eliminar destino", "Remove destination"))
                                .disabled(on_air)
                                .on_click(remove),
                        ),
                    )
                })
        });
        Some(v_flex().debug_selector(move || format!("settings-dest-block-{ix}")).child(header).children(details).into_any_element())
    }

    fn output_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = &self.main;
        let m = main.read(cx);
        let out = m.config.output.clone();
        let upload = m.config.saved_upload();
        let network = &m.config.network;
        let route = network.route(&m.config.upload_destinations());
        let mut notes = vec![upload_note(upload)];
        if out.auto_quality {
            let plan = m.config.stream_plan();
            let copies = m.config.upload_destinations().len().max(1);
            notes.push(trf!(
                "Próximo inicio · {}p{} a {} kbps de vídeo por destino. {} envío(s), con un margen del {} % para la conexión.",
                "Next start · {}p{} at {} kbps of video per destination. {} upload(s), with {}% network headroom.",
                plan.height, plan.fps, plan.video_kbps, copies, 100 - network.share_percent()
            ));
            if upload > network.budget(&m.config.upload_destinations()) {
                notes.push(tr(
                    "Tras varios minutos estables se probará un poco más de calidad. El margen adicional aún no está comprobado.",
                    "After several stable minutes a higher quality will be tried. The extra headroom is still unconfirmed.",
                ).into());
            }
        }
        let now = crate::config::now_ms();
        for (name, sample) in [
            (tr("Última prueba de subida", "Last upload test"), network.test),
            (tr("Estimación con congestión", "Estimate during congestion"), route.and_then(|r| r.congestion)),
            (tr("Sin congestión se sostuvo al menos", "Sustained without congestion at least"), route.and_then(|r| r.carried)),
        ] {
            if let Some(s) = sample {
                let minutes = now.saturating_sub(s.at_ms) / 60_000;
                let age = if minutes < 60 { format!("{minutes} min") } else { format!("{} h", minutes / 60) };
                notes.push(trf!("{name} · {:.2} Mbps hace {age}.", "{name} · {:.2} Mbps {age} ago.", s.kbps as f64 / 1000.0));
            }
        }
        if upload.is_some() && network.test.is_none_or(|t| now.saturating_sub(t.at_ms) > 86_400_000) {
            notes.push(tr("Sin prueba en las últimas 24 horas. La capacidad actual puede variar.",
                "No test in the last 24 hours. Current capacity may differ.").into());
        }
        let live = m.is_live();
        let cx: &App = cx;
        v_flex()
            .gap_6()
            .when(live, |el| {
                el.child(notice(
                    tr(
                        "Hay una emisión o grabación en curso: los cambios se aplicarán en la siguiente.",
                        "A stream or recording is in progress: changes will apply to the next one.",
                    ),
                    cx,
                ))
            })
            .child(group(
                tr("Vídeo", "Video"),
                [
                    row(
                        tr("Codificador", "Encoder"),
                        Some(encoder_help()),
                        choice(
                            "encoder",
                            main,
                            EncoderKind::ALL.iter().map(|e| (e.label().to_string(), *e)).collect(),
                            out.encoder,
                            false,
                            |m, v, cx| {
                                m.config.output.encoder = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                    row(
                        tr("Control de bitrate", "Rate control"),
                        Some(tr(
                            "CBR mantiene un ritmo más constante y es la opción habitual para directos. ABR intenta alcanzar el bitrate medio elegido y permite que el ritmo varíe según la escena.",
                            "CBR keeps a steadier rate and is the usual choice for live streams. ABR aims for your chosen average bitrate and lets the rate vary with the scene.",
                        )),
                        choice(
                            "rate-control",
                            main,
                            RateControl::ALL.iter().map(|e| (e.label().to_string(), *e)).collect(),
                            out.rate_control,
                            false,
                            |m, v, cx| {
                                m.config.output.rate_control = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                    row(
                        tr("Bitrate (kbps)", "Bitrate (kbps)"),
                        Some(tr(
                            "Datos de vídeo por segundo para cada destino. Subirlo puede dar más detalle y exige más velocidad de subida. Si emites a dos sitios, cuenta las dos copias.",
                            "Video data per second for each destination. A higher value can improve detail and needs more upload speed. If you stream to two sites, count both copies.",
                        )),
                        with_error(Input::new(&self.bitrate).small().w(px(120.)), &self.errors.bitrate),
                        cx,
                    ),
                    row(
                        tr("Perfil H.264", "H.264 profile"),
                        Some(if out.encoder.is_hevc() {
                            tr("Este perfil se usa al elegir un codificador H.264.", "This profile applies when you choose an H.264 encoder.")
                        } else {
                            tr(
                                "Determina qué herramientas de compresión usa H.264. High favorece la calidad. Baseline puede ayudar con reproductores antiguos.",
                                "Controls which compression tools H.264 uses. High favors picture quality. Baseline can help with older players.",
                            )
                        }),
                        choice(
                            "profile",
                            main,
                            H264Profile::ALL.iter().map(|e| (e.label().to_string(), *e)).collect(),
                            out.profile,
                            out.encoder.is_hevc(),
                            |m, v, cx| {
                                m.config.output.profile = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                    row(
                        tr("Intervalo de keyframes", "Keyframe interval"),
                        Some(tr(
                            "Cada fotograma clave permite empezar a decodificar desde ahí. Un intervalo corto ayuda al incorporarse al directo o al recuperar la imagen. Usa 2 s para Twitch, YouTube y Kick.",
                            "A keyframe lets playback start decoding from that point. A shorter interval helps viewers join or regain the picture sooner. Use 2 seconds for Twitch, YouTube, and Kick.",
                        )),
                        choice(
                            "keyframe",
                            main,
                            keyframe_options(out.keyframe_interval_sec),
                            out.keyframe_interval_sec,
                            false,
                            |m, v, cx| {
                                m.config.output.keyframe_interval_sec = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(v_flex().gap_2().child(group(
                network_group(),
                [row(
                    tr("Calidad automática", "Automatic quality"),
                    Some(tr(
                        "Al empezar, elige resolución, fps y bitrate según el contenido, los destinos y la estabilidad de tus últimas emisiones. Si la desactivas, usa tus ajustes dentro de los límites de la plataforma. El bitrate dinámico se controla aparte.",
                        "At startup, chooses resolution, frame rate and bitrate based on content, destinations and recent stability. Turn it off to use your settings within platform limits. Dynamic bitrate is controlled separately.",
                    )),
                    Switch::new("auto-quality").checked(out.auto_quality).on_change(on(main, |m, on: &bool, _, cx| {
                        m.config.output.auto_quality = *on;
                        m.settings_changed(cx);
                    })),
                    cx,
                ), row(
                    tr("Modo", "Mode"),
                    Some(tr(
                        "Juego prioriza 60 fps y reduce el trabajo de la vista previa en segundo plano. Pantalla y charla priorizan la nitidez del texto y las caras. La conexión y tu equipo determinan el perfil disponible.",
                        "Gaming prioritizes 60 fps and reduces background preview work. Screen and talk prioritize readable text and faces. Your connection and computer determine the available profile.",
                    )),
                    div().debug_selector(|| "stream-content".into()).child(choice(
                        "stream-content",
                        main,
                        Content::ALL.iter().map(|c| (c.label().to_string(), *c)).collect(),
                        out.content,
                        false,
                        |m, v, cx| {
                            m.config.output.content = v;
                            m.settings_changed(cx);
                        },
                    )),
                    cx,
                ), row(
                    tr("Bitrate dinámico", "Dynamic bitrate"),
                    Some(dynamic_bitrate_help()),
                    Switch::new("dynamic-bitrate").checked(out.dynamic_bitrate).on_change(on(main, |m, on: &bool, _, cx| {
                        m.config.output.dynamic_bitrate = *on;
                        m.settings_changed(cx);
                    })),
                    cx,
                ), row(
                    tr("Medir subida", "Measure upload"),
                    Some(tr(
                        "La misma prueba que el asistente (alrededor de un minuto, con 40 s a ritmo de directo). Guarda sólo la subida que aguantó; no cambia la resolución ni el bitrate.",
                        "The same test as the assistant (about a minute, with 40 s at stream pace). It only saves the upload that held; it doesn't change resolution or bitrate.",
                    )),
                    measure_upload_control(main, m.upload_test(), live),
                    cx,
                )],
                cx,
            )).child(footnote(notes.join(" "), cx))
                .children(bbr_hint_here().map(|hint| footnote(hint, cx))))
            .child(group(
                "Audio",
                [row(
                    tr("Bitrate de audio (AAC)", "Audio bitrate (AAC)"),
                    Some(tr(
                        "AAC comprime el sonido. Un bitrate mayor puede conservar más detalle en música y usa un poco más de subida por destino.",
                        "AAC compresses sound. A higher bitrate can preserve more detail in music and uses a little more upload bandwidth per destination.",
                    )),
                    choice(
                        "audio-bitrate",
                        main,
                        AUDIO_BITRATES.iter().map(|b| (format!("{b} kbps"), *b)).collect(),
                        out.audio_bitrate_kbps,
                        false,
                        |m, v, cx| {
                            m.config.output.audio_bitrate_kbps = v;
                            m.settings_changed(cx);
                        },
                    ),
                    cx,
                )],
                cx,
            ))
    }

    fn video_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = &self.main;
        let m = main.read(cx);
        let video = m.config.video.clone();
        let vertical = m.config.vertical.clone();
        let live = m.is_live();
        let cx: &App = cx;
        let mut vertical_resolutions: Vec<(String, (u32, u32))> =
            VERTICAL_RESOLUTIONS.iter().map(|(w, h, label)| (label.to_string(), (*w, *h))).collect();
        if !vertical_resolutions.iter().any(|(_, r)| *r == (vertical.width, vertical.height)) {
            vertical_resolutions.push((format!("{}×{}", vertical.width, vertical.height), (vertical.width, vertical.height)));
        }
        let mut resolutions: Vec<(String, (u32, u32))> =
            RESOLUTIONS.iter().map(|(w, h, label)| (label.to_string(), (*w, *h))).collect();
        if !resolutions.iter().any(|(_, r)| *r == (video.width, video.height)) {
            resolutions.push((format!("{}×{}", video.width, video.height), (video.width, video.height)));
        }
        let mut vertical_rows = vec![row(
            tr("Emitir también en vertical", "Also stream vertically"),
            Some(tr(
                "Un segundo lienzo, con sus propias posiciones, que se codifica aparte para TikTok, Instagram o Shorts mientras emites en horizontal. Elige qué destinos lo reciben en Emisión.",
                "A second canvas, with its own layout, encoded separately for TikTok, Instagram or Shorts while you stream in landscape. Choose which destinations get it in Stream.",
            )),
            Switch::new("vertical-enabled")
                .checked(vertical.enabled)
                .disabled(live)
                .on_change(on(main, |m, on: &bool, _, cx| m.set_vertical_enabled(*on, cx))),
            cx,
        )];
        if vertical.enabled {
            vertical_rows.push(row(
                tr("Resolución", "Resolution"),
                None,
                choice("vertical-resolution", main, vertical_resolutions, (vertical.width, vertical.height), live, |m, (w, h), cx| {
                    m.config.vertical.width = w;
                    m.config.vertical.height = h;
                    m.vertical_changed(cx);
                }),
                cx,
            ));
            vertical_rows.push(row(
                tr("Bitrate (kbps)", "Bitrate (kbps)"),
                Some(if live {
                    tr(
                        "Se suma al del lienzo principal. Un cambio se aplica desde el próximo directo.",
                        "Adds to the main canvas bitrate. A change applies from the next stream.",
                    )
                } else {
                    tr(
                        "Se suma al del lienzo principal: asegúrate de que tu subida aguanta los dos.",
                        "Adds to the main canvas bitrate: make sure your upload can handle both.",
                    )
                }),
                with_error(Input::new(&self.vertical_bitrate).small().w(px(120.)), &self.errors.vertical_bitrate),
                cx,
            ));
        }
        v_flex()
            .gap_6()
            .when(live, |el| {
                el.child(notice(
                    tr(
                        "Detén la emisión y la grabación para cambiar la resolución o los fps.",
                        "Stop streaming and recording to change the resolution or fps.",
                    ),
                    cx,
                ))
            })
            .child(group(
                tr("Lienzo principal", "Main canvas"),
                [
                    row(
                        tr("Resolución", "Resolution"),
                        Some(tr(
                            "Es el tamaño del vídeo en píxeles. Una resolución mayor puede mostrar más detalle y requiere más recursos. Para TikTok o Instagram a la vez, activa el lienzo vertical.",
                            "Sets the video size in pixels. A higher resolution can show more detail and needs more resources. For TikTok or Instagram at the same time, turn on the vertical canvas.",
                        )),
                        choice("resolution", main, resolutions, (video.width, video.height), live, |m, (w, h), cx| {
                            let changed = m.config.resize_main_canvas(w, h);
                            m.video_changed(cx);
                            if changed {
                                m.scene_changed(cx);
                            }
                        }),
                        cx,
                    ),
                    row(
                        tr("Fotogramas por segundo", "Frames per second"),
                        Some(tr(
                            "30 fps exige menos al equipo. 60 fps da más fluidez y puede necesitar más bitrate para conservar el mismo detalle.",
                            "30 fps is easier on your computer. 60 fps makes motion smoother and may need a higher bitrate to preserve the same detail.",
                        )),
                        choice(
                            "fps",
                            main,
                            FRAME_RATES.iter().map(|f| (format!("{f} fps"), *f)).collect(),
                            video.fps,
                            live,
                            |m, v, cx| {
                                m.config.video.fps = v;
                                m.video_changed(cx);
                            },
                        ),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(group(tr("Lienzo vertical", "Vertical canvas"), vertical_rows, cx))
            .child(group(
                tr("Vista previa", "Preview"),
                [row(
                    tr("Modo ahorro", "Eco mode"),
                    Some(tr(
                        "Activado: limita a 30 fps sólo la vista previa que ves en Streamlet. Desactivado: la vista previa puede ir más fluida a costa de más carga de la gráfica.",
                        "On: limits only the preview you see in Streamlet to 30 fps. Off: the preview can be smoother at the cost of more GPU work.",
                    )),
                    Switch::new("eco").checked(video.eco_preview).on_change(on(main, |m, on: &bool, _, cx| {
                        m.config.video.eco_preview = *on;
                        m.video_changed(cx);
                    })),
                    cx,
                )],
                cx,
            ))
            .child(group(
                tr("Rendimiento", "Performance"),
                [row(
                    tr("Equipo modesto", "Modest computer"),
                    Some(light_mode_help()),
                    div().debug_selector(|| "settings-light-mode".into()).child(
                        Switch::new("light-mode").checked(video.light_mode).on_change(on(main, |m, on: &bool, _, cx| {
                            m.config.video.light_mode = *on;
                            m.video_changed(cx);
                        })),
                    ),
                    cx,
                )],
                cx,
            ))
    }

    fn audio_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = &self.main;
        let audio = main.read(cx).config.audio.clone();
        let m = main.read(cx);
        let mics = mic_choices(&m.mics, m.default_mic.as_ref(), &audio.mic_device);
        let cx: &App = cx;
        v_flex()
            .gap_6()
            .child(group(
                tr("Micrófono", "Microphone"),
                [
                    row(
                        tr("Usar el micrófono", "Use the microphone"),
                            Some(tr(
                                "Activado: añade tu voz al mezclador según sus rutas. Desactivado: Streamlet deja de capturar el micrófono.",
                                "On: adds your voice to the mixer according to its routing. Off: Streamlet stops capturing the microphone.",
                            )),
                        Switch::new("mic-enabled").checked(audio.mic_enabled).on_change(on(main, |m, on: &bool, _, cx| {
                            m.config.audio.mic_enabled = *on;
                            m.audio_changed(cx);
                        })),
                        cx,
                    ),
                    row(
                        tr("Dispositivo de entrada", "Input device"),
                        None,
                        choice("mic-device", main, mics, audio.mic_device.clone(), !audio.mic_enabled, |m, v, cx| {
                            m.config.audio.mic_device = v;
                            m.audio_changed(cx);
                        }),
                        cx,
                    ),
                    row(
                        tr("Procesado de voz", "Voice processing"),
                        Some(tr(
                            "Filtro de graves (80 Hz) y compresor en el micrófono: evitan los golpes de aire y que la voz \
                             sature al acercarte o subir el tono. La salida siempre pasa por un limitador a −1 dBFS.",
                            "Low-cut filter (80 Hz) and compressor on the mic: they prevent plosives and stop your voice \
                             clipping when you get closer or louder. The output always goes through a −1 dBFS limiter.",
                        )),
                        Switch::new("voice-processing").checked(audio.voice_processing).disabled(!audio.mic_enabled).on_change(
                            on(main, |m, on: &bool, _, cx| {
                                m.config.audio.voice_processing = *on;
                                m.audio_changed(cx);
                            }),
                        ),
                        cx,
                    ),
                    row(
                        tr("Retraso del micrófono", "Microphone delay"),
                        Some(tr(
                            "Si tu voz se oye antes de que se mueva tu boca en la cámara, retrásala hasta que vayan a la par.",
                            "If your voice is heard before your lips move on camera, delay it until they match.",
                        )),
                        choice(
                            "mic-delay",
                            main,
                            mic_delay_options(audio.mic_delay_ms),
                            audio.mic_delay_ms,
                            !audio.mic_enabled,
                            |m, v, cx| {
                                m.config.audio.mic_delay_ms = v;
                                m.audio_changed(cx);
                            },
                        ),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(group(
                tr_os(["Sonido del Mac", "Mac sound"], ["Sonido del ordenador", "Computer sound"]),
                [row(
                    tr("Audio del sistema", "System audio"),
                    Some(tr_os(
                        [
                            concat!("Captura lo que suena en el Mac (requiere el permiso de grabación de pantalla). El audio de ", app_name!(), " se excluye."),
                            concat!("Captures what plays on the Mac (needs the screen recording permission). ", app_name!(), "'s own audio is left out."),
                        ],
                        [
                            "Captura lo que suena por la salida de audio predeterminada.",
                            "Captures what plays through the default audio output.",
                        ],
                    )),
                    Switch::new("system-enabled").checked(audio.system_enabled).on_change(on(main, |m, on: &bool, _, cx| {
                        m.config.audio.system_enabled = *on;
                        m.audio_changed(cx);
                    })),
                    cx,
                )],
                cx,
            ))
    }

    fn record_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = self.main.clone();
        let m = main.read(cx);
        let quality = m.config.output.record_quality;
        let codec = m.config.output.record_codec;
        let record_tracks = m.config.output.record_tracks;
        let record_with_stream = m.config.output.record_with_stream;
        let format = m.config.output.record_format;
        let recording = m.stats.recording;
        let dir_state = self.record_dir.clone();
        let browse = Button::new("browse-dir").outline().small().label(tr("Elegir…", "Choose…")).on_click(cx.listener(
            move |_, _: &ClickEvent, window, cx| {
                let paths = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(tr("Elegir carpeta", "Choose folder").into()),
                });
                let dir_state = dir_state.clone();
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(Ok(Some(paths))) = paths.await else { return };
                    let Some(dir) = paths.into_iter().next().map(|p| p.to_string_lossy().to_string()) else { return };
                    this.update_in(cx, |this, window, cx| {
                        dir_state.update(cx, |s, cx| s.set_value(dir.clone(), window, cx));
                        this.main.update(cx, |m, cx| {
                            m.config.output.record_dir = dir;
                            m.settings_changed(cx);
                        });
                    })
                    .ok();
                })
                .detach();
            },
        ));
        let reveal = Button::new("reveal-dir").ghost().small().icon(IconName::FolderOpen).tooltip(tr_os(["Abrir en Finder", "Open in Finder"], ["Abrir la carpeta", "Open the folder"])).on_click(
            on(&main, |m, _: &ClickEvent, _, cx| cx.open_with_system(std::path::Path::new(&m.config.output.record_dir))),
        );
        let app: &App = cx;
        let codec_name = match codec {
            RecordCodec::Hevc => "HEVC",
            RecordCodec::H264 => "H.264",
        };
        let summary = match quality {
            RecordQuality::High => trf!(
                "Usa un codificador {codec_name} por hardware propio con calidad constante alta ({}×{} {} fps): texto y detalles nítidos sin depender del bitrate de emisión.",
                "Uses its own {codec_name} hardware encoder at high constant quality ({}×{} {} fps): sharp text and detail regardless of the stream bitrate.",
                m.config.video.width, m.config.video.height, m.config.video.fps,
            ),
            RecordQuality::Indistinguishable => trf!(
                "Usa un codificador {codec_name} por hardware propio con calidad casi sin pérdidas ({}×{} {} fps): máxima nitidez para edición y texto pequeño.",
                "Uses its own {codec_name} hardware encoder at near-lossless quality ({}×{} {} fps): maximum sharpness for editing and small text.",
                m.config.video.width, m.config.video.height, m.config.video.fps,
            ),
            RecordQuality::SameAsStream => tr(
                "La grabación reutiliza el vídeo ya codificado para el directo: no añade carga al codificador.",
                "The recording reuses the video already encoded for the stream: no extra encoder load.",
            )
            .into(),
        };
        v_flex()
            .gap_6()
            .when(recording, |el| {
                el.child(notice(
                    tr(
                        "Hay una grabación en curso: los cambios se aplicarán en la siguiente.",
                        "A recording is in progress: changes will apply to the next one.",
                    ),
                    app,
                ))
            })
            .child(group(
                tr("Archivos", "Files"),
                [
                    row_stacked(
                        tr("Carpeta de grabaciones", "Recordings folder"),
                        None,
                        with_error(
                            h_flex().gap_2().child(div().flex_1().min_w_0().child(Input::new(&self.record_dir).small())).child(browse).child(reveal),
                            &self.errors.record_dir,
                        ),
                        app,
                    ),
                    row(
                        tr("Formato", "Format"),
                        Some(tr(
                            "MP4 se abre en cualquier reproductor, móvil o editor. MKV conserva todo lo grabado si la app se cierra de golpe o se va la luz; algunos editores lo abren peor.",
                            "MP4 opens in any player, phone or editor. MKV keeps everything recorded if the app quits suddenly or the power goes out; some editors handle it worse.",
                        )),
                        div().debug_selector(|| "record-format".into()).child(choice(
                            "record-format",
                            &main,
                            RecordFormat::ALL.iter().map(|f| (f.label().to_string(), *f)).collect(),
                            format,
                            false,
                            |m, v, cx| {
                                m.config.output.record_format = v;
                                m.settings_changed(cx);
                            },
                        )),
                        app,
                    ),
                ],
                app,
            ))
            .child(
                group(
                    tr("Calidad", "Quality"),
                    [
                        row(
                            tr("Calidad", "Quality"),
                            Some(tr(
                                "Alta calidad graba con mayor nitidez y color fiel sin depender del bitrate de emisión.",
                                "High quality records sharper, with accurate color, regardless of the stream bitrate.",
                            )),
                            choice(
                                "record-quality",
                                &main,
                                RecordQuality::ALL.iter().map(|q| (q.label().to_string(), *q)).collect(),
                                quality,
                                false,
                                |m, v, cx| {
                                    m.config.output.record_quality = v;
                                    m.settings_changed(cx);
                                },
                            ),
                            app,
                        ),
                        row(
                            tr("Códec", "Codec"),
                            Some(tr(
                                "HEVC da mejor nitidez en texto y archivos más ligeros. H.264 ofrece la máxima compatibilidad.",
                                "HEVC gives sharper text and smaller files. H.264 offers the widest compatibility.",
                            )),
                            choice(
                                "record-codec",
                                &main,
                                RecordCodec::ALL.iter().map(|c| (c.label().to_string(), *c)).collect(),
                                codec,
                                quality == RecordQuality::SameAsStream,
                                |m, v, cx| {
                                    m.config.output.record_codec = v;
                                    m.settings_changed(cx);
                                },
                            ),
                            app,
                        ),
                        row(
                            tr("Pistas separadas", "Separate tracks"),
                            Some(tr(
                                "Activado: guarda la mezcla y una pista por canal para editar cada sonido por separado. Desactivado: guarda sólo la mezcla.",
                                "On: saves the mix and one track per channel so you can edit sounds separately. Off: saves only the mix.",
                            )),
                            Switch::new("record-tracks").checked(record_tracks).on_change(on(&main, |m, on: &bool, _, cx| {
                                m.config.output.record_tracks = *on;
                                m.settings_changed(cx);
                            })),
                            app,
                        ),
                        row(
                            tr("Grabar también cada directo", "Also record every stream"),
                            Some(tr(
                                "La grabación empieza al iniciar la transmisión y se guarda al terminarla, con el audio de la grabación. Un cambio se aplica desde el próximo directo.",
                                "Recording starts when the stream starts and is saved when it ends, with the recording's audio. A change applies from the next stream.",
                            )),
                            Switch::new("record-with-stream").checked(record_with_stream).on_change(on(&main, |m, on: &bool, _, cx| {
                                m.config.output.record_with_stream = *on;
                                m.settings_changed(cx);
                            })),
                            app,
                        ),
                    ],
                    app,
                )
                .child(footnote(summary, app)),
            )
    }

    /// «Cambiar»: las siguientes teclas (con Ctrl, Alt o una F) son el atajo.
    /// Esc lo deja como estaba.
    fn capture_shortcut(&mut self, action: ShortcutAction, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        let sub = cx.intercept_keystrokes(move |event, _, cx| {
            if event.keystroke.is_modifier_key() {
                return;
            }
            cx.stop_propagation();
            let keystroke = event.keystroke.clone();
            if let Some(view) = view.upgrade() {
                // Después: no se quita el interceptor mientras se ejecuta.
                cx.defer(move |cx| view.update(cx, |this, cx| this.captured(&keystroke, cx)));
            }
        });
        self.capturing = Some((action, sub));
        self.shortcut_error = None;
        cx.notify();
    }

    fn captured(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let Some((action, _)) = self.capturing.take() else { return };
        let m = &keystroke.modifiers;
        if keystroke.key == "escape" && !m.modified() {
            cx.notify();
            return;
        }
        let mut parts = Vec::new();
        for (on, name) in [
            (m.control, "ctrl"),
            (m.alt, "alt"),
            (m.shift, "shift"),
            (m.platform, if cfg!(target_os = "macos") { "cmd" } else { "super" }),
        ] {
            if on {
                parts.push(name);
            }
        }
        parts.push(&keystroke.key);
        let keys = parts.join("-");
        if let Err(e) = self.main.update(cx, |m, cx| m.set_shortcut(action, Some(&keys), cx)) {
            self.shortcut_error = Some((action, e));
        }
        cx.notify();
    }

    fn shortcuts_group(&self, cx: &mut Context<Self>) -> AnyElement {
        let main = self.main.clone();
        let shortcuts = main.read(cx).config.ui.shortcuts.clone();
        let global_error = main.read(cx).global_shortcuts_error.clone();
        let capturing = self.capturing.as_ref().map(|(a, _)| *a);
        let global = {
            let theme = cx.theme();
            let switch = div().debug_selector(|| "shortcuts-global".into()).child(
                Switch::new("shortcuts-global")
                    .checked(shortcuts.global)
                    .on_change(on(&main, |m, on: &bool, _, cx| m.set_global_shortcuts(*on, cx))),
            );
            let control = v_flex().items_end().gap_1().child(switch).when_some(global_error, |el, e| {
                el.child(div().text_xs().text_color(theme.danger).child(e))
            });
            row(
                tr("También con la app en segundo plano", "Also when the app is in the background"),
                Some(tr_os(
                    [
                        "Funcionan aunque estés en otra app (en un juego, por ejemplo).",
                        "They work even while you're in another app (a game, for example).",
                    ],
                    if cfg!(windows) {
                        [
                            "Funcionan aunque estés en otra app (en un juego, por ejemplo). Si otra app ya usa unas teclas, ese atajo sólo funciona aquí.",
                            "They work even while you're in another app (a game, for example). If another app already uses some keys, that shortcut only works here.",
                        ]
                    } else {
                        [
                            "Funcionan aunque estés en otra app (en un juego, por ejemplo). La primera vez el escritorio pregunta si los permites, y en sus ajustes se pueden cambiar las teclas.",
                            "They work even while you're in another app (a game, for example). The first time, the desktop asks whether to allow them, and its settings can change the keys.",
                        ]
                    },
                )),
                control,
                cx,
            )
        };
        // En macOS todavía no hay atajos globales: no se ofrece.
        let global = (!cfg!(target_os = "macos")).then_some(global);
        let rows: Vec<AnyElement> = ShortcutAction::ALL
            .into_iter()
            .map(|action| {
                let id = action.id();
                let waiting = capturing == Some(action);
                let current = shortcuts.get(action);
                let keys: SharedString = if waiting {
                    tr("Pulsa las teclas… (Esc: cancelar)", "Press the keys… (Esc: cancel)").into()
                } else {
                    current.as_deref().map(crate::shortcuts::display).unwrap_or_else(|| tr("Sin atajo", "No shortcut").into()).into()
                };
                let is_default = current.as_deref() == Some(action.default_keys().as_str());
                let error = self.shortcut_error.as_ref().filter(|(a, _)| *a == action).map(|(_, e)| e.clone());
                let theme = cx.theme();
                let control = h_flex()
                    .gap_1()
                    .child(
                        div()
                            .min_w(px(150.))
                            .px_2()
                            .py_1()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(if waiting { theme.ring } else { theme.border })
                            .text_sm()
                            .text_color(if current.is_none() && !waiting { theme.muted_foreground } else { theme.foreground })
                            .child(keys),
                    )
                    .child(
                        div().debug_selector(move || format!("shortcut-change-{id}")).child(
                            Button::new(("shortcut-change", action as usize))
                                .outline()
                                .small()
                                .label(tr("Cambiar", "Change"))
                                .disabled(waiting)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.capture_shortcut(action, cx))),
                        ),
                    )
                    .when(current.is_some(), |el| {
                        let main = main.clone();
                        el.child(
                            Button::new(("shortcut-remove", action as usize))
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .tooltip(tr("Quitar el atajo", "Remove the shortcut"))
                                .on_click(on(&main, move |m, _: &ClickEvent, _, cx| {
                                    let _ = m.set_shortcut(action, None, cx);
                                })),
                        )
                    })
                    .when(!is_default, |el| {
                        let main = main.clone();
                        el.child(
                            Button::new(("shortcut-reset", action as usize))
                                .ghost()
                                .small()
                                .icon(IconName::Undo2)
                                .tooltip(trf!("Volver a {}", "Back to {}", crate::shortcuts::display(&action.default_keys())))
                                .on_click(on(&main, move |m, _: &ClickEvent, _, cx| {
                                    let _ = m.set_shortcut(action, Some(&action.default_keys()), cx);
                                })),
                        )
                    });
                let control = v_flex().items_end().gap_1().child(control).when_some(error, |el, e| {
                    el.child(div().debug_selector(|| "shortcut-error".into()).text_xs().text_color(theme.danger).child(e))
                });
                row(action.label(), None, control, cx)
            })
            .chain(global)
            .collect();
        group(tr("Atajos de teclado", "Keyboard shortcuts"), rows, cx).into_any_element()
    }

    fn mouse_tab(&self, cx: &mut Context<Self>) -> Div {
        let shortcuts = self.shortcuts_group(cx);
        let main = &self.main;
        let m = main.read(cx);
        let bindings = m.config.mouse_buttons.clone();
        let learning = m.mouse_learning;
        let scenes: Vec<(u64, String)> = m.config.scenes.iter().map(|s| (s.id, s.name.clone())).collect();
        let cx: &App = cx;
        let theme = cx.theme();
        let mut rows: Vec<AnyElement> = bindings
            .iter()
            .map(|binding| {
                let button = binding.button;
                let mut options: Vec<(String, (i64, MouseAction))> =
                    mouse_actions(&scenes).into_iter().map(|(label, action)| (label, (button, action))).collect();
                if !options.iter().any(|(_, (_, a))| *a == binding.action) {
                    options.push((tr("Escena borrada (no hace nada)", "Deleted scene (does nothing)").into(), (button, binding.action)));
                }
                row(
                    mouse_button_name(button),
                    None,
                    h_flex()
                        .gap_1()
                        .child(choice(("mouse-action", button as usize), main, options, (button, binding.action), false, |m, (b, a), cx| {
                            m.set_mouse_action(b, a, cx)
                        }))
                        .child(
                            Button::new(("mouse-remove", button as usize))
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .tooltip(tr("Quitar este botón", "Remove this button"))
                                .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.remove_mouse_button(button, cx))),
                        ),
                    cx,
                )
            })
            .collect();
        if learning {
            rows.push(
                h_flex()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(theme.primary)
                            .child(tr("Pulsa el botón del ratón que quieras asignar…", "Press the mouse button you want to assign…")),
                    )
                    .child(
                        Button::new("mouse-learn-cancel")
                            .outline()
                            .small()
                            .label(tr("Cancelar", "Cancel"))
                            .on_click(on(main, |m, _: &ClickEvent, _, cx| m.learn_mouse_button(false, cx))),
                    )
                    .into_any_element(),
            );
        } else if rows.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(tr("Todavía no hay botones asignados.", "No buttons assigned yet."))
                    .into_any_element(),
            );
        }
        let missing_permission = (learning || !bindings.is_empty()) && !::platform::input::has_permission();
        let language = m.config.ui.language;
        let languages = crate::i18n::Language::ALL.iter().map(|l| (l.label().to_string(), *l)).collect();
        let hide_notifications = m.config.hide_notifications;
        v_flex()
            .gap_6()
            .child(group(
                tr("Aplicación", "App"),
                [
                    row(
                        tr("Idioma", "Language"),
                        None,
                        choice("language", main, languages, language, false, |m, l, cx| m.set_language(l, cx)),
                        cx,
                    ),
                    row(
                        tr("Tamaño de la interfaz", "Interface size"),
                        Some(tr(
                            "Agranda o reduce botones, iconos y textos. Se aplica al soltar. Si la ventana es pequeña para ese tamaño, se usa el mayor que cabe hasta que la agrandes.",
                            "Makes buttons, icons and text bigger or smaller. Applies when you let go. If the window is too small for that size, the biggest that fits is used until you enlarge it.",
                        )),
                        h_flex()
                            .gap_3()
                            .w(px(240.))
                            .child(div().flex_1().debug_selector(|| "settings-zoom".into()).child(Slider::new(&self.zoom)))
                            .child(
                                div()
                                    .w(px(44.))
                                    .text_sm()
                                    .text_right()
                                    .child(format!("{:.0} %", self.zoom.read(cx).value().start() * 100.)),
                            ),
                        cx,
                    ),
                ]
                .into_iter()
                // Ocultar los avisos y los botones extra del ratón son cosas de
                // macOS: en Linux no hacen nada, así que no se ofrecen.
                .chain(cfg!(target_os = "macos").then(|| {
                    row(
                        tr("Ocultar las notificaciones", "Hide notifications"),
                        Some(tr(
                            "Los avisos de macOS no salen en el directo ni en las grabaciones al capturar la pantalla. Tú los sigues viendo.",
                            "macOS notifications stay out of your stream and recordings when you capture the screen. You still see them.",
                        )),
                        Switch::new("hide-notifications")
                            .checked(hide_notifications)
                            .on_change(on(main, |m, on: &bool, _, cx| m.set_hide_notifications(*on, cx))),
                        cx,
                    )
                })),
                cx,
            ))
            .child(shortcuts)
            .when(cfg!(target_os = "macos"), |el| el.child(
                v_flex()
                    .gap_2()
                    .child(group_title(tr("Botones del ratón", "Mouse buttons"), cx))
                    .when(missing_permission, |el| {
                        // El aviso se va solo al volver a la app con el permiso
                        // dado: la ventana se repinta al activarse.
                        el.child(
                            notice(
                                tr(
                                    concat!("Falta el permiso de Accesibilidad: actívalo para ", app_name!(), " en Ajustes del Sistema."),
                                    concat!("Accessibility permission missing: turn it on for ", app_name!(), " in System Settings."),
                                ),
                                cx,
                            )
                            .child(
                                Button::new("mouse-permission")
                                    .xsmall()
                                    .outline()
                                    .flex_none()
                                    .icon(IconName::ExternalLink)
                                    .label(tr("Dar permiso", "Grant permission"))
                                    .on_click(|_, _, cx| {
                                        ::platform::input::request_permission();
                                        cx.open_url(::platform::input::PERMISSION_SETTINGS_URL);
                                    }),
                            ),
                        )
                    })
                    .child(card(rows, cx))
                    .child(footnote(
                        tr(
                            "Los botones extra del ratón (la rueda y los laterales; nunca el izquierdo ni el derecho) funcionan aunque estés en otra app, y allí dejan de hacer lo que hacían: por ejemplo, atrás y adelante en el navegador.",
                            "Extra mouse buttons (the wheel and side buttons; never left or right) work even while you're in another app, and stop doing what they did there: back and forward in the browser, for example.",
                        ),
                        cx,
                    ))
                    .when(!learning, |el| {
                        el.child(
                            h_flex().pt_1().child(
                                Button::new("mouse-learn")
                                    .outline()
                                    .small()
                                    .icon(IconName::Plus)
                                    .label(tr("Asignar botón", "Assign button"))
                                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.learn_mouse_button(true, cx))),
                            ),
                        )
                    }),
            ))
    }
}

/// Nombre de un botón del ratón por su `buttonNumber` de macOS.
fn mouse_button_name(button: i64) -> String {
    match button {
        2 => tr("Rueda (clic central)", "Wheel (middle click)").into(),
        3 => tr("Lateral trasero", "Back side button").into(),
        4 => tr("Lateral delantero", "Forward side button").into(),
        n => trf!("Botón {}", "Button {}", n + 1),
    }
}

/// Lo que puede hacer un botón del ratón. Emitir y grabar se quedan fuera: un
/// clic sin querer no debe cortar un directo.
fn mouse_actions(scenes: &[(u64, String)]) -> Vec<(String, MouseAction)> {
    let mut out = vec![
        (tr("Escena siguiente", "Next scene").to_string(), MouseAction::NextScene),
        (tr("Escena anterior", "Previous scene").into(), MouseAction::PreviousScene),
        (tr("Volver a la escena de antes", "Back to the last scene").into(), MouseAction::LastScene),
    ];
    out.extend(scenes.iter().map(|(id, name)| (trf!("Ir a «{name}»", "Go to “{name}”"), MouseAction::Scene(*id))));
    out.extend([
        (tr("Silenciar o activar el micrófono", "Mute or unmute the mic").into(), MouseAction::ToggleMic),
        (tr("Silenciar o activar el audio del sistema", "Mute or unmute system audio").into(), MouseAction::ToggleSystemAudio),
        (
            tr("Iniciar o pausar las cuentas atrás de la escena", "Start or pause the scene's countdowns").into(),
            MouseAction::ToggleCountdowns,
        ),
        (tr("Quitar el mensaje destacado del chat", "Clear the highlighted chat message").into(), MouseAction::ClearChatHighlight),
        (tr("Guardar un clip del último minuto", "Save a clip of the last minute").into(), MouseAction::SaveClip),
        (tr("Guardar un short del último minuto", "Save a short of the last minute").into(), MouseAction::SaveShort),
    ]);
    out
}

/// Veces que se ha construido el cuerpo de Ajustes en este hilo.
#[cfg(test)]
pub fn renders() -> usize {
    RENDERS.with(std::cell::Cell::get)
}

#[cfg(test)]
thread_local! {
    static RENDERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        RENDERS.with(|n| n.set(n.get() + 1));
        let tab = self.tab;
        let body = match tab {
            0 => self.stream_tab(cx),
            1 => self.output_tab(cx),
            2 => self.video_tab(cx),
            3 => self.audio_tab(cx),
            4 => self.record_tab(cx),
            _ => self.mouse_tab(cx),
        };
        let theme = cx.theme();
        // La barra lateral la pinta `SettingsNav` (ver `open_with`): aquí la cabecera y el cuerpo.
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .flex_none()
                    .gap_1()
                    .pl_8()
                    // Hueco para el botón de cerrar del diálogo.
                    .pr_12()
                    .pt_6()
                    .pb_4()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().text_xl().font_semibold().child(tabs()[tab]))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(section_lead(tab))),
            )
            .child(
                div().flex_1().min_h_0().child(
                    v_flex()
                        .size_full()
                        .child(body.px_8().pt_6().pb_8())
                        .overflow_y_scrollbar()
                        // Cada sección con su desplazamiento: al cambiar de una a otra se empieza arriba.
                        .id(("settings-body", tab)),
                ),
            )
    }
}
