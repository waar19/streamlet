//! Interacción real con el ratón: los eventos pasan por el hit-testing y el
//! despacho de GPUI, igual que en la app, sobre una ventana headless.

use super::main_view::{HOLD_TO_TOGGLE, Shell};
use crate::config::{Canvas, Config, Source, SourceKind};
use gpui_kit::{
    AppContext as _, Bounds, Modifiers, MouseButton, Pixels, TestAppContext, VisualTestContext,
    WindowBounds, WindowOptions, point, px, size,
};

fn config_with_box() -> (Config, u64) {
    let dir = std::env::temp_dir().join(format!("midulive-mouse-test-{}", std::process::id()));
    crate::config::use_test_dir(dir);
    let mut config = Config::default();
    config.audio.mic_enabled = false;
    config.audio.system_enabled = false;
    let canvas = (config.video.width, config.video.height);
    let mut source = Source::new("Caja", SourceKind::Color { rgb: 0xFF0000 }, canvas);
    (source.x, source.y, source.w, source.h) = (200., 200., 480., 270.);
    let id = source.id;
    config.scenes[0].sources.push(source);
    (config, id)
}

/// Punto de pantalla correspondiente a una coordenada de lienzo.
fn on_screen(rect: Bounds<Pixels>, canvas: (u32, u32), x: f32, y: f32) -> gpui_kit::Point<Pixels> {
    let k = f32::from(rect.size.width) / canvas.0 as f32;
    point(rect.origin.x + px(x * k), rect.origin.y + px(y * k))
}

#[gpui_kit::test]
fn dragging_in_the_preview_selects_moves_and_resizes(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (config, id) = config_with_box();
    let canvas = (config.video.width, config.video.height);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(1320.), px(860.)),
        })),
        ..WindowOptions::default()
    };
    let (handle, shell) = cx
        .update(|cx| gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
        .expect("open window");
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    // Dos frames: el primero registra la geometría del preview.
    for _ in 0..2 {
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        })
        .unwrap();
    }
    let rect = shell.read_with(cx, |shell, cx| shell.preview_video_rect(cx)).expect("preview laid out");
    assert!(f32::from(rect.size.width) > 300., "el preview debe tener tamaño útil: {rect:?}");
    let k = canvas.0 as f32 / f32::from(rect.size.width); // px de lienzo por px de pantalla

    let mut cx = VisualTestContext::from_window(handle, cx);
    let none = Modifiers::default();

    // 1) Clic en vacío: nada seleccionado.
    cx.simulate_click(on_screen(rect, canvas, 1500., 900.), none);
    main.read_with(&cx, |m, _| assert_eq!(m.selected, None));

    // 2) Arrastrar la caja 80 px de pantalla a la derecha y 40 hacia abajo.
    let start = on_screen(rect, canvas, 440., 335.);
    let end = point(start.x + px(80.), start.y + px(40.));
    cx.simulate_mouse_down(start, MouseButton::Left, none);
    cx.simulate_mouse_move(end, Some(MouseButton::Left), none);
    cx.simulate_mouse_up(end, MouseButton::Left, none);
    main.read_with(&cx, |m, _| {
        assert_eq!(m.selected, Some(id), "el clic sobre la caja la selecciona");
        let s = m.source(id).unwrap();
        assert!((s.x - (200. + 80. * k)).abs() <= 2., "x = {}", s.x);
        assert!((s.y - (200. + 40. * k)).abs() <= 2., "y = {}", s.y);
        assert_eq!((s.w, s.h), (480., 270.), "mover no cambia el tamaño");
    });

    // 3) Tirador inferior derecho: agrandar manteniendo la proporción 16:9.
    let (x, y, w, h) = main.read_with(&cx, |m, _| {
        let s = m.source(id).unwrap();
        (s.x, s.y, s.w, s.h)
    });
    let corner = on_screen(rect, canvas, x + w, y + h);
    let dragged = point(corner.x + px(60.), corner.y + px(10.));
    cx.simulate_mouse_down(corner, MouseButton::Left, none);
    cx.simulate_mouse_move(dragged, Some(MouseButton::Left), none);
    cx.simulate_mouse_up(dragged, MouseButton::Left, none);
    main.read_with(&cx, |m, _| {
        let s = m.source(id).unwrap();
        assert!((s.w - (w + 60. * k)).abs() <= 2., "ancho = {}", s.w);
        assert!((s.w / s.h - 16. / 9.).abs() < 0.01, "proporción = {}", s.w / s.h);
        assert_eq!((s.x, s.y), (x, y), "la esquina opuesta queda fija");
    });

    // 4) Clic fuera de la caja: se deselecciona.
    cx.simulate_click(on_screen(rect, canvas, 1800., 1000.), none);
    main.read_with(&cx, |m, _| assert_eq!(m.selected, None));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn stream_shortcut_starts_and_stops_the_broadcast(cx: &mut TestAppContext) {
    use crate::config::{Destination, Platform};
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        cx.bind_keys([gpui_kit::KeyBinding::new("cmd-shift-s", super::ToggleStream, None)]);
    });
    let (mut config, _) = config_with_box();
    config.video.width = 640;
    config.video.height = 360;
    // Destino local sin servidor: basta para comprobar que la emisión arranca y se detiene.
    let mut dest = Destination::new(Platform::Custom);
    dest.server = "rtmp://127.0.0.1:9/live".into();
    dest.key = "prueba".into();
    dest.enabled = true;
    config.destinations = vec![dest];
    let (handle, shell) = cx
        .update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Shell::new(config, window, cx))
            })
        })
        .expect("open window");
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    cx.update_window(handle, |_, window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    })
    .unwrap();

    let mut cx = VisualTestContext::from_window(handle, cx);
    cx.simulate_keystrokes("cmd-shift-s");
    main.read_with(&cx, |m, _| assert!(m.engine.is_streaming(), "⇧⌘S debe iniciar la transmisión"));
    cx.simulate_keystrokes("cmd-shift-s");
    main.read_with(&cx, |m, _| assert!(m.engine.is_streaming(), "⇧⌘S de nuevo no corta sin preguntar"));
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancelar");
    cx.run_until_parked();
    main.read_with(&cx, |m, _| assert!(m.engine.is_streaming(), "cancelar sigue en directo"));
    cx.simulate_keystrokes("cmd-shift-s");
    cx.simulate_prompt_answer("Detener");
    cx.run_until_parked();
    main.read_with(&cx, |m, _| assert!(!m.engine.is_streaming(), "al confirmar se detiene"));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
fn holding_the_stream_button_starts_and_stops_the_broadcast(cx: &mut TestAppContext) {
    use crate::config::{Destination, Platform};
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (mut config, _) = config_with_box();
    config.video.width = 640;
    config.video.height = 360;
    let mut dest = Destination::new(Platform::Custom);
    dest.server = "rtmp://127.0.0.1:9/live".into();
    dest.key = "prueba".into();
    dest.enabled = true;
    config.destinations = vec![dest];
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(1320.), px(860.)),
        })),
        ..WindowOptions::default()
    };
    let (handle, shell) = cx
        .update(|cx| gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
        .expect("open window");
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let draw = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        })
        .unwrap();
    };
    draw(cx);

    let mut cx = VisualTestContext::from_window(handle, cx);
    let button = cx.debug_bounds("toggle-stream").expect("el botón «Iniciar transmisión» está en pantalla");
    assert!(f32::from(button.size.width) > 100. && f32::from(button.size.height) > 24., "{button:?}");
    let redraw = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        })
    };
    // Mantiene pulsado `held` y suelta.
    let hold = |cx: &mut VisualTestContext, at, held| {
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        cx.executor().advance_clock(held);
        cx.run_until_parked();
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
    };

    // Un clic, o soltar antes de tiempo, no inicia nada.
    cx.simulate_click(button.center(), Modifiers::default());
    hold(&mut cx, button.center(), HOLD_TO_TOGGLE / 2);
    main.read_with(&cx, |m, _| assert!(!m.engine.is_streaming(), "un clic no basta para emitir"));

    hold(&mut cx, button.center(), HOLD_TO_TOGGLE);
    main.read_with(&cx, |m, _| assert!(m.engine.is_streaming(), "mantener pulsado inicia la transmisión"));

    // El botón pasa a «Detener transmisión» en el mismo sitio: tampoco basta un clic.
    redraw(&mut cx);
    let button = cx.debug_bounds("toggle-stream").expect("el botón sigue en pantalla");
    cx.simulate_click(button.center(), Modifiers::default());
    main.read_with(&cx, |m, _| assert!(m.engine.is_streaming(), "un clic no detiene la transmisión"));
    hold(&mut cx, button.center(), HOLD_TO_TOGGLE);
    main.read_with(&cx, |m, _| assert!(!m.engine.is_streaming(), "mantener pulsado la detiene"));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

/// Una columna del panel que se reutiliza mientras el panel se rehace (p. ej.
/// el mezclador cuando cambian los destinos en directo) sigue respondiendo a
/// los clics: sus zonas activas se trasladan con ella.
#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
fn a_reused_dock_column_keeps_its_clicks(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (mut config, _) = config_with_box();
    config.audio.mic_device = Some("AppleUSBAudioEngine:Acme:Micro de prueba:0000:1".into());
    let menu_space = 32. * (crate::engine::devices::list_microphones().len() + 2) as f32;
    config.ui.dock_height = 268. + menu_space;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(1320.), px(860. + menu_space)),
        })),
        ..WindowOptions::default()
    };
    let (handle, shell) = cx
        .update(|cx| gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
        .expect("open window");
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let mut cx = VisualTestContext::from_window(handle, cx);
    // Sin `refresh`: los frames normales reutilizan lo que no está sucio.
    let draw = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        })
    };
    draw(&mut cx);
    draw(&mut cx);
    let button = cx.debug_bounds("mixer-mic-device").expect("selector de micrófono en el mezclador");
    for _ in 0..3 {
        // Un frame que rehace el panel y otro que lo reutiliza entero.
        let before = shell.read_with(&cx, |shell, cx| shell.dock_panel_renders(cx));
        shell.update(&mut cx, |s, cx| s.notify_dock(cx));
        draw(&mut cx);
        draw(&mut cx);
        assert_eq!(shell.read_with(&cx, |shell, cx| shell.dock_panel_renders(cx)), before, "las columnas se reutilizan");
    }
    assert_eq!(cx.debug_bounds("mixer-mic-device"), Some(button), "en el mismo sitio");
    cx.simulate_click(button.center(), Modifiers::default());
    draw(&mut cx);
    draw(&mut cx);
    let first = point(button.origin.x + px(40.), button.origin.y + button.size.height + px(20.));
    cx.simulate_click(first, Modifiers::default());
    main.read_with(&cx, |m, _| assert_eq!(m.config.audio.mic_device, None, "el clic llega al menú del mezclador"));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
fn choosing_the_microphone_from_the_mixer(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    // Micro desactivado (no se abre ningún dispositivo) y elegido uno que no está conectado.
    let (mut config, _) = config_with_box();
    config.audio.mic_device = Some("AppleUSBAudioEngine:Acme:Micro de prueba:0000:1".into());
    // El menú se desplaza para caber en la ventana. Deja sitio bajo el botón
    // también en equipos con varios micrófonos físicos o virtuales.
    let menu_space = 32. * (crate::engine::devices::list_microphones().len() + 2) as f32;
    config.ui.dock_height = 268. + menu_space;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(1320.), px(860. + menu_space)),
        })),
        ..WindowOptions::default()
    };
    let (handle, shell) = cx
        .update(|cx| gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
        .expect("open window");
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let mut cx = VisualTestContext::from_window(handle, cx);
    let draw = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        })
    };
    draw(&mut cx);
    draw(&mut cx);
    let button = cx.debug_bounds("mixer-mic-device").expect("selector de micrófono en el mezclador");
    cx.simulate_click(button.center(), Modifiers::default());
    draw(&mut cx);
    draw(&mut cx);
    // La primera opción del menú (justo debajo del botón) es siempre «Predeterminado del sistema».
    let first = point(button.origin.x + px(40.), button.origin.y + button.size.height + px(20.));
    cx.simulate_click(first, Modifiers::default());
    main.read_with(&cx, |m, _| assert_eq!(m.config.audio.mic_device, None, "el clic elige el predeterminado"));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn dragging_the_dock_edge_changes_its_height(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (config, _) = config_with_box();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(1320.), px(860.)),
        })),
        ..WindowOptions::default()
    };
    let (handle, shell) = cx
        .update(|cx| gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
        .expect("open window");
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let mut cx = VisualTestContext::from_window(handle, cx);
    let draw = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        })
    };
    let height = |cx: &mut VisualTestContext| main.read_with(cx, |m, _| m.config.ui.dock_height);
    draw(&mut cx);
    let window_h = cx.update(|window, _| f32::from(window.viewport_size().height));
    let none = Modifiers::default();
    // Borde superior del panel inferior: 268 px de paneles + 28 de barra de estado.
    let drag = |cx: &mut VisualTestContext, from: f32, to: f32| {
        let x = px(600.);
        cx.simulate_mouse_down(point(x, px(from)), MouseButton::Left, none);
        cx.simulate_mouse_move(point(x, px(from - 4.)), Some(MouseButton::Left), none);
        cx.simulate_mouse_move(point(x, px(to)), Some(MouseButton::Left), none);
        cx.simulate_mouse_up(point(x, px(to)), MouseButton::Left, none);
        draw(cx);
    };
    let edge = window_h - 268. - 28.;

    // Subir el borde 100 px agranda el panel 100 px.
    drag(&mut cx, edge, edge - 100.);
    assert_eq!(height(&mut cx), 368.);

    // No baja del mínimo.
    drag(&mut cx, edge - 100., window_h - 10.);
    assert_eq!(height(&mut cx), 160.);

    // Ni deja el preview sin sitio.
    drag(&mut cx, window_h - 160. - 28., 0.);
    assert_eq!(height(&mut cx), window_h - 40. - 28. - 140.);

    // Doble clic: altura por defecto.
    let edge = point(px(600.), px(140. + 40.));
    cx.simulate_event(gpui_kit::MouseDownEvent { position: edge, button: MouseButton::Left, modifiers: none, click_count: 1, first_mouse: false });
    cx.simulate_event(gpui_kit::MouseUpEvent { position: edge, button: MouseButton::Left, modifiers: none, click_count: 1 });
    cx.simulate_event(gpui_kit::MouseDownEvent { position: edge, button: MouseButton::Left, modifiers: none, click_count: 2, first_mouse: false });
    cx.simulate_event(gpui_kit::MouseUpEvent { position: edge, button: MouseButton::Left, modifiers: none, click_count: 2 });
    assert_eq!(height(&mut cx), 0.);
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

/// Con los dos lienzos a la vista van uno al lado del otro, a la misma altura,
/// y un clic en cualquiera de ellos lo convierte en el que se edita.
#[gpui_kit::test]
fn clicking_a_canvas_in_the_preview_edits_it(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (mut config, _) = config_with_box();
    config.vertical.enabled = true;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(1320.), px(860.)),
        })),
        ..WindowOptions::default()
    };
    let (handle, shell) = cx
        .update(|cx| gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
        .expect("open window");
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    for _ in 0..2 {
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        })
        .unwrap();
    }
    let rect = |canvas| shell.read_with(cx, |shell, cx| shell.preview_canvas_rect(canvas, cx)).expect("lienzo visible");
    let (horizontal, vertical) = (rect(Canvas::Main), rect(Canvas::Vertical));
    assert_eq!(horizontal.size.height, vertical.size.height, "misma altura");
    assert!(horizontal.right() < vertical.left(), "uno al lado del otro: {horizontal:?} {vertical:?}");
    let aspect = |r: Bounds<Pixels>| f32::from(r.size.width) / f32::from(r.size.height);
    assert!((aspect(horizontal) - 16. / 9.).abs() < 0.01 && (aspect(vertical) - 9. / 16.).abs() < 0.01);

    let mut cx = VisualTestContext::from_window(handle, cx);
    cx.simulate_click(vertical.center(), Modifiers::default());
    main.read_with(&cx, |m, _| assert_eq!(m.editing_canvas(), Canvas::Vertical));
    cx.simulate_click(horizontal.center(), Modifiers::default());
    main.read_with(&cx, |m, _| assert_eq!(m.editing_canvas(), Canvas::Main));
}

/// Una fuente del vertical más ancha que el lienzo (p. ej. una pantalla que lo
/// rellena) saca sus tiradores por encima del horizontal: agarrarlos sigue
/// editando el vertical en vez de saltar al otro lienzo.
#[gpui_kit::test]
fn a_handle_sticking_out_of_the_vertical_canvas_can_be_dragged(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (mut config, id) = config_with_box();
    config.vertical.enabled = true;
    let vertical_size = config.canvas_size(Canvas::Vertical);
    // En el vertical, la caja sobresale 600 px por la izquierda.
    let source = config.scenes[0].sources.iter_mut().find(|s| s.id == id).unwrap();
    let mut view = source.view(Canvas::Vertical);
    (view.x, view.y, view.w, view.h) = (-600., 660., 1680., 600.);
    source.apply_view(Canvas::Vertical, view);
    let main_layout = source.layout(Canvas::Main);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(1320.), px(860.)),
        })),
        ..WindowOptions::default()
    };
    let (handle, shell) = cx
        .update(|cx| gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
        .expect("open window");
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    main.update(cx, |m, cx| {
        m.set_editing(Canvas::Vertical, cx);
        m.selected = Some(id);
    });
    for _ in 0..2 {
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        })
        .unwrap();
    }
    let rect = |canvas| shell.read_with(cx, |shell, cx| shell.preview_canvas_rect(canvas, cx)).expect("lienzo visible");
    let (horizontal, vertical) = (rect(Canvas::Main), rect(Canvas::Vertical));
    let grip = on_screen(vertical, vertical_size, -600., 960.);
    assert!(horizontal.contains(&grip), "el tirador izquierdo cae sobre el horizontal: {grip:?} {horizontal:?}");

    let mut cx = VisualTestContext::from_window(handle, cx);
    let none = Modifiers::default();
    let dragged = point(grip.x + px(20.), grip.y);
    cx.simulate_mouse_down(grip, MouseButton::Left, none);
    cx.simulate_mouse_move(dragged, Some(MouseButton::Left), none);
    cx.simulate_mouse_up(dragged, MouseButton::Left, none);
    main.read_with(&cx, |m, _| {
        assert_eq!(m.editing_canvas(), Canvas::Vertical, "sigue editando el vertical");
        assert_eq!(m.selected, Some(id), "y la misma fuente");
        let s = m.source(id).unwrap();
        assert!(s.x > -600. && s.w < 1680., "el tirador la estrecha por la izquierda: x={} w={}", s.x, s.w);
        let stored = m.config.active_scene().sources.iter().find(|s| s.id == id).unwrap();
        assert_eq!(stored.layout(Canvas::Main), main_layout, "el horizontal no se toca");
    });
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn right_clicking_the_preview_selects_and_opens_the_source_menu(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (config, id) = config_with_box();
    let canvas = (config.video.width, config.video.height);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.), px(0.)), size: size(px(1320.), px(860.)) })),
        ..WindowOptions::default()
    };
    let (handle, shell) = cx
        .update(|cx| gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
        .expect("open window");
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    for _ in 0..2 {
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        })
        .unwrap();
    }
    let rect = shell.read_with(cx, |shell, cx| shell.preview_video_rect(cx)).expect("preview laid out");
    let mut cx = VisualTestContext::from_window(handle, cx);
    let none = Modifiers::default();
    let right_click = |cx: &mut VisualTestContext, at| {
        cx.simulate_mouse_down(at, MouseButton::Right, none);
        cx.simulate_mouse_up(at, MouseButton::Right, none);
        cx.run_until_parked();
    };

    // Sobre la caja: queda elegida y se abre su menú. Su primera opción
    // («Copiar fuente») copia esa fuente.
    let press = on_screen(rect, canvas, 440., 335.);
    right_click(&mut cx, press);
    main.read_with(&cx, |m, _| assert_eq!(m.selected, Some(id)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let item = point(press.x + px(30.), press.y + px(17.));
    cx.simulate_mouse_move(item, None, none);
    cx.simulate_click(item, none);
    cx.run_until_parked();
    main.read_with(&cx, |m, _| {
        assert!(matches!(&m.clipboard, Some(super::clipboard::Clip::Source(s)) if s.id == id), "el menú es el de la caja");
    });

    // En vacío: sin fuente elegida.
    right_click(&mut cx, on_screen(rect, canvas, 1500., 900.));
    main.read_with(&cx, |m, _| assert_eq!(m.selected, None));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn mic_shortcut_mutes_and_unmutes(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        cx.bind_keys([gpui_kit::KeyBinding::new("cmd-shift-m", super::ToggleMic, None)]);
    });
    let (config, _) = config_with_box();
    let (handle, shell) = cx
        .update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Shell::new(config, window, cx))
            })
        })
        .expect("open window");
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    cx.update_window(handle, |_, window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    })
    .unwrap();
    let mut cx = VisualTestContext::from_window(handle, cx);
    let muted = main.read_with(&cx, |m, _| m.config.audio.mic_muted);
    cx.simulate_keystrokes("cmd-shift-m");
    main.read_with(&cx, |m, _| assert_eq!(m.config.audio.mic_muted, !muted, "silencia el micro"));
    cx.simulate_keystrokes("cmd-shift-m");
    main.read_with(&cx, |m, _| assert_eq!(m.config.audio.mic_muted, muted, "y lo vuelve a abrir"));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

/// Los tiradores de una fuente mucho mayor que el preview quedan en su borde.
#[test]
fn handles_of_a_huge_source_stay_inside_the_preview() {
    use super::main_view::handles_within;
    let area = Some((-100., -10., 1300., 1940.));
    let all = handles_within((-3000., 0., 5000., 1920.), area);
    for ((x, y), _) in all {
        assert!((-100. ..=1200.).contains(&x) && (-10. ..=1930.).contains(&y), "({x}, {y})");
    }
    assert_eq!(all[6].0, (-100., 960.), "el izquierdo, en el borde y a media altura");
    assert_eq!(handles_within((10., 20., 100., 50.), area)[3].0, (110., 70.), "uno que cabe no se mueve");
    assert_eq!(handles_within((10., 20., 100., 50.), None)[0].0, (10., 20.));
}

/// Un atajo cambiado en Ajustes responde con sus teclas nuevas y ya no con
/// las de siempre; los demás siguen igual.
#[gpui_kit::test]
fn a_changed_shortcut_takes_effect_at_once(cx: &mut TestAppContext) {
    use crate::shortcuts::ShortcutAction;
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let (config, _) = config_with_box();
    cx.update(|cx| super::bind_keys(cx, &config.ui.shortcuts));
    let (handle, shell) = cx
        .update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Shell::new(config, window, cx))
            })
        })
        .expect("open window");
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    cx.update_window(handle, |_, window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    })
    .unwrap();
    let mut cx = VisualTestContext::from_window(handle, cx);
    let muted = main.read_with(&cx, |m, _| m.config.audio.mic_muted);
    main.update(&mut cx, |m, cx| m.set_shortcut(ShortcutAction::ToggleMic, Some("alt-m"), cx)).unwrap();
    cx.simulate_keystrokes("ctrl-shift-m");
    main.read_with(&cx, |m, _| assert_eq!(m.config.audio.mic_muted, muted, "las teclas de antes ya no"));
    cx.simulate_keystrokes("alt-m");
    main.read_with(&cx, |m, _| assert_eq!(m.config.audio.mic_muted, !muted, "las nuevas sí"));
    main.update(&mut cx, |m, cx| m.set_shortcut(ShortcutAction::ToggleMic, None, cx)).unwrap();
    cx.simulate_keystrokes("alt-m");
    main.read_with(&cx, |m, _| assert_eq!(m.config.audio.mic_muted, !muted, "sin atajo no hace nada"));
    let taken = main.update(&mut cx, |m, cx| m.set_shortcut(ShortcutAction::SaveClip, Some("ctrl-z"), cx));
    assert!(taken.is_err(), "deshacer es de la app");
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

/// Modo estudio: la vista previa a la izquierda (la que se edita) y el
/// programa a la derecha, sin solaparse, dentro del escenario y con sitio
/// encima para su rótulo. Sin modo estudio, todo es vista previa.
#[test]
fn studio_mode_puts_the_program_next_to_the_preview() {
    use super::main_view::{CANVAS_LABEL, stage_layout};
    use crate::config::Canvas;
    use gpui_kit::{Bounds, point, px, size};
    let stage = Bounds { origin: point(px(10.), px(20.)), size: size(px(1200.), px(500.)) };
    let one = [(Canvas::Main, (1920, 1080))];
    let (preview, program) = stage_layout(stage, &one, false);
    assert_eq!((preview.len(), program.len()), (1, 0));
    let (preview, program) = stage_layout(stage, &one, true);
    assert_eq!((preview.len(), program.len()), (1, 1));
    let (p, q) = (preview[0].1, program[0].1);
    assert!(p.right() <= q.left(), "la vista previa queda a la izquierda: {p:?} {q:?}");
    assert!(p.size.width > q.size.width, "y es la más grande");
    for r in [p, q] {
        assert!(r.left() >= stage.left() && r.right() <= stage.right() && r.bottom() <= stage.bottom(), "{r:?}");
        assert!(r.top() >= stage.top() + px(CANVAS_LABEL), "sitio para el rótulo: {r:?}");
    }
    let two = [(Canvas::Main, (1920, 1080)), (Canvas::Vertical, (1080, 1920))];
    let (preview, program) = stage_layout(stage, &two, true);
    assert_eq!((preview.len(), program.len()), (2, 2));
    let rightmost_preview = preview.iter().map(|(_, r)| r.right()).fold(px(0.), |a, b| a.max(b));
    assert!(program.iter().all(|(_, r)| r.left() >= rightmost_preview));
}
