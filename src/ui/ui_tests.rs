//! Pruebas de integración de la UI en ventana headless.

use super::main_view::{BOTTOM, LEFT, MainView, RIGHT, Shell, TOP, drag_crop};
use super::{dialogs, gpu, settings};
use crate::config::{Canvas, Config, Crop, MIN_VISIBLE, Platform, SourceKind};
use gpui_kit::component::WindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext, WindowOptions};

mod canvases;
mod editing;
mod bench;

/// Fuerza layout, prepaint y paint de un frame completo (detecta pánicos de render).
fn frame(window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
    window.refresh();
    let _ = window.draw(cx);
}

fn test_config() -> Config {
    // Perfil aislado: nunca toca la configuración real ni abre dispositivos.
    let dir = std::env::temp_dir().join(format!("midulive-ui-test-{}", std::process::id()));
    crate::config::use_test_dir(dir);
    let mut config = Config::default();
    config.audio.mic_enabled = false;
    config.audio.system_enabled = false;
    config
}

pub(super) fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<MainView>) {
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    (handle, main)
}

fn open_shell(cx: &mut TestAppContext, config: Config) -> (AnyWindowHandle, Entity<Shell>) {
    open_shell_sized(cx, config, None)
}

/// Como `open_shell`, con la ventana de `size` (ancho, alto).
fn open_shell_sized(cx: &mut TestAppContext, config: Config, size: Option<(f32, f32)>) -> (AnyWindowHandle, Entity<Shell>) {
    use gpui_kit::{Bounds, WindowBounds, point, px};
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let options = WindowOptions {
        window_bounds: size.map(|(w, h)| WindowBounds::Windowed(Bounds { origin: point(px(0.), px(0.)), size: gpui_kit::size(px(w), px(h)) })),
        ..WindowOptions::default()
    };
    let (handle, shell) = cx
        .update(|cx| {
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Shell::new(config, window, cx))
            })
        })
        .expect("open window");
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    (handle, shell)
}

#[gpui_kit::test]
fn quit_can_be_cancelled_during_a_stream_and_recording(cx: &mut TestAppContext) {
    let mut config = test_config();
    config.output.record_dir = Config::path().parent().unwrap().to_string_lossy().into_owned();
    let dest = config.destinations.iter_mut().find(|d| d.platform == Platform::Instagram).unwrap();
    dest.server = "rtmp://127.0.0.1:9/live".into();
    dest.key = "test".into();
    dest.enabled = true;
    let (window, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let path = main.update(cx, |m, _| {
        m.engine.start_stream(&m.config).unwrap();
        m.engine.start_record(&m.config).unwrap()
    });
    cx.update_window(window, |_, window, cx| {
        main.update(cx, |m, cx| settings::open(m, window, cx));
        frame(window, cx);
    }).unwrap();
    cx.dispatch_action(window, super::Quit);
    cx.dispatch_action(window, super::Quit);
    cx.simulate_prompt_answer("Cancelar");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    main.read_with(cx, |m, _| {
        assert!(m.engine.is_streaming() && m.engine.is_recording());
    });
    cx.dispatch_action(window, super::Quit);
    cx.simulate_prompt_answer("Detener y salir");
    cx.run_until_parked();
    assert!(cx.update_window(window, |_, _, _| ()).is_err());
    main.read_with(cx, |m, _| {
        assert!(!m.engine.is_streaming() && !m.engine.is_recording());
    });
    let recording = std::fs::read(&path).unwrap();
    assert!(recording.windows(4).any(|tag| tag == b"moov"), "MP4 finalizado al salir");
    std::fs::remove_file(path).unwrap();
}

#[gpui_kit::test]
fn quit_while_idle_closes_without_prompting(cx: &mut TestAppContext) {
    let (window, _main) = open(cx);
    cx.dispatch_action(window, super::Quit);
    assert!(!cx.has_pending_prompt());
    assert!(cx.update_window(window, |_, _, _| ()).is_err());
}

/// El panel inferior y la barra de estado son vistas cacheadas: ni los frames
/// del preview ni los vúmetros (~60 Hz) las reconstruyen, el tick de cada
/// segundo en reposo sólo repinta la barra de estado y un cambio del estado de
/// la app repinta las dos.
#[gpui_kit::test]
fn dock_repaints_only_what_changes(cx: &mut TestAppContext) {
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    // Sin `refresh`: un frame normal reutiliza lo que no está sucio.
    let draw = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            let _ = window.draw(cx);
        })
        .unwrap()
    };
    let renders = |cx: &mut TestAppContext| shell.read_with(cx, |shell, cx| shell.dock_renders(cx));
    draw(cx);
    draw(cx);
    let start = renders(cx);
    assert!(start.0 > 0 && start.1 > 0, "se pintan al abrir: {start:?}");

    let meters = shell.read_with(cx, |shell, _| shell.dock_meters());
    for _ in 0..3 {
        meters.update(cx, |_, cx| cx.notify());
        draw(cx);
        shell.update(cx, |s, cx| s.notify_preview(cx));
        draw(cx);
    }
    assert_eq!(renders(cx), start, "ni los vúmetros ni el preview reconstruyen el panel");
    let panels = shell.read_with(cx, |shell, cx| shell.dock_panel_renders(cx));

    main.update(cx, |m, cx| m.tick(cx));
    draw(cx);
    assert_eq!(renders(cx), (start.0, start.1 + 1), "en reposo, el tick sólo repinta la barra de estado");

    assert_eq!(shell.read_with(cx, |shell, cx| shell.dock_panel_renders(cx)), panels, "ni sus columnas");
    main.update(cx, |_, cx| cx.notify());
    draw(cx);
    assert_eq!(renders(cx), (start.0 + 1, start.1 + 2), "un cambio de la app repinta las dos");
    assert_eq!(shell.read_with(cx, |shell, cx| shell.dock_panel_renders(cx)), panels.map(|n| n + 1), "y todas las columnas");
    main.update(cx, |m, _| m.engine.shutdown());
}

/// En directo, el tick de cada segundo rehace lo que muestra el reloj, los kbps
/// y el estado de los destinos (barras superior y de estado, columnas de
/// destinos y controles), no escenas, fuentes, mezclador ni lo que sólo sigue a
/// la app (Ajustes, editor de fuente…).
#[gpui_kit::test]
fn live_tick_only_rebuilds_the_live_stats(cx: &mut TestAppContext) {
    let mut config = test_config();
    let dest = config.destinations.iter_mut().find(|d| d.platform == Platform::Instagram).unwrap();
    dest.server = "rtmp://127.0.0.1:9/live".into();
    dest.key = "test".into();
    dest.enabled = true;
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let draw = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            let _ = window.draw(cx);
        })
        .unwrap()
    };
    main.update(cx, |m, cx| {
        m.engine.start_stream(&m.config).unwrap();
        m.tick(cx);
    });
    draw(cx);
    // Lo que observa la app entera (preview, Ajustes, paneles) no se entera.
    let app_changes = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = app_changes.clone();
    let _sub = cx.update(|cx| cx.observe(&main, move |_, _| counter.set(counter.get() + 1)));
    let (dock, status) = shell.read_with(cx, |shell, cx| shell.dock_renders(cx));
    let [scenes, sources, mixer, dests, controls] = shell.read_with(cx, |shell, cx| shell.dock_panel_renders(cx));
    main.update(cx, |m, cx| m.tick(cx));
    draw(cx);
    assert_eq!(shell.read_with(cx, |shell, cx| shell.dock_renders(cx)), (dock + 1, status + 1), "panel y barra de estado");
    assert_eq!(
        shell.read_with(cx, |shell, cx| shell.dock_panel_renders(cx)),
        [scenes, sources, mixer, dests + 1, controls + 1],
        "del panel, sólo destinos y controles",
    );
    assert_eq!(app_changes.get(), 0, "sin avisar a toda la ventana");
    main.update(cx, |m, _| {
        m.engine.stop_stream();
        m.engine.shutdown();
    });
}

/// Arrastrar una fuente en el preview sólo repinta el preview hasta soltarla;
/// entonces se repinta el resto (deshacer, panel de fuentes…).
#[gpui_kit::test]
fn dragging_in_the_preview_only_rebuilds_the_preview(cx: &mut TestAppContext) {
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let draw = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            let _ = window.draw(cx);
        })
        .unwrap()
    };
    let id = main.update(cx, |m, cx| {
        let id = m.add_source("Color".into(), SourceKind::Color { rgb: 0x112233 }, cx);
        m.fit_to_canvas(id, cx);
        m.test_drag_step(Some((960., 540.)), true, cx);
        id
    });
    draw(cx);
    let renders = |cx: &mut TestAppContext| {
        shell.read_with(cx, |shell, cx| (shell.dock_renders(cx), shell.preview_renders(cx)))
    };
    let (dock, mut preview) = renders(cx);
    for step in 1..=3 {
        main.update(cx, |m, cx| m.test_drag_step(Some((960. + step as f32 * 10., 540.)), false, cx));
        draw(cx);
        let (now, previewed) = renders(cx);
        assert_eq!(now, dock, "paso {step}: ni el panel ni la barra de estado");
        assert!(previewed > preview, "paso {step}: el preview sí");
        preview = previewed;
    }
    main.update(cx, |m, cx| m.test_drag_step(None, false, cx));
    draw(cx);
    let (after, _) = renders(cx);
    assert_eq!(after.0, dock.0 + 1, "al soltar se repinta el panel");
    main.update(cx, |m, _| {
        assert_eq!(m.source(id).unwrap().x, 30.);
        m.engine.shutdown();
    });
}

/// La capa de diálogos se reconstruye con cada frame de la ventana: el cuerpo
/// de Ajustes va cacheado y no se rehace con los frames del preview.
#[gpui_kit::test]
fn settings_body_is_not_rebuilt_by_preview_frames(cx: &mut TestAppContext) {
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let draw = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            let _ = window.draw(cx);
        })
        .unwrap()
    };
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| settings::open_tab(m, 1, window, cx)))
        .unwrap();
    draw(cx);
    draw(cx);
    let start = settings::renders();
    assert!(start > 0, "se pinta al abrir");
    for _ in 0..3 {
        shell.update(cx, |s, cx| s.notify_preview(cx));
        draw(cx);
    }
    assert_eq!(settings::renders(), start, "los frames del preview no lo reconstruyen");
    main.update(cx, |_, cx| cx.notify());
    draw(cx);
    assert_eq!(settings::renders(), start + 1, "un cambio de la app sí");
    main.update(cx, |m, _| m.engine.shutdown());
}

/// En Linux, «Elegir otra ventana…» da a la fuente un id nuevo: la captura se
/// abre de nuevo sin permiso guardado y el sistema vuelve a preguntar qué ventana
/// compartir. El nombre que le puso el usuario no cambia.
#[cfg(not(target_os = "macos"))]
#[gpui_kit::test]
fn a_window_source_can_pick_another_window(cx: &mut TestAppContext) {
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let kind = SourceKind::Window { window_id: 7, title: String::new() };
    let id = main.update(cx, |m, cx| m.add_source("Mi juego".into(), kind, cx));
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| dialogs::edit_source(m, id, window, cx))).unwrap();
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let button = vcx.debug_bounds("window-choose").expect("botón para elegir otra ventana");
    vcx.simulate_click(button.center(), gpui_kit::Modifiers::none());
    vcx.run_until_parked();
    let source = main.read_with(&vcx, |m, _| m.source(id).expect("la fuente sigue"));
    let SourceKind::Window { window_id, .. } = source.kind else { panic!("sigue siendo una ventana") };
    assert_ne!(window_id, 7, "id nuevo: el sistema vuelve a preguntar");
    assert_eq!(source.name, "Mi juego");
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

/// El editor de una fuente y el panel de GPU tienen alto variable: van medidos
/// y cacheados, así que los frames del preview no los rehacen; un cambio de la
/// app, sí. El hueco que reservan es el alto natural de su contenido.
#[gpui_kit::test]
fn variable_height_dialogs_are_not_rebuilt_by_preview_frames(cx: &mut TestAppContext) {
    use super::measured;
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let id = main.update(cx, |m, cx| m.add_source("Texto".into(), SourceKind::Text { text: "Hola".into(), size: 48., rgb: 0xFFFFFF }, cx));
    let draw = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            let _ = window.draw(cx);
        })
        .unwrap()
    };
    let open_editor = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| dialogs::edit_source(m, id, window, cx))).unwrap()
    };
    let open_gpu = |cx: &mut TestAppContext| cx.update_window(handle, |_, window, cx| gpu::open(main.clone(), window, cx)).unwrap();
    for open in [&open_editor as &dyn Fn(&mut TestAppContext), &open_gpu] {
        open(cx);
        // El primer frame lo mide sin caché; el segundo lo reserva con su alto.
        draw(cx);
        draw(cx);
        let start = measured::renders();
        for _ in 0..5 {
            shell.update(cx, |s, cx| s.notify_preview(cx));
            draw(cx);
        }
        assert_eq!(measured::renders(), start, "los frames del preview no lo reconstruyen");
        main.update(cx, |_, cx| cx.notify());
        draw(cx);
        assert_eq!(measured::renders(), start + 1, "un cambio de la app sí");
        cx.update_window(handle, |_, window, cx| window.close_dialog(cx)).unwrap();
        draw(cx);
    }

    // Si el contenido crece (aparecen avisos), el hueco toma el alto nuevo.
    open_gpu(cx);
    draw(cx);
    draw(cx);
    let before = measured::last_height().unwrap();
    main.update(cx, |m, cx| {
        m.stats.gpu.low_power_mode = true;
        m.stats.gpu.renderer = crate::engine::gpu::Renderer::Failed;
        cx.notify();
    });
    draw(cx);
    let grown = measured::last_height().unwrap();
    assert!(grown > before, "{grown:?} > {before:?}");
    draw(cx);
    let start = measured::renders();
    shell.update(cx, |s, cx| s.notify_preview(cx));
    draw(cx);
    assert_eq!(measured::renders(), start, "con el alto nuevo vuelve a la caché");
    assert_eq!(measured::last_height(), Some(grown));
    main.update(cx, |m, _| m.engine.shutdown());
}

/// Un canal del mezclador por aplicación: con su fila, su vúmetro y su
/// volumen; sin repetir apps ni pasar del máximo.
#[gpui_kit::test]
fn apps_get_their_own_mixer_channels(cx: &mut TestAppContext) {
    use crate::config::MAX_APP_CHANNELS;
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    main.update(cx, |m, cx| {
        m.add_app_audio("firefox".into(), "Firefox".into(), cx);
        m.add_app_audio("firefox".into(), "Firefox".into(), cx);
    });
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let (id, sliders) = main.read_with(cx, |m, _| (m.config.audio.apps[0].id, m.app_sliders.len()));
    assert_eq!(main.read_with(cx, |m, _| m.config.audio.apps.len()), 1, "la misma app una sola vez");
    assert_eq!(sliders, 1);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("mixer-app-0").is_some(), "fila del canal");
    let slots = shell.read_with(&mut vcx, |shell, _| shell.meter_slots());
    assert!(slots[6].is_some() && slots[7].is_some(), "vúmetro L/R del canal");
    // Silenciar y quitar.
    main.update(&mut vcx, |m, cx| m.toggle_app_muted(id, cx));
    assert!(main.read_with(&mut vcx, |m, _| m.config.audio.apps[0].muted));
    for (ix, app) in ["chrome", "spotify", "discord", "obs"].into_iter().enumerate() {
        main.update(&mut vcx, |m, cx| m.add_app_audio(app.into(), format!("App {ix}"), cx));
    }
    assert_eq!(main.read_with(&mut vcx, |m, _| m.config.audio.apps.len()), MAX_APP_CHANNELS, "como mucho {MAX_APP_CHANNELS}");
    main.update(&mut vcx, |m, cx| m.remove_app_audio(id, cx));
    let (apps, sliders) = main.read_with(&mut vcx, |m, _| (m.config.audio.apps.clone(), m.app_sliders.len()));
    assert_eq!(apps.len(), MAX_APP_CHANNELS - 1);
    assert!(apps.iter().all(|a| a.id != id));
    assert_eq!(sliders, MAX_APP_CHANNELS - 1, "un deslizador por canal");
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn route_buttons_change_config(cx: &mut TestAppContext) {
    use super::main_view::{Output, RouteChannel};
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    main.update(cx, |m, cx| m.add_app_audio("spotify".into(), "Spotify".into(), cx));
    let id = main.read_with(cx, |m, _| m.config.audio.apps[0].id);
    main.update(cx, |m, cx| m.toggle_route(RouteChannel::App(id), Output::Record, cx));
    let routes = main.read_with(cx, |m, _| m.config.audio.apps[0].routes);
    assert_eq!((routes.stream, routes.record), (true, false), "la música sigue en el directo pero no se graba");
    main.update(cx, |m, cx| m.toggle_route(RouteChannel::App(id), Output::Record, cx));
    assert!(main.read_with(cx, |m, _| m.config.audio.apps[0].routes.record));
    main.update(cx, |m, cx| {
        m.toggle_route(RouteChannel::Mic, Output::Stream, cx);
        m.toggle_route(RouteChannel::System, Output::Record, cx);
    });
    let audio = main.read_with(cx, |m, _| m.config.audio.clone());
    assert!(!audio.mic_routes.stream && audio.mic_routes.record);
    assert!(audio.system_routes.stream && !audio.system_routes.record);
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("mixer-route-mic-record").is_some(), "botón de grabación del micrófono");
    assert!(vcx.debug_bounds("mixer-route-app-0-stream").is_some(), "botón de directo de la app");
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn mixer_switches_to_vertical_columns(cx: &mut TestAppContext) {
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    main.update(cx, |m, cx| m.add_app_audio("spotify".into(), "Spotify".into(), cx));
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("mixer-columns").is_none(), "empieza en filas");
    assert!(vcx.debug_bounds("stream-loudness").is_some(), "el máster dice cuánto se oye (filas)");
    let toggle = vcx.debug_bounds("mixer-layout").expect("botón de diseño del mezclador");
    vcx.simulate_click(toggle.center(), gpui_kit::Modifiers::default());
    vcx.update(|window, cx| frame(window, cx));
    assert!(main.read_with(&vcx, |m, _| m.config.ui.mixer_vertical), "se recuerda");
    let columns = vcx.debug_bounds("mixer-columns").expect("columnas");
    assert!(vcx.debug_bounds("stream-loudness").is_some(), "y en columnas");
    let mic = vcx.debug_bounds("mixer-route-mic-record").expect("rutas del micro");
    let app = vcx.debug_bounds("mixer-route-app-0-record").expect("rutas de la app");
    assert!(app.origin.x > mic.origin.x, "los canales van uno al lado del otro");
    assert!(columns.size.height > columns.size.width / 4., "columnas altas");
    // Los botones siguen funcionando en columnas.
    vcx.simulate_click(app.center(), gpui_kit::Modifiers::default());
    assert!(!main.read_with(&vcx, |m, _| m.config.audio.apps[0].routes.record));
    let toggle = vcx.debug_bounds("mixer-layout").unwrap();
    vcx.simulate_click(toggle.center(), gpui_kit::Modifiers::default());
    vcx.update(|window, cx| frame(window, cx));
    assert!(vcx.debug_bounds("mixer-columns").is_none(), "vuelve a filas");
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn record_meter_only_when_mixes_differ(cx: &mut TestAppContext) {
    use super::main_view::{Output, RouteChannel};
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("mixer-record").is_none(), "si la grabación suena como el directo, nada nuevo");
    main.update(&mut vcx, |m, cx| {
        m.add_app_audio("spotify".into(), "Spotify".into(), cx);
        let id = m.config.audio.apps[0].id;
        m.toggle_route(RouteChannel::App(id), Output::Record, cx);
    });
    vcx.update(|window, cx| frame(window, cx));
    assert!(vcx.debug_bounds("mixer-record").is_some(), "vúmetro de lo que se graba");
    let slots = shell.read_with(&mut vcx, |shell, _| shell.meter_slots());
    assert!(slots[super::meters::RECORD_SLOT].is_some() && slots[super::meters::RECORD_SLOT + 1].is_some());
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

/// El nivel de los vúmetros se pinta encima de sus pistas: el panel anota dónde
/// quedan (micro, sistema y máster; L y R) y siguen ahí aunque el panel se
/// reutilice de la caché.
#[gpui_kit::test]
fn meter_levels_are_painted_over_their_tracks(cx: &mut TestAppContext) {
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let slots = shell.read_with(cx, |shell, _| shell.meter_slots());
    // Micro, sistema y máster; sin canales de app, sus barras quedan sin anotar.
    let tracks: Vec<_> = slots[..6].iter().map(|slot| slot.expect("cada barra anota su posición").0).collect();
    assert!(slots[6..].iter().all(Option::is_none));
    for track in &tracks {
        assert_eq!(f32::from(track.size.height), 4., "{track:?}");
        assert!(f32::from(track.size.width) > 100., "{track:?}");
    }
    // L y R de cada canal, una debajo de otra; los canales, de arriba abajo.
    for pair in tracks.chunks(2) {
        assert_eq!(pair[0].origin.x, pair[1].origin.x);
        assert_eq!(f32::from(pair[1].origin.y - pair[0].origin.y), 7.);
    }
    assert!(tracks[2].origin.y > tracks[1].origin.y && tracks[4].origin.y > tracks[3].origin.y);
    // Con nivel, el panel no se reconstruye y las posiciones no cambian.
    let meters = shell.read_with(cx, |shell, _| shell.dock_meters());
    let before = shell.read_with(cx, |shell, cx| shell.dock_renders(cx));
    meters.update(cx, |m, cx| {
        m.db[..6].copy_from_slice(&[-6., -3., -30., -12., 0., -60.]);
        cx.notify();
    });
    cx.update_window(handle, |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();
    assert_eq!(shell.read_with(cx, |shell, cx| shell.dock_renders(cx)), before);
    assert_eq!(shell.read_with(cx, |shell, _| shell.meter_slots()), slots);
    main.update(cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn renders_main_window_and_every_settings_tab(cx: &mut TestAppContext) {
    let mut config = test_config();
    config.vertical.enabled = true;
    config.add_vertical_destination(Platform::YouTube);
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    main.update(cx, |m, cx| m.set_editing(Canvas::Vertical, cx));
    for tab in 0..6 {
        cx.update_window(handle, |_, window, cx| {
            main.update(cx, |m, cx| settings::open_tab(m, tab, window, cx));
            frame(window, cx);
            assert!(window.has_active_dialog(cx), "ajustes, pestaña {tab}");
            window.close_dialog(cx);
        })
        .unwrap();
    }
    // Cada destino desplegado (cuenta, campos y opciones de su plataforma).
    let ids: Vec<u64> = main.read_with(cx, |m, _| m.config.destinations.iter().map(|d| d.id).collect());
    for id in ids {
        cx.update_window(handle, |_, window, cx| {
            main.update(cx, |m, cx| settings::open_destination(m, id, window, cx));
            frame(window, cx);
            assert!(window.has_active_dialog(cx), "ajustes, destino {id}");
            window.close_dialog(cx);
        })
        .unwrap();
    }
    // Novedades de todas las versiones a la vez (la lista más larga), por apartados.
    cx.update_window(handle, |_, window, cx| {
        super::whats_new::open(Some("0.0.0"), window, cx);
        frame(window, cx);
        assert!(window.has_active_dialog(cx), "novedades");
        window.close_dialog(cx);
    })
    .unwrap();
    main.update(cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn source_editing_flow(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    // Añadir texto abre el editor de propiedades.
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| dialogs::add_source(m, dialogs::NewSource::Text, window, cx));
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        frame(window, cx);
        assert!(window.has_active_dialog(cx));
        window.close_dialog(cx);
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| dialogs::add_source(m, dialogs::NewSource::Color, window, cx));
        window.close_all_dialogs(cx);
        main.update(cx, |m, cx| dialogs::rename_scene(m, window, cx));
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        frame(window, cx);
        assert!(window.has_active_dialog(cx));
        window.close_dialog(cx);
    })
    .unwrap();

    main.update(cx, |m, cx| {
        let sources = &m.config.active_scene().sources;
        assert_eq!(sources.len(), 2);
        assert!(matches!(sources[0].kind, SourceKind::Text { .. }));
        let color_id = sources[1].id;
        assert_eq!(m.selected, Some(color_id), "la fuente nueva queda seleccionada");

        // La fuente de color ocupa todo el lienzo: arrastrarla 100 px la mueve.
        m.test_drag((960., 540.), (1060., 640.), false, cx);
        let s = m.source(color_id).unwrap();
        assert_eq!((s.x, s.y), (100., 100.));

        // Cerca del borde se imanta a 0.
        m.test_drag((960., 540.), (865., 445.), false, cx);
        let s = m.source(color_id).unwrap();
        assert_eq!((s.x, s.y), (0., 0.));

        // Redimensionar desde la esquina inferior derecha mantiene la proporción 16:9.
        m.test_drag((1920., 1080.), (960., 800.), false, cx);
        let s = m.source(color_id).unwrap();
        assert_eq!((s.x, s.y, s.w, s.h), (0., 0., 960., 540.));

        // Bloqueada no se mueve.
        m.source_mut(color_id).unwrap().locked = true;
        m.test_drag((100., 100.), (300., 300.), false, cx);
        assert_eq!(m.source(color_id).unwrap().x, 0.);
        m.source_mut(color_id).unwrap().locked = false;

        m.fit_to_canvas(color_id, cx);
        let s = m.source(color_id).unwrap();
        assert_eq!((s.x, s.y, s.w, s.h), (0., 0., 1920., 1080.));
    });
}

#[gpui_kit::test]
fn stream_requires_a_configured_destination(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| {
            assert!(m.config.destinations.iter().any(|d| d.platform == Platform::Kick));
            m.toggle_stream(window, cx);
            assert!(!m.engine.is_streaming(), "sin destinos no debe emitir");
        });
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        frame(window, cx);
        let _ = window;
    })
    .unwrap();
    main.update(cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn side_handles_resize_one_axis_of_color_sources(cx: &mut TestAppContext) {
    let (_handle, main) = open(cx);
    main.update(cx, |m, cx| {
        let id = m.add_source("Color".into(), SourceKind::Color { rgb: 0xFF0000 }, cx);
        // Lateral derecho: sólo cambia el ancho.
        m.test_drag((1920., 540.), (1500., 700.), false, cx);
        assert_eq!(m.source(id).unwrap().rect(), (0., 0., 1500., 1080.));
        // Lateral superior: baja el borde de arriba sin tocar el de abajo.
        m.test_drag((750., 0.), (750., 100.), false, cx);
        assert_eq!(m.source(id).unwrap().rect(), (0., 100., 1500., 980.));
        // Un color sólido no se recorta.
        m.set_crop(id, Crop { left: 10., ..Crop::default() }, cx);
        assert!(m.source(id).unwrap().crop.is_empty());
    });
}

#[core::prelude::v1::test]
fn dragging_crop_handles() {
    let native = (1920., 1080.);
    // Pantalla a media escala en (100, 100): arrastrar el lateral izquierdo 50 px
    // recorta 100 px de la imagen original y deja el resto donde estaba.
    let rect = (100., 100., 960., 540.);
    let (moved, crop) = drag_crop(LEFT, (50., 0.), native, rect, Crop::default());
    assert_eq!(crop, Crop { left: 100., ..Crop::default() });
    assert_eq!(moved, (150., 100., 910., 540.));

    // Esquina inferior derecha con ⌥: recorta los dos lados a la vez.
    let (moved, crop) = drag_crop(RIGHT | BOTTOM, (-80., -40.), native, rect, Crop::default());
    assert_eq!(crop, Crop { right: 160., bottom: 80., ..Crop::default() });
    assert_eq!(moved, (100., 100., 880., 500.));

    // Volver hacia fuera deshace el recorte, pero nunca más allá de la imagen.
    let (moved, crop) = drag_crop(TOP, (0., -500.), native, (100., 150., 960., 490.), Crop { top: 100., ..Crop::default() });
    assert!(crop.is_empty());
    assert_eq!(moved, (100., 100., 960., 540.));

    // El borde arrastrado choca contra el opuesto y siempre queda algo visible.
    let start = Crop { right: 900., ..Crop::default() };
    let (_, crop) = drag_crop(LEFT, (5000., 0.), native, (0., 0., 1020., 1080.), start);
    assert_eq!(crop.left, 1920. - 900. - MIN_VISIBLE);
    assert_eq!(crop.right, 900.);
}

mod countdown {
    use super::{dialogs, frame, open};
    use crate::config::{CountdownState, SourceKind};
    use crate::engine::compositor::countdown_size;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};

    #[gpui_kit::test]
    fn add_control_and_restyle_a_countdown(cx: &mut TestAppContext) {
        let (handle, main) = open(cx);
        // Añadirla abre el editor; se pinta un frame completo con el diálogo.
        cx.update_window(handle, |_, window, cx| {
            main.update(cx, |m, cx| dialogs::add_source(m, dialogs::NewSource::Countdown, window, cx));
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            frame(window, cx);
            assert!(window.has_active_dialog(cx));
            window.close_dialog(cx);
        })
        .unwrap();

        let id = main.update(cx, |m, cx| {
            let source = m.config.active_scene().sources.last().unwrap().clone();
            let SourceKind::Countdown(c) = &source.kind else { panic!("no es una cuenta atrás") };
            assert_eq!(c.state, CountdownState::Stopped);
            // La caja mide lo mismo que el texto rasterizado y queda centrada.
            let (w, h) = countdown_size(c).unwrap();
            assert_eq!((source.w, source.h), (w, h));
            assert_eq!(source.x, ((1920. - w) / 2.).round());
            assert_eq!(source.y, ((1080. - h) / 2.).round());

            m.countdown_toggle(source.id, cx);
            let running = |m: &crate::ui::main_view::MainView| match &m.source(source.id).unwrap().kind {
                SourceKind::Countdown(c) => c.state,
                _ => unreachable!(),
            };
            assert!(matches!(running(m), CountdownState::Running { .. }));
            m.countdown_toggle(source.id, cx);
            assert!(matches!(running(m), CountdownState::Paused { .. }));
            m.countdown_reset(source.id, cx);
            assert_eq!(running(m), CountdownState::Stopped);
            m.countdown_toggle(source.id, cx);
            source.id
        });

        // Editor abierto con la cuenta atrás en marcha (rama «En marcha» del render).
        cx.update_window(handle, |_, window, cx| {
            main.update(cx, |m, cx| dialogs::edit_source(m, id, window, cx));
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            frame(window, cx);
            window.close_dialog(cx);
        })
        .unwrap();

        main.update(cx, |m, cx| {
            m.edit_countdown(id, crate::config::Countdown::reset, cx);
            let before = m.source(id).unwrap().rect();
            // Sólo el color: la caja no cambia.
            assert!(!m.edit_countdown(id, |c| c.style.rgb = 0xFF0000, cx));
            assert_eq!(m.source(id).unwrap().rect(), before);
            // Letra al doble: la caja crece alrededor de su centro.
            assert!(m.edit_countdown(id, |c| c.style.size *= 2., cx));
            let after = m.source(id).unwrap().rect();
            assert!(after.2 > before.2 * 1.6 && after.3 > before.3 * 1.6, "{before:?} → {after:?}");
            let center = |r: (f32, f32, f32, f32)| (r.0 + r.2 / 2., r.1 + r.3 / 2.);
            let (a, b) = (center(before), center(after));
            assert!((a.0 - b.0).abs() <= 1. && (a.1 - b.1).abs() <= 1.);
            // Una caja escalada a mano conserva su escala al cambiar el texto.
            let source = m.source_mut(id).unwrap();
            (source.w, source.h) = (after.2 / 2., after.3 / 2.);
            assert!(m.edit_countdown(id, |c| c.style.prefix = "Empezamos en".into(), cx));
            let SourceKind::Countdown(c) = &m.source(id).unwrap().kind else { unreachable!() };
            let (w, _) = countdown_size(c).unwrap();
            let scaled = m.source(id).unwrap().w;
            assert!((scaled - w / 2.).abs() <= 1., "{scaled} ≈ {}", w / 2.);
        });
        main.update(cx, |m, _| m.engine.shutdown());
    }

    #[gpui_kit::test]
    fn countdown_starts_and_resets_when_shown(cx: &mut TestAppContext) {
        let (_, main) = open(cx);
        main.update(cx, |m, cx| {
            let countdown = crate::config::Countdown { duration_secs: 60, ..Default::default() };
            let id = m.add_source("Cuenta".into(), SourceKind::Countdown(countdown), cx);
            let state = |m: &crate::ui::main_view::MainView| match &m.source(id).unwrap().kind {
                SourceKind::Countdown(c) => c.state,
                _ => unreachable!(),
            };
            let set_visible = |m: &mut crate::ui::main_view::MainView, cx: &mut _, on| {
                m.source_mut(id).unwrap().visible = on;
                m.scene_changed(cx);
            };
            let paused = CountdownState::Paused { remaining_ms: 5_000 };
            let pause = |m: &mut crate::ui::main_view::MainView, cx: &mut _| {
                m.edit_countdown(id, |c| c.state = paused, cx);
            };
            assert_eq!(state(m), CountdownState::Stopped, "crearla no es mostrarla");

            // Ocultar y mostrar: vuelve a empezar desde la duración completa.
            pause(m, cx);
            set_visible(m, cx, false);
            assert_eq!(state(m), paused, "ocultarla no la toca");
            set_visible(m, cx, true);
            let CountdownState::Running { ends_at_ms } = state(m) else { panic!("debería estar en marcha") };
            assert!(ends_at_ms >= crate::config::now_ms() + 55_000);

            // Cambiar a otra escena y volver también cuenta como mostrarla.
            pause(m, cx);
            let home = m.config.active_scene;
            m.add_scene(cx);
            assert_eq!(m.source(id), None);
            m.config.active_scene = home;
            m.scene_changed(cx);
            assert!(matches!(state(m), CountdownState::Running { .. }));

            // Sólo reiniciar: queda parada con la duración completa.
            m.edit_countdown(id, |c| c.auto_start = false, cx);
            pause(m, cx);
            set_visible(m, cx, false);
            set_visible(m, cx, true);
            assert_eq!(state(m), CountdownState::Stopped);

            // Ninguna de las dos: se queda como estaba.
            m.edit_countdown(id, |c| c.auto_reset = false, cx);
            pause(m, cx);
            set_visible(m, cx, false);
            set_visible(m, cx, true);
            assert_eq!(state(m), paused);
        });
        main.update(cx, |m, _| m.engine.shutdown());
    }
}

/// Las columnas cacheadas se maquetan como raíz: deben ocupar su columna (ni
/// más ni menos) y la barra de estado todo el ancho de la ventana.
#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
fn cached_dock_panels_fill_their_columns(cx: &mut TestAppContext) {
    let (handle, shell) = open_shell(cx, test_config());
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let columns = shell.read_with(cx, |shell, cx| shell.dock_columns(cx));
    let sizes: Vec<f32> = columns.read_with(cx, |c, _| c.sizes().iter().map(|w| f32::from(*w)).collect());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let width = |cx: &mut gpui_kit::VisualTestContext, selector: &'static str| {
        f32::from(cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector}")).size.width)
    };
    // Cada panel ocupa su columna menos 4 + 4 px de separación y el borde de
    // 1 px a cada lado de su tarjeta.
    for (ix, title) in ["Escenas", "Fuentes", "Mezclador de audio", "Destinos", "Controles"].into_iter().enumerate() {
        let selector: &'static str = Box::leak(format!("panel-{title}").into_boxed_str());
        assert_eq!(width(&mut cx, selector), sizes[ix] - 10., "{title}: {sizes:?}");
    }
    // Controles: además, 12 + 12 de margen.
    assert_eq!(width(&mut cx, "toggle-stream"), sizes[4] - 34., "{sizes:?}");
    assert!(width(&mut cx, "mixer-mic-device") <= sizes[2] - 32., "{sizes:?}");
    let window_width = cx.update(|window, _| f32::from(window.viewport_size().width));
    assert_eq!(width(&mut cx, "status-bar"), window_width);
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

/// El indicador de GPU abre su panel; los avisos se pintan y sus botones
/// arreglan lo que dicen.
#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
fn gpu_panel_explains_and_fixes(cx: &mut TestAppContext) {
    use crate::config::{Canvas, EncoderKind};
    use crate::engine::gpu::{EncoderStatus, Fix, Renderer};
    let (handle, main) = open(cx);
    main.update(cx, |m, _| {
        m.config.output.encoder = EncoderKind::H264Software;
        m.stats.gpu.renderer = Renderer::Failed;
        m.stats.gpu.utilization = Some(97.);
        m.stats.gpu.utilization_avg = Some(97.);
        m.stats.gpu.low_power_mode = true;
        m.stats.encoders =
            vec![EncoderStatus { canvas: Canvas::Main, kind: EncoderKind::H264Software, hardware: Some(false), detail: None }];
    });
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let bounds = vcx.debug_bounds("gpu-status").expect("indicador de GPU en la barra de estado");
    vcx.simulate_click(bounds.center(), gpui_kit::Modifiers::none());
    cx.update_window(handle, |_, window, cx| {
        frame(window, cx);
        assert!(window.has_active_dialog(cx), "el clic abre el panel");
        gpu::apply(Fix::UseHardwareEncoder, &main, window, cx);
        frame(window, cx);
        gpu::apply(Fix::OpenVideoSettings, &main, window, cx);
        frame(window, cx);
        assert!(window.has_active_dialog(cx), "cierra el panel y abre Ajustes → Vídeo");
        window.close_all_dialogs(cx);
    })
    .unwrap();
    main.update(cx, |m, _| {
        assert_eq!(m.config.output.encoder, EncoderKind::H264Hardware);
        m.engine.shutdown();
    });
}

/// Los fps de la barra de estado son un botón con menú: cambian los del
/// lienzo, salvo mientras se graba, y el modo ahorro del preview.
#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
fn status_bar_fps_menu_changes_the_frame_rate(cx: &mut TestAppContext) {
    let mut config = test_config();
    config.output.record_dir = Config::path().parent().unwrap().to_string_lossy().into_owned();
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let bounds = vcx.debug_bounds("fps-status").expect("fps en la barra de estado");
    vcx.simulate_click(bounds.center(), gpui_kit::Modifiers::none());
    vcx.update(|window, cx| frame(window, cx));
    let path = main.update(&mut vcx, |m, cx| {
        assert_eq!(m.config.video.fps, 30);
        m.set_fps(60, cx);
        assert_eq!(m.config.video.fps, 60);
        let eco = m.config.video.eco_preview;
        m.toggle_eco_preview(cx);
        assert_eq!(m.config.video.eco_preview, !eco);
        assert!(m.config.hide_notifications, "activado por defecto");
        m.set_hide_notifications(false, cx);
        assert!(!m.config.hide_notifications);
        m.set_hide_notifications(true, cx);
        let path = m.engine.start_record(&m.config).unwrap();
        m.set_fps(24, cx);
        assert_eq!(m.config.video.fps, 60, "no cambia mientras se graba");
        path
    });
    vcx.update(|window, cx| frame(window, cx));
    main.update(&mut vcx, |m, _| {
        m.engine.stop_record();
        m.engine.shutdown();
    });
    std::fs::remove_file(path).ok();
}

/// Las cifras de la barra de estado tienen ancho reservado: al cambiar CPU,
/// memoria, GPU o fps, nada de lo que hay a su izquierda se mueve.
#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
fn status_bar_numbers_keep_their_width(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let mut layout = |cpu: f32, mem: f32, gpu: f32, fps: f32| {
        main.update(&mut vcx, |m, cx| {
            m.stats.cpu_percent = cpu;
            m.stats.mem_mb = mem;
            m.stats.gpu.utilization = Some(gpu);
            m.stats.render_fps = fps;
            cx.notify();
        });
        vcx.update(|window, cx| frame(window, cx));
        ["fps-status", "gpu-status"].map(|selector| vcx.debug_bounds(selector).expect(selector))
    };
    let narrow = layout(1.1, 9., 1., 1.);
    let wide = layout(188.8, 8888., 100., 60.);
    assert_eq!(narrow, wide);
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "usa el selector del botón")]
fn resync_button_realigns_a_running_broadcast_twice(cx: &mut TestAppContext) {
    use crate::config::Destination;
    use std::time::{Duration, Instant};

    let (port, received) = crate::engine::core::fake_server();
    let mut config = test_config();
    config.output.record_dir = Config::path().parent().unwrap().to_string_lossy().into_owned();
    let mut dest = Destination::new(Platform::Custom);
    dest.enabled = true;
    dest.key = "local".into();
    dest.server = format!("rtmp://127.0.0.1:{port}/live");
    config.destinations = vec![dest];
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    cx.update(|window, cx| frame(window, cx));
    assert!(cx.debug_bounds("resync-stream").is_none());
    let recording = main.update(&mut cx, |m, _| {
        let path = m.engine.start_record(&m.config).unwrap();
        m.engine.start_stream(&m.config).unwrap();
        path
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let next = || received.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
    let mut before = loop {
        let msg = next();
        if msg.type_id == 9 && msg.timestamp >= 100 { break msg.timestamp; }
    };
    main.update(&mut cx, |m, cx| { m.stats = m.engine.stats(); cx.notify(); });
    cx.update(|window, cx| frame(window, cx));
    for _ in 0..2 {
        let button = cx.debug_bounds("resync-stream").expect("control visible en directo");
        cx.simulate_click(button.center(), gpui_kit::Modifiers::default());
        let mut header = false;
        let mut key = None;
        loop {
            let msg = next();
            assert_ne!(msg.type_id, 0, "el clic conserva la conexión");
            if msg.type_id == 9 {
                if msg.payload[1] == 0 {
                    header = true;
                } else if header && key.is_none() {
                    assert_eq!(msg.payload[0] >> 4, 1, "la imagen se retoma en un keyframe");
                    assert!(msg.timestamp > before, "el reloj del directo sigue avanzando");
                    key = Some(msg.timestamp);
                }
            } else if msg.type_id == 8 && msg.payload[1] == 1 && let Some(ts) = key {
                assert!(msg.timestamp >= ts && msg.timestamp - ts < 150);
                before = msg.timestamp;
                break;
            }
        }
    }
    main.update(&mut cx, |m, cx| {
        assert!(m.engine.is_streaming());
        assert_eq!(m.engine.stop_record(), Some(recording));
        m.engine.stop_stream();
        assert!(!m.engine.resync_stream());
        m.stats = m.engine.stats();
        m.engine.shutdown();
        cx.notify();
    });
    cx.update(|window, cx| frame(window, cx));
    assert!(cx.debug_bounds("resync-stream").is_none());
}

/// Ajustes → Emisión con Twitch Enhanced Broadcasting activado, en pleno
/// directo y con Twitch emitiendo normal porque no estaba disponible.
#[gpui_kit::test]
fn renders_twitch_enhanced_settings(cx: &mut TestAppContext) {
    use crate::engine::enhanced::EnhancedState;
    let (handle, main) = open(cx);
    for state in [
        EnhancedState::Preparing,
        EnhancedState::Active { summary: "1080p H.264 · 720p H.264".into(), warning: Some("Aviso".into()) },
        EnhancedState::Fallback("GPU no soportada".into()),
    ] {
        main.update(cx, |m, _| {
            m.config.vertical.enabled = true;
            let twitch = m.config.destinations.iter_mut().find(|d| d.platform == Platform::Twitch).unwrap();
            twitch.enhanced = true;
            twitch.bandwidth_test = true;
            twitch.enabled = true;
            twitch.key = "live_x".into();
            m.stats.streaming = true;
            m.stats.enhanced = Some(state);
        });
        cx.update_window(handle, |_, window, cx| {
            main.update(cx, |m, cx| settings::open_tab(m, 0, window, cx));
            frame(window, cx);
            assert!(window.has_active_dialog(cx));
            window.close_dialog(cx);
            frame(window, cx);
        })
        .unwrap();
    }
    main.update(cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn twitch_client_is_set_from_settings(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| settings::open_tab(m, 0, window, cx));
        frame(window, cx);
    })
    .unwrap();
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let twitch = main.read_with(&cx, |m, _| m.config.destinations.iter().position(|d| d.platform == Platform::Twitch).unwrap());
    let row = cx.debug_bounds(format!("settings-dest-{twitch}").leak()).expect("fila de Twitch");
    cx.simulate_click(row.center(), gpui_kit::Modifiers::default());
    cx.update(|window, cx| frame(window, cx));
    // Sin Client ID no hay botón de conectar: primero hay que pegarlo.
    assert!(cx.debug_bounds("twitch-login").is_none());
    let input = cx.debug_bounds("twitch-client-id").expect("campo del Client ID de Twitch");
    cx.simulate_click(input.center(), gpui_kit::Modifiers::default());
    cx.simulate_input("abc123");
    main.read_with(&cx, |m, _| assert_eq!(m.config.twitch_client_id, "abc123"));
    cx.update(|window, cx| frame(window, cx));
    assert!(cx.debug_bounds("twitch-login").is_some(), "con el Client ID ya se puede conectar");
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn youtube_client_is_set_from_settings(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| settings::open_tab(m, 0, window, cx));
        frame(window, cx);
    })
    .unwrap();
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    // Los destinos empiezan plegados: el cliente OAuth está dentro del de YouTube.
    assert!(cx.debug_bounds("youtube-client-id").is_none());
    let youtube = main.read_with(&cx, |m, _| m.config.destinations.iter().position(|d| d.platform == Platform::YouTube).unwrap());
    let row = cx.debug_bounds(format!("settings-dest-{youtube}").leak()).expect("fila de YouTube");
    cx.simulate_click(row.center(), gpui_kit::Modifiers::default());
    cx.update(|window, cx| frame(window, cx));
    let input = cx.debug_bounds("youtube-client-id").expect("campo del Client ID");
    cx.simulate_click(input.center(), gpui_kit::Modifiers::default());
    cx.simulate_input("abc.apps");
    main.read_with(&cx, |m, _| assert_eq!(m.config.youtube_client.id, "abc.apps"));
    // Con el Client ID ya se puede conectar (y el formulario se vuelve a pintar).
    cx.update(|window, cx| frame(window, cx));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

/// Ajustes → General → Tamaño de la interfaz: el slider agranda toda la ventana
/// al soltarlo, y los clics del sistema caen donde se ven.
#[gpui_kit::test]
fn interface_size_zooms_the_whole_window(cx: &mut TestAppContext) {
    // Una ventana grande: en ella cabe el zoom máximo (ver `UiSettings::zoom_for`).
    const BIG: Option<(f32, f32)> = Some((1920., 1080.));
    let (handle, shell) = open_shell_sized(cx, test_config(), BIG);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let (viewport, scale) = cx.update_window(handle, |_, window, _| (window.viewport_size(), window.scale_factor())).unwrap();
    cx.update_window(handle, |_, window, cx| {
        assert_eq!(window.ui_zoom(), 1.0);
        main.update(cx, |m, cx| settings::open_tab(m, 5, window, cx));
        frame(window, cx);
    })
    .unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let slider = vcx.debug_bounds("settings-zoom").expect("slider del tamaño");
    // Al pulsar el extremo derecho todavía no cambia nada: se aplica al soltar.
    let end = gpui_kit::point(slider.right() - gpui_kit::px(1.), slider.center().y);
    vcx.simulate_mouse_down(end, gpui_kit::MouseButton::Left, gpui_kit::Modifiers::default());
    vcx.update(|window, _| assert_eq!(window.ui_zoom(), 1.0, "aún pulsado"));
    vcx.simulate_mouse_up(end, gpui_kit::MouseButton::Left, gpui_kit::Modifiers::default());
    let max = *crate::config::UiSettings::ZOOM_RANGE.end();
    vcx.update(|window, cx| {
        assert_eq!(window.ui_zoom(), max);
        assert_eq!(window.scale_factor(), scale * max);
        let size = window.viewport_size();
        assert!((f32::from(size.width) * max - f32::from(viewport.width)).abs() < 0.5, "{size:?} de {viewport:?}");
        assert!((f32::from(size.height) * max - f32::from(viewport.height)).abs() < 0.5);
        frame(window, cx);
    });
    main.read_with(&vcx, |m, _| assert_eq!(m.config.ui.zoom, max));
    // Un movimiento del ratón que llega del sistema, en puntos de la ventana,
    // queda en los de la interfaz agrandada.
    let at = gpui_kit::point(gpui_kit::px(300.), gpui_kit::px(150.));
    let event = gpui_kit::MouseMoveEvent { position: at, pressed_button: None, modifiers: gpui_kit::Modifiers::default() };
    vcx.simulate_event(event);
    let mouse = vcx.update(|window, _| window.mouse_position());
    assert!((f32::from(mouse.x) - 300. / max).abs() < 0.01 && (f32::from(mouse.y) - 150. / max).abs() < 0.01, "{mouse:?}");
    main.update(&mut vcx, |m, _| m.engine.shutdown());

    // Al abrir la app se aplica el guardado; uno fuera de rango se acota.
    for (saved, applied) in [(1.2, 1.2), (0.0, 1.0), (9.0, max)] {
        let mut config = test_config();
        config.ui.zoom = saved;
        let (handle, shell) = open_shell_sized(cx, config, BIG);
        cx.update_window(handle, |_, window, _| assert_eq!(window.ui_zoom(), applied, "guardado {saved}")).unwrap();
        shell.read_with(cx, |shell, _| shell.main().clone()).update(cx, |m, _| m.engine.shutdown());
    }
    // En la ventana mínima, el zoom grande guardado se reduce a lo que cabe; el
    // guardado no cambia.
    let mut config = test_config();
    config.ui.zoom = max;
    let (handle, shell) = open_shell_sized(cx, config, Some(crate::config::UiSettings::MIN_WINDOW));
    cx.update_window(handle, |_, window, _| assert_eq!(window.ui_zoom(), 1.0, "en la ventana mínima")).unwrap();
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    main.read_with(cx, |m, _| assert_eq!(m.config.ui.zoom, max));
    // Al agrandar la ventana vuelve el elegido, y al encogerla se reduce otra vez.
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    vcx.simulate_resize(gpui_kit::size(gpui_kit::px(1920.), gpui_kit::px(1080.)));
    vcx.run_until_parked();
    vcx.update(|window, _| assert_eq!(window.ui_zoom(), max, "ventana grande"));
    vcx.simulate_resize(gpui_kit::size(gpui_kit::px(1300.), gpui_kit::px(800.)));
    vcx.run_until_parked();
    vcx.update(|window, _| assert!((window.ui_zoom() - 1.25).abs() < 0.001, "{}", window.ui_zoom()));
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

/// En Ajustes → Emisión cada destino es una fila: al pulsarla se despliega, su
/// interruptor no la despliega y, sin clave, en vez de activarse se despliega.
#[gpui_kit::test]
fn settings_destination_rows_expand(cx: &mut TestAppContext) {
    let mut config = test_config();
    let kick = config.destinations.iter().position(|d| d.platform == Platform::Kick).unwrap();
    let twitch = config.destinations.iter().position(|d| d.platform == Platform::Twitch).unwrap();
    config.destinations[kick].key = "live_x".into();
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| settings::open_tab(m, 0, window, cx));
        frame(window, cx);
    })
    .unwrap();
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    // Ajustes va cacheado: un frame sin cambios no vuelve a anotar sus límites.
    let redraw = |cx: &mut gpui_kit::VisualTestContext| {
        main.update(cx, |_, cx| cx.notify());
        cx.update(|window, cx| frame(window, cx));
    };
    let click = |cx: &mut gpui_kit::VisualTestContext, selector: String| {
        redraw(cx);
        let bounds = cx.debug_bounds(selector.clone().leak()).unwrap_or_else(|| panic!("{selector}"));
        cx.simulate_click(bounds.center(), gpui_kit::Modifiers::default());
    };
    // Alto del destino: sólo la fila plegado; la fila y sus campos, desplegado.
    let height = |cx: &mut gpui_kit::VisualTestContext, ix: usize| {
        redraw(cx);
        cx.debug_bounds(format!("settings-dest-block-{ix}").leak()).unwrap_or_else(|| panic!("destino {ix}")).size.height
    };
    let collapsed = height(&mut cx, kick);
    assert_eq!(height(&mut cx, twitch), collapsed, "empiezan plegados");

    // El interruptor de un destino con clave lo activa sin desplegar nada.
    click(&mut cx, format!("settings-dest-on-{kick}"));
    main.read_with(&cx, |m, _| assert!(m.config.destinations[kick].enabled));
    assert_eq!(height(&mut cx, kick), collapsed, "Kick sigue plegado");

    // Sin clave, el interruptor no lo activa: despliega el destino para ponérsela.
    click(&mut cx, format!("settings-dest-on-{twitch}"));
    main.read_with(&cx, |m, _| assert!(!m.config.destinations[twitch].enabled));
    assert!(height(&mut cx, twitch) > collapsed * 3., "Twitch desplegado");

    // Pulsar la fila la pliega; pulsar otra despliega sólo esa.
    click(&mut cx, format!("settings-dest-{twitch}"));
    assert_eq!(height(&mut cx, twitch), collapsed, "Twitch plegado");
    click(&mut cx, format!("settings-dest-{kick}"));
    assert!(height(&mut cx, kick) > collapsed, "Kick desplegado");
    click(&mut cx, format!("settings-dest-{twitch}"));
    assert!(height(&mut cx, twitch) > collapsed, "Twitch desplegado otra vez");
    assert_eq!(height(&mut cx, kick), collapsed, "y Kick plegado");
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn chat_source_styles(cx: &mut TestAppContext) {
    use crate::config::{ChatBackground, ChatFeed};
    let (handle, main) = open(cx);
    let id = cx
        .update_window(handle, |_, window, cx| {
            main.update(cx, |m, cx| dialogs::add_source(m, dialogs::NewSource::ChatFeed, window, cx));
            frame(window, cx);
            main.read(cx).selected.expect("queda seleccionada")
        })
        .unwrap();
    let feed = |cx: &gpui_kit::VisualTestContext| {
        main.read_with(cx, |m, _| match &m.source(id).unwrap().kind {
            SourceKind::ChatFeed(feed) => feed.clone(),
            kind => panic!("{kind:?}"),
        })
    };
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert_eq!(feed(&cx), ChatFeed::default());
    let row = cx.debug_bounds("chat-presets").expect("estilos");
    for (name, preset) in ChatFeed::PRESETS.into_iter().rev() {
        let selector: &'static str = Box::leak(format!("chat-preset-{name}").into_boxed_str());
        let button = cx.debug_bounds(selector).expect(selector);
        assert!(button.right() <= row.right(), "{name} cabe en el diálogo");
        cx.simulate_click(button.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| frame(window, cx));
        // Los campos toman los valores del estilo: ninguno lo deshace al aplicarse.
        assert_eq!(feed(&cx), ChatFeed::default().with_preset(preset), "{name}");
    }
    assert_eq!(feed(&cx).background, ChatBackground::Bubbles);
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

fn local_stream_config(port: u16, record_with_stream: bool) -> Config {
    use crate::config::Destination;
    let mut config = test_config();
    config.output.record_dir = Config::path().parent().unwrap().to_string_lossy().into_owned();
    config.output.record_with_stream = record_with_stream;
    let mut dest = Destination::new(Platform::Custom);
    dest.enabled = true;
    dest.key = "local".into();
    dest.server = format!("rtmp://127.0.0.1:{port}/live");
    config.destinations = vec![dest];
    config
}

/// (emitiendo, grabando)
fn live_state(main: &Entity<MainView>, cx: &mut TestAppContext) -> (bool, bool) {
    main.read_with(cx, |m, _| (m.engine.is_streaming(), m.engine.is_recording()))
}

#[gpui_kit::test]
fn stream_starts_and_stops_its_recording(cx: &mut TestAppContext) {
    let (port, _received) = crate::engine::core::fake_server();
    let (handle, shell) = open_shell(cx, local_stream_config(port, true));
    let main = shell.read_with(cx, |s, _| s.main().clone());
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| m.start_stream(window, cx))).unwrap();
    assert_eq!(live_state(&main, cx), (true, true), "el directo arranca su grabación");
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| m.toggle_stream(window, cx))).unwrap();
    assert_eq!(live_state(&main, cx), (false, false), "y la guarda al terminar");
    main.update(cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn manual_recording_survives_stream_end(cx: &mut TestAppContext) {
    let (port, _received) = crate::engine::core::fake_server();
    let (handle, shell) = open_shell(cx, local_stream_config(port, true));
    let main = shell.read_with(cx, |s, _| s.main().clone());
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| {
            m.toggle_record(window, cx);
            m.start_stream(window, cx);
        })
    })
    .unwrap();
    assert_eq!(live_state(&main, cx), (true, true));
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| m.toggle_stream(window, cx))).unwrap();
    assert_eq!(live_state(&main, cx), (false, true), "la grabación empezada a mano sigue");
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| m.toggle_record(window, cx))).unwrap();
    main.update(cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn no_auto_record_without_setting(cx: &mut TestAppContext) {
    let (port, _received) = crate::engine::core::fake_server();
    let (handle, shell) = open_shell(cx, local_stream_config(port, false));
    let main = shell.read_with(cx, |s, _| s.main().clone());
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| m.start_stream(window, cx))).unwrap();
    assert_eq!(live_state(&main, cx), (true, false));
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| m.toggle_stream(window, cx))).unwrap();
    main.update(cx, |m, _| m.engine.shutdown());
}

/// Espera (de verdad, el motor va en sus hilos) a que el clip de `canvas` esté listo.
fn wait_clip_ready(main: &Entity<MainView>, canvas: usize, cx: &mut TestAppContext) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if main.read_with(cx, |m, _| m.engine.stats().clips[canvas] == crate::engine::ClipState::Ready) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

fn start_live(handle: AnyWindowHandle, main: &Entity<MainView>, cx: &mut TestAppContext) {
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| m.start_stream(window, cx))).unwrap();
}

/// Refresca las estadísticas (como el temporizador de la app) y pinta.
fn refresh(handle: AnyWindowHandle, main: &Entity<MainView>, cx: &mut TestAppContext) {
    main.update(cx, |m, cx| {
        m.stats = m.engine.stats();
        cx.notify();
    });
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
}

#[gpui_kit::test]
fn clip_buttons_only_while_live(cx: &mut TestAppContext) {
    let (port, _received) = crate::engine::core::fake_server();
    let (handle, shell) = open_shell(cx, local_stream_config(port, false));
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("save-clip").is_none(), "sin directo no hay botón de clip");
    start_live(handle, &main, cx);
    assert!(wait_clip_ready(&main, 0, cx));
    refresh(handle, &main, cx);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("save-clip").is_some(), "en directo, «Clip»");
    main.update(cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn short_button_hidden_without_vertical(cx: &mut TestAppContext) {
    let (port, _received) = crate::engine::core::fake_server();
    let (handle, shell) = open_shell(cx, local_stream_config(port, false));
    let main = shell.read_with(cx, |s, _| s.main().clone());
    start_live(handle, &main, cx);
    assert!(wait_clip_ready(&main, 0, cx));
    refresh(handle, &main, cx);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("save-clip").is_some());
    assert!(vcx.debug_bounds("save-short").is_none(), "sin lienzo vertical no hay shorts");
    main.update(cx, |m, _| m.engine.shutdown());
}

/// Espera a que aparezca en `dir` un MP4 cuyo nombre cumpla `name`.
fn wait_clip_file(dir: &std::path::Path, cx: &mut TestAppContext, name: impl Fn(&str) -> bool) -> Option<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        let found = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| name(n));
        if found.is_some() {
            return found;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    None
}

#[gpui_kit::test]
fn save_short_writes_file_named_after_stream_title(cx: &mut TestAppContext) {
    use crate::engine::clip::ClipKind;
    let (port, _received) = crate::engine::core::fake_server();
    let files = tempfile::tempdir().unwrap();
    let mut config = local_stream_config(port, false);
    config.output.record_dir = files.path().to_string_lossy().into_owned();
    config.vertical.enabled = true;
    config.vertical.width = 360;
    config.vertical.height = 640;
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let twitch = main.read_with(cx, |m, _| m.twitch.clone());
    twitch.update(cx, |t, cx| {
        t.fake_session(cx);
        t.channel = Some(crate::twitch::api::ChannelInfo { title: "Jugando Elden Ring".into(), ..Default::default() });
    });
    start_live(handle, &main, cx);
    // El búfer vertical no corre hasta pulsar «Short» la primera vez.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !main.read_with(cx, |m, _| m.engine.shorts_on_demand()) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(main.read_with(cx, |m, _| m.engine.shorts_on_demand()), "sin pedirlo, el short espera");
    main.update(cx, |m, cx| m.save_clip(ClipKind::Short, cx));
    assert!(wait_clip_ready(&main, 1, cx));
    refresh(handle, &main, cx);
    assert!(gpui_kit::VisualTestContext::from_window(handle, cx).debug_bounds("save-short").is_some());
    main.update(cx, |m, cx| m.save_clip(ClipKind::Short, cx));
    let file = wait_clip_file(files.path(), cx, |n| n.ends_with(".mp4"));
    main.update(cx, |m, _| m.engine.shutdown());
    let file = file.expect("se guarda el short");
    assert!(file.starts_with("Jugando Elden Ring – short "), "{file}");
}

#[gpui_kit::test]
fn mouse_action_saves_a_clip(cx: &mut TestAppContext) {
    use crate::config::MouseAction;
    let (port, _received) = crate::engine::core::fake_server();
    let files = tempfile::tempdir().unwrap();
    let mut config = local_stream_config(port, false);
    config.output.record_dir = files.path().to_string_lossy().into_owned();
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    start_live(handle, &main, cx);
    assert!(wait_clip_ready(&main, 0, cx));
    main.update(cx, |m, cx| m.run_mouse_action(MouseAction::SaveClip, cx));
    let file = wait_clip_file(files.path(), cx, |n| n.ends_with(".mp4"));
    main.update(cx, |m, _| m.engine.shutdown());
    let file = file.expect("el botón del ratón guarda un clip");
    assert!(file.starts_with("Clip "), "sin Twitch, nombre con la fecha: {file}");
}

#[gpui_kit::test]
fn clip_shortcut_says_why_it_cannot_save(cx: &mut TestAppContext) {
    use crate::engine::clip::ClipKind;
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let count = |cx: &mut TestAppContext| cx.update_window(handle, |_, window, cx| window.notifications(cx).len()).unwrap();
    let before = count(cx);
    // Atajo, botón y menú llaman desde dentro de la ventana (sin directo: no hay clip).
    cx.update_window(handle, |_, _, cx| main.update(cx, |m, cx| m.save_clip(ClipKind::Clip, cx))).unwrap();
    cx.run_until_parked();
    assert_eq!(count(cx), before + 1, "avisa de por qué no se guardó");
    main.update(cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn clip_shortcuts_do_not_clash_with_copy_and_paste(cx: &mut TestAppContext) {
    let clipboard = ["c", "v", "x", "shift-v", "insert", "shift-insert"];
    let clashes = cx.update(|cx| {
        super::bind_keys(cx, &Default::default());
        let mut clashes = Vec::new();
        for key in clipboard {
            for modifier in ["ctrl-", "cmd-"] {
                let source: &'static str = Box::leak(format!("{modifier}{key}").into_boxed_str());
                let keystroke = gpui_kit::Keystroke::parse(source).unwrap();
                for binding in cx.all_bindings_for_input(&[keystroke]) {
                    let action = binding.action().as_any();
                    if action.is::<super::SaveClip>() || action.is::<super::SaveShort>() {
                        clashes.push(source);
                    }
                }
            }
        }
        clashes
    });
    assert!(clashes.is_empty(), "atajos de clips sobre copiar y pegar: {clashes:?}");
}

/// Abre Ajustes → Emisión y despliega la fila del destino Kick.
fn open_kick_row(cx: &mut TestAppContext) -> (Entity<MainView>, gpui_kit::VisualTestContext) {
    let (handle, main) = open(cx);
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| settings::open_tab(m, 0, window, cx));
        frame(window, cx);
    })
    .unwrap();
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let kick = main.read_with(&cx, |m, _| m.config.destinations.iter().position(|d| d.platform == Platform::Kick).unwrap());
    let row = cx.debug_bounds(format!("settings-dest-{kick}").leak()).expect("fila de Kick");
    cx.simulate_click(row.center(), gpui_kit::Modifiers::default());
    cx.update(|window, cx| frame(window, cx));
    (main, cx)
}

#[gpui_kit::test]
fn kick_settings_show_channel_and_app_fields(cx: &mut TestAppContext) {
    let (main, mut cx) = open_kick_row(cx);
    for selector in ["kick-channel", "kick-client-id", "kick-client-secret", "kick-connect"] {
        assert!(cx.debug_bounds(selector).is_some(), "falta {selector}");
    }
    let input = cx.debug_bounds("kick-channel").unwrap();
    cx.simulate_click(input.center(), gpui_kit::Modifiers::default());
    cx.simulate_input("brako0718");
    main.read_with(&cx, |m, _| assert_eq!(m.config.kick_channel, "brako0718"));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

/// Al desconectar, el campo del canal muestra el de la cuenta (lo que queda
/// guardado), no lo que tenía antes de conectar.
#[gpui_kit::test]
fn the_kick_channel_field_follows_connect_and_disconnect(cx: &mut TestAppContext) {
    let (main, mut cx) = open_kick_row(cx);
    main.update(&mut cx, |m, cx| {
        m.config.kick_channel = "brako".into();
        m.config.kick = Some(crate::config::KickAccount {
            slug: "brako".into(),
            broadcaster_user_id: 1,
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_at: 0,
        });
        cx.notify();
    });
    cx.update(|window, cx| frame(window, cx));
    main.update(&mut cx, |m, cx| {
        m.config.kick = None;
        cx.notify();
    });
    cx.update(|window, cx| frame(window, cx));
    let input = cx.debug_bounds("kick-channel").expect("campo del canal");
    cx.simulate_click(input.center(), gpui_kit::Modifiers::default());
    cx.simulate_input("1");
    main.read_with(&cx, |m, _| assert_eq!(m.config.kick_channel, "brako1", "el campo tenía que mostrar «brako»"));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn connected_kick_locks_the_channel_to_the_account(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    main.update(cx, |m, _| {
        m.config.kick_channel = "otro".into();
        m.config.kick = Some(crate::config::KickAccount {
            slug: "brako".into(),
            broadcaster_user_id: 1,
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_at: 0,
        });
    });
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let (main, mut cx) = {
        cx.update_window(handle, |_, window, cx| {
            main.update(cx, |m, cx| settings::open_tab(m, 0, window, cx));
            frame(window, cx);
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let kick = main.read_with(&vcx, |m, _| m.config.destinations.iter().position(|d| d.platform == Platform::Kick).unwrap());
        let row = vcx.debug_bounds(format!("settings-dest-{kick}").leak()).expect("fila de Kick");
        vcx.simulate_click(row.center(), gpui_kit::Modifiers::default());
        vcx.update(|window, cx| frame(window, cx));
        (main, vcx)
    };
    assert!(cx.debug_bounds("kick-channel").is_none(), "con cuenta, el canal no se edita");
    assert!(cx.debug_bounds("kick-channel-locked").is_some());
    assert!(cx.debug_bounds("kick-logout").is_some());
    let reading = main.read_with(&cx, |m, cx| m.kick.read(cx).channel(cx));
    assert_eq!(reading.as_deref(), Some("brako"));
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn an_expired_kick_session_shows_reconnect_progress_and_errors(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    main.update(cx, |m, cx| {
        m.config.kick = Some(crate::config::KickAccount {
            slug: "brako".into(),
            broadcaster_user_id: 1,
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_at: 0,
        });
        m.kick.update(cx, |k, _| {
            k.expired = true;
            k.login = crate::ui::kick::Login::Waiting { url: "https://id.kick.com/x".into() };
        });
    });
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| settings::open_tab(m, 0, window, cx));
        frame(window, cx);
    })
    .unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let kick = main.read_with(&vcx, |m, _| m.config.destinations.iter().position(|d| d.platform == Platform::Kick).unwrap());
    let row = vcx.debug_bounds(format!("settings-dest-{kick}").leak()).expect("fila de Kick");
    vcx.simulate_click(row.center(), gpui_kit::Modifiers::default());
    vcx.update(|window, cx| frame(window, cx));
    assert!(vcx.debug_bounds("kick-cancel").is_some(), "al volver a conectar se puede cancelar");
    main.update(&mut vcx, |m, cx| m.kick.update(cx, |k, _| k.login = crate::ui::kick::Login::Failed("El puerto está ocupado".into())));
    vcx.update(|window, cx| frame(window, cx));
    assert!(vcx.debug_bounds("kick-login-error").is_some(), "el error se ve también con cuenta");
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

fn kick_message(id: &str, name: &str, text: &str) -> crate::kick::feed::FeedStatus {
    crate::kick::feed::FeedStatus::Event(crate::kick::feed::FeedEvent::Message(crate::kick::feed::KickMessage {
        id: id.into(),
        user_id: 7,
        username: name.into(),
        color: Some(0x53FC18),
        content: text.into(),
        emotes: Vec::new(),
    }))
}

#[gpui_kit::test]
fn kick_feed_messages_reach_the_chat(cx: &mut TestAppContext) {
    let (_, main) = open(cx);
    let kick = main.read_with(cx, |m, _| m.kick.clone());
    // Como en Twitch: lo que llega junto entra en el chat de una vez, en orden.
    kick.update(cx, |k, cx| {
        k.on_feed_batch(
            vec![
                kick_message("k1", "pepe", "hola"),
                crate::kick::feed::FeedStatus::Event(crate::kick::feed::FeedEvent::Deleted("k1".into())),
                kick_message("k2", "ana", "qué tal"),
            ],
            cx,
        );
    });
    main.update(cx, |m, cx| {
        let chat = m.chat.read(cx);
        let messages: Vec<_> = chat
            .lines()
            .iter()
            .filter_map(|l| match &l.line {
                crate::ui::chat::Line::Message(msg) => Some((msg.platform, msg.name.as_str(), msg.text.as_str(), l.deleted)),
                _ => None,
            })
            .collect();
        assert_eq!(messages, vec![(Platform::Kick, "pepe", "hola", true), (Platform::Kick, "ana", "qué tal", false)]);
        m.engine.shutdown();
    });
}

#[gpui_kit::test]
fn a_broken_kick_feed_says_so_once(cx: &mut TestAppContext) {
    let (_, main) = open(cx);
    let kick = main.read_with(cx, |m, _| m.kick.clone());
    kick.update(cx, |k, cx| {
        for _ in 0..3 {
            k.on_feed(crate::kick::feed::FeedStatus::Error("Kick respondió 403".into()), cx);
        }
    });
    main.update(cx, |m, cx| {
        let errors = m.chat.read(cx).lines().iter().filter(|l| matches!(&l.line, crate::ui::chat::Line::Error(e) if e.contains("Kick"))).count();
        assert_eq!(errors, 1);
        m.engine.shutdown();
    });
}

// ----- asistente de configuración -----

fn wizard_speed() -> crate::setup::recommend::Speed {
    crate::setup::recommend::Speed { down_mbps: 100.0, up_mbps: 40.0, ping_ms: 20.0, jitter_ms: 2.0, ..Default::default() }
}

fn wizard_system() -> crate::setup::system::SystemInfo {
    crate::setup::system::SystemInfo {
        os: "Ubuntu 26.04".into(),
        session: Some("Wayland".into()),
        cpu: "AMD Ryzen 7".into(),
        cores: 8,
        threads: 16,
        ram_gb: 32.0,
        gpus: vec![crate::setup::system::GpuLine { name: "NVIDIA GeForce RTX 4060".into(), encoders: "NVENC H.264".into() }],
        encoder: Some("NVENC · NVIDIA GeForce RTX 4060".into()),
        notes: Vec::new(),
        laptop: true,
        on_battery: false,
    }
}

/// Abre el asistente con un equipo de prueba y devuelve su entidad.
fn open_wizard(
    cx: &mut TestAppContext,
) -> (Entity<MainView>, Entity<super::setup_wizard::SetupWizard>, gpui_kit::VisualTestContext) {
    let (handle, main) = open(cx);
    main.update(cx, |m, _| {
        let twitch = m.config.destinations.iter_mut().find(|d| d.platform == Platform::Twitch).unwrap();
        twitch.server = "rtmp://127.0.0.1:9/live".into();
        twitch.key = "test".into();
        twitch.enabled = true;
    });
    let wizard = cx
        .update_window(handle, |_, window, cx| {
            let wizard = super::setup_wizard::open(main.downgrade(), window, cx);
            wizard.update(cx, |w, cx| w.fake_system(wizard_system(), cx));
            frame(window, cx);
            wizard
        })
        .unwrap();
    (main, wizard, gpui_kit::VisualTestContext::from_window(handle, cx))
}

fn click(cx: &mut gpui_kit::VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).unwrap_or_else(|| panic!("falta {selector}"));
    cx.simulate_click(bounds.center(), gpui_kit::Modifiers::default());
    cx.update(|window, cx| frame(window, cx));
}

#[gpui_kit::test]
fn wizard_walks_the_three_steps(cx: &mut TestAppContext) {
    let (main, _wizard, mut cx) = open_wizard(cx);
    assert!(cx.debug_bounds("setup-step-0").is_some(), "empieza por el equipo");
    assert!(cx.debug_bounds("setup-back").is_none());
    click(&mut cx, "setup-next");
    assert!(cx.debug_bounds("setup-step-1").is_some(), "luego la conexión");
    assert!(cx.debug_bounds("setup-speed-start").is_some());
    click(&mut cx, "setup-next");
    assert!(cx.debug_bounds("setup-step-2").is_some(), "y la recomendación, aunque no se mida");
    assert!(cx.debug_bounds("setup-apply").is_some());
    click(&mut cx, "setup-back");
    assert!(cx.debug_bounds("setup-step-1").is_some());
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn wizard_measures_and_applies_on_an_empty_install(cx: &mut TestAppContext) {
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let wizard = cx.update_window(handle, |_, window, cx| {
        let wizard = super::setup_wizard::open(main.downgrade(), window, cx);
        wizard.update(cx, |w, cx| w.fake_system(wizard_system(), cx));
        frame(window, cx);
        wizard
    }).unwrap();
    let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
    main.read_with(&cx, |m, _| {
        assert!(m.config.scenes.iter().all(|s| s.sources.is_empty()));
        assert!(m.config.destinations.iter().all(|d| !d.is_configured()));
    });
    click(&mut cx, "setup-next");
    click(&mut cx, "setup-speed-start");
    assert!(wizard.read_with(&cx, |w, _| w.measuring()));
    wizard.update(&mut cx, |w, cx| {
        w.on_progress(crate::setup::speed::Progress::Done(wizard_speed()), cx);
    });
    cx.update(|window, cx| frame(window, cx));
    click(&mut cx, "setup-next");
    click(&mut cx, "setup-apply");
    assert!(cx.debug_bounds("setup-applied").is_some());
    main.read_with(&cx, |m, _| {
        assert!(m.config.network.upload_kbps.is_some_and(|kbps| kbps > 0));
        assert!(m.config.destinations.iter().all(|d| !d.enabled));
    });
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn wizard_content_selection_sets_the_next_stream_profile(cx: &mut TestAppContext) {
    let (main, wizard, mut cx) = open_wizard(cx);
    click(&mut cx, "setup-next");
    click(&mut cx, "setup-screen");
    let screen = wizard.read_with(&cx, |w, cx| w.recommendation(cx));
    assert_eq!((screen.content, screen.fps), (crate::config::Content::Screen, 30));
    click(&mut cx, "setup-talk");
    let talk = wizard.read_with(&cx, |w, cx| w.recommendation(cx));
    assert_eq!((talk.content, talk.fps), (crate::config::Content::Talk, 30));
    click(&mut cx, "setup-next");
    click(&mut cx, "setup-apply");
    main.read_with(&cx, |m, _| {
        assert_eq!(m.config.output.content, crate::config::Content::Talk);
        assert_eq!(m.config.stream_plan().fps, 30);
    });
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn wizard_current_upload_and_twitch_start_agree_after_old_congestion(cx: &mut TestAppContext) {
    use crate::config::{UploadObservation, now_ms};
    use crate::setup::recommend::{Link, Speed, Stability};
    let (main, wizard, mut cx) = open_wizard(cx);
    main.update(&mut cx, |m, _| {
        let ids = m.config.upload_destinations();
        assert_eq!(ids.len(), 1);
        m.config.network.set_budget(ids, Some(3777)).congestion =
            Some(UploadObservation { kbps: 2000, at_ms: now_ms() - 74 * 60_000 });
    });
    let mut seconds = vec![6.3; 40];
    seconds[20] = 3.0;
    let speed = Speed {
        up_mbps: 7.868, link: Link::Wired, asn: Some(14593),
        stability: Some(Stability {
            pace_mbps: 6.3, per_second_mbps: seconds, idle_rtt_ms: Some(100.0),
            loaded_rtt_ms: Some(112.0), lost_pct: 0.0, probe_host: "live.twitch.tv".into(),
        }),
        ..wizard_speed()
    };
    wizard.update(&mut cx, |w, cx| {
        w.on_progress(crate::setup::speed::Progress::Done(speed), cx);
        w.set_step(2, cx);
    });
    let rec = wizard.read_with(&cx, |w, cx| w.recommendation(cx));
    assert_eq!((rec.width, rec.height, rec.fps, rec.video_kbps), (1280, 720, 60, 4500));
    cx.update(|window, cx| frame(window, cx));
    click(&mut cx, "setup-apply");
    main.read_with(&cx, |m, _| {
        let plan = m.config.stream_plan();
        assert_eq!((plan.width, plan.height, plan.fps, plan.video_kbps), (1280, 720, 60, 4500));
        assert!(m.config.output.dynamic_bitrate);
        assert_eq!(m.config.saved_upload(), Some(7868));
    });
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn apply_changes_canvas_bitrate_and_encoder(cx: &mut TestAppContext) {
    let (main, wizard, mut cx) = open_wizard(cx);
    main.update(&mut cx, |m, _| {
        m.config.video.fps = 30;
        m.config.output.video_bitrate_kbps = 2500;
        m.config.output.encoder = crate::config::EncoderKind::H264Software;
    });
    wizard.update(&mut cx, |w, cx| {
        w.on_progress(crate::setup::speed::Progress::Done(wizard_speed()), cx);
        w.set_step(2, cx);
    });
    cx.update(|window, cx| frame(window, cx));
    click(&mut cx, "setup-apply");
    main.read_with(&cx, |m, _| {
        assert_eq!((m.config.video.width, m.config.video.height, m.config.video.fps), (1920, 1080, 60));
        assert_eq!(m.config.output.video_bitrate_kbps, 6000);
        assert_eq!(m.config.output.encoder, crate::config::EncoderKind::H264Hardware);
        assert!(m.is_dirty());
    });
    assert!(cx.debug_bounds("setup-applied").is_some(), "dice que se aplicó");
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[test]
fn automatic_setup_preserves_canvas_and_only_limits_the_live_output() {
    use crate::setup::recommend::{Activities, Hardware, Link, recommend};
    let speed = crate::setup::recommend::Speed { up_mbps: 4.1, link: Link::Wireless, ..wizard_speed() };
    let hw = Hardware { hardware_encoder: Some("NVENC".into()), cores: 8, ram_gb: 16.0, ..Default::default() };
    let rec = recommend(&hw, Some(&speed), &[Platform::Twitch, Platform::Kick], 160, Activities { game: true, music: false });
    let mut cfg = Config::default();
    for d in &mut cfg.destinations {
        d.enabled = matches!(d.platform, Platform::Twitch | Platform::Kick);
        d.server = "rtmp://127.0.0.1:9/live".into();
        d.key = "test".into();
    }
    super::setup_wizard::apply_recommendation(&mut cfg, &rec, false).unwrap();
    assert_eq!((cfg.video.height, cfg.video.fps, cfg.output.video_bitrate_kbps), (1080, 60, 6000));
    assert_eq!(cfg.network.share_percent(), 65);
    let p = cfg.stream_plan();
    assert_eq!((p.height, p.fps, p.video_kbps), (rec.height, rec.fps, rec.video_kbps));
    assert_eq!(p.height, 480);
    cfg.network.record_measurement(35_000, 75);
    assert_eq!(cfg.stream_plan().height, 1080);
    cfg.output.auto_quality = false;
    super::setup_wizard::apply_recommendation(&mut cfg, &rec, false).unwrap();
    assert_eq!((cfg.video.height, cfg.video.fps, cfg.output.video_bitrate_kbps), (rec.height, rec.fps, rec.video_kbps));
    assert!(!cfg.output.auto_quality);
}

#[test]
fn applying_while_live_changes_nothing() {
    use crate::setup::recommend::{Activities, Hardware, recommend};
    let rec = recommend(
        &Hardware { hardware_encoder: Some("NVENC".into()), cores: 8, ram_gb: 16.0, ..Default::default() },
        Some(&wizard_speed()),
        &[Platform::Twitch],
        160,
        Activities { game: true, music: true },
    );
    let mut config = Config::default();
    config.video.fps = 30;
    let before = config.clone();
    let error = super::setup_wizard::apply_recommendation(&mut config, &rec, true).unwrap_err();
    assert!(error.contains("Detén"), "{error}");
    assert_eq!(config, before);
    super::setup_wizard::apply_recommendation(&mut config, &rec, false).unwrap();
    assert_eq!(config.video.fps, 60);
    // El vertical cuenta en la subida como una copia más del principal: no puede pasar de su bitrate.
    config.vertical.bitrate_kbps = 20_000;
    super::setup_wizard::apply_recommendation(&mut config, &rec, false).unwrap();
    assert_eq!(config.vertical.bitrate_kbps, rec.video_kbps);
    config.vertical.bitrate_kbps = 1000;
    super::setup_wizard::apply_recommendation(&mut config, &rec, false).unwrap();
    assert_eq!(config.vertical.bitrate_kbps, 1000, "uno más bajo se respeta");
}

#[test]
fn wizard_resizes_horizontal_sources_without_changing_vertical_layout() {
    use crate::config::{Layout, Source};
    use crate::setup::recommend::{Activities, Hardware, recommend};
    let mut config = Config::default();
    config.video.width = 1920;
    config.video.height = 1080;
    let mut source = Source::new("Juego", SourceKind::Color { rgb: 0 }, (1920, 1080));
    source.x = 30.0;
    source.y = -60.0;
    source.vertical = Some(Layout { x: 50.0, y: 70.0, w: 500.0, h: 900.0, crop: Crop::default(), visible: true });
    let vertical = source.vertical;
    config.scenes[0].sources.push(source);
    let mut rec = recommend(&Hardware::default(), None, &[], 160, Activities { game: false, music: false });
    rec.width = 1280;
    rec.height = 720;

    super::setup_wizard::apply_recommendation(&mut config, &rec, false).unwrap();
    let result = &config.scenes[0].sources[0];
    assert_eq!((result.x, result.y, result.w, result.h), (20.0, -40.0, 1280.0, 720.0));
    assert_eq!(result.vertical, vertical);
}

#[gpui_kit::test]
fn starlink_on_a_modest_laptop_is_explained_and_lightened(cx: &mut TestAppContext) {
    use crate::setup::recommend::{Link, Speed, Stability};
    let (main, wizard, mut cx) = open_wizard(cx);
    let modest = crate::setup::system::SystemInfo {
        cores: 4,
        threads: 4,
        ram_gb: 8.0,
        gpus: Vec::new(),
        encoder: None,
        on_battery: true,
        ..wizard_system()
    };
    let mut secs = vec![8.0; 40];
    secs[12] = 0.0;
    secs[13] = 0.5;
    let starlink = Speed {
        link: Link::Wireless,
        asn: Some(14593),
        stability: Some(Stability {
            pace_mbps: 8.0,
            per_second_mbps: secs,
            idle_rtt_ms: Some(40.0),
            loaded_rtt_ms: Some(60.0),
            lost_pct: 0.0,
            probe_host: "live.twitch.tv".into(),
        }),
        ..wizard_speed()
    };
    main.update(&mut cx, |m, _| assert!(!m.config.video.light_mode));
    wizard.update(&mut cx, |w, cx| {
        w.fake_system(modest, cx);
        w.set_step(1, cx);
        w.on_progress(crate::setup::speed::Progress::Stability { secs: 3, total: 40, mbps: 7.9 }, cx);
    });
    cx.update(|window, cx| frame(window, cx));
    assert!(cx.debug_bounds("setup-speed-running").is_some(), "dice que prueba la estabilidad");
    wizard.update(&mut cx, |w, cx| w.on_progress(crate::setup::speed::Progress::Done(starlink), cx));
    cx.update(|window, cx| frame(window, cx));
    assert!(cx.debug_bounds("setup-speed-result").is_some());
    let rec = wizard.read_with(&cx, |w, cx| w.recommendation(cx));
    assert!(rec.light_mode && rec.dynamic_bitrate);
    for word in ["starlink", "wifi", "bajó", "cargador", "modesto"] {
        assert!(rec.forecast.iter().any(|f| f.to_lowercase().contains(word)), "falta «{word}»: {:?}", rec.forecast);
    }
    click(&mut cx, "setup-next");
    assert!(cx.debug_bounds("setup-forecast").is_some(), "la recomendación dice qué esperar");
    click(&mut cx, "setup-apply");
    main.read_with(&cx, |m, _| {
        assert!(m.config.video.light_mode, "el equipo modesto se activa");
        assert!(m.config.output.dynamic_bitrate);
    });
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

/// Las líneas largas del resultado (servidor con nombre largo, retardo…) se
/// parten dentro de su caja en vez de salirse por la derecha.
#[gpui_kit::test]
fn the_speed_result_wraps_inside_its_box(cx: &mut TestAppContext) {
    use crate::setup::recommend::{Link, Speed, Stability};
    let (main, wizard, mut cx) = open_wizard(cx);
    let speed = Speed {
        down_mbps: 206.6,
        up_mbps: 20.5,
        link: Link::Wired,
        asn: Some(14593),
        stability: Some(Stability {
            pace_mbps: 12.0,
            per_second_mbps: vec![12.0; 40],
            idle_rtt_ms: Some(96.0),
            loaded_rtt_ms: Some(100.0),
            lost_pct: 0.0,
            probe_host: "ingest-un-servidor-con-nombre-largo.live.twitch.tv".into(),
        }),
        ..wizard_speed()
    };
    wizard.update(&mut cx, |w, cx| {
        w.set_step(1, cx);
        w.on_progress(crate::setup::speed::Progress::Done(speed), cx);
    });
    cx.update(|window, cx| frame(window, cx));
    let boxed = cx.debug_bounds("setup-speed-result").expect("resultado");
    let text = cx.debug_bounds("setup-speed-result-text").expect("texto del resultado");
    assert!(text.right() <= boxed.right() + gpui_kit::px(0.5), "el texto se sale: {text:?} de {boxed:?}");
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

/// El asistente, con un resultado largo y muchas predicciones, cabe en la
/// ventana más pequeña permitida y en una grande, con el zoom mínimo y máximo:
/// el texto no se sale de sus cajas y los botones se ven.
#[gpui_kit::test]
fn the_wizard_fits_every_window_size_and_zoom(cx: &mut TestAppContext) {
    use crate::setup::recommend::{Link, Speed, Stability};
    use gpui_kit::{Bounds, WindowBounds, point, px, size};
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
    });
    let mut secs = vec![12.0; 40];
    (secs[5], secs[6], secs[20]) = (0.0, 0.0, 3.0);
    let speed = Speed {
        down_mbps: 206.6,
        up_mbps: 20.5,
        link: Link::Wireless,
        asn: Some(14593),
        stability: Some(Stability {
            pace_mbps: 12.0,
            per_second_mbps: secs,
            idle_rtt_ms: Some(96.0),
            loaded_rtt_ms: Some(400.0),
            lost_pct: 10.0,
            probe_host: "ingest-un-servidor-con-nombre-largo.live.twitch.tv".into(),
        }),
        ..wizard_speed()
    };
    let modest = crate::setup::system::SystemInfo { cores: 4, encoder: None, gpus: Vec::new(), on_battery: true, ..wizard_system() };
    for ((width, height), zoom) in [((1040., 640.), 1.0), ((1040., 640.), 1.5), ((1366., 768.), 1.25), ((1920., 1080.), 0.8), ((1920., 1080.), 1.5)] {
        let mut config = test_config();
        config.ui.zoom = zoom;
        let twitch = config.destinations.iter_mut().find(|d| d.platform == Platform::Twitch).unwrap();
        twitch.server = "rtmp://127.0.0.1:9/live".into();
        twitch.key = "test".into();
        twitch.enabled = true;
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.), px(0.)), size: size(px(width), px(height)) })),
            ..WindowOptions::default()
        };
        let (handle, shell) = cx
            .update(|cx| gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Shell::new(config, window, cx))))
            .expect("open window");
        let main = shell.read_with(cx, |s, _| s.main().clone());
        let wizard = cx
            .update_window(handle.into(), |_, window, cx| {
                let wizard = super::setup_wizard::open(main.downgrade(), window, cx);
                wizard.update(cx, |w, cx| {
                    w.fake_system(modest.clone(), cx);
                    w.set_step(1, cx);
                    w.on_progress(crate::setup::speed::Progress::Done(speed.clone()), cx);
                });
                frame(window, cx);
                wizard
            })
            .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle.into(), cx);
        let at = format!("{width}×{height} zoom {zoom}");
        let applied = vcx.update(|window, _| window.ui_zoom());
        assert!(applied <= zoom && (applied == zoom || width * 1.0 / applied >= 1039.), "zoom {applied} ({at})");
        let view = vcx.update(|window, _| window.viewport_size());
        let inside = |b: Bounds<gpui_kit::Pixels>, what: &str| {
            assert!(b.right() <= view.width + px(0.5) && b.bottom() <= view.height + px(0.5), "{what} se sale de la ventana ({at}): {b:?} en {view:?}");
        };
        // La ventana principal: el botón de emitir, la barra de estado y el mezclador.
        for selector in ["toggle-stream", "status-bar", "mixer-layout", "transition"] {
            inside(vcx.debug_bounds(selector).unwrap_or_else(|| panic!("falta {selector} ({at})")), selector);
        }
        let boxed = vcx.debug_bounds("setup-speed-result").expect("resultado");
        let text = vcx.debug_bounds("setup-speed-result-text").expect("texto");
        assert!(text.right() <= boxed.right() + px(0.5), "el texto se sale de su caja ({at})");
        assert!(boxed.right() <= view.width, "el resultado se sale por el lado ({at})");
        inside(vcx.debug_bounds("setup-next").expect("siguiente"), "«Ver la recomendación»");
        wizard.update(&mut vcx, |w, cx| w.set_step(2, cx));
        vcx.update(|window, cx| frame(window, cx));
        // Las predicciones pueden seguir con el scroll, pero no salirse por el lado.
        let forecast = vcx.debug_bounds("setup-forecast").expect("predicciones");
        assert!(forecast.right() <= view.width, "las predicciones se salen por el lado ({at})");
        inside(vcx.debug_bounds("setup-apply").expect("aplicar"), "«Aplicar»");
        // Las novedades (todas las versiones) y Ajustes, en cada sección.
        vcx.update(|window, cx| {
            window.close_dialog(cx);
            super::whats_new::open(Some("0.0.0"), window, cx);
            frame(window, cx);
        });
        let news = vcx.debug_bounds("whats-new-body").expect("novedades");
        // Debajo va el pie con «Entendido» (unos 56 px).
        inside(Bounds { size: size(news.size.width, news.size.height + px(56.)), ..news }, "las novedades con su botón");
        for tab in 0..6 {
            vcx.update(|window, cx| {
                window.close_dialog(cx);
                main.update(cx, |m, cx| settings::open_tab(m, tab, window, cx));
                frame(window, cx);
            });
            inside(vcx.debug_bounds("settings-dialog").expect("ajustes"), "los ajustes");
        }
        main.update(&mut vcx, |m, _| m.engine.shutdown());
    }
}

#[gpui_kit::test]
fn a_failed_speed_test_says_so_and_lets_you_go_on(cx: &mut TestAppContext) {
    let (main, wizard, mut cx) = open_wizard(cx);
    wizard.update(&mut cx, |w, cx| {
        w.set_step(1, cx);
        w.on_progress(crate::setup::speed::Progress::Failed("No se pudo conectar con el servidor de la prueba".into()), cx);
    });
    cx.update(|window, cx| frame(window, cx));
    assert!(cx.debug_bounds("setup-speed-error").is_some());
    assert!(cx.debug_bounds("setup-speed-start").is_some(), "se puede volver a intentar");
    click(&mut cx, "setup-next");
    assert!(cx.debug_bounds("setup-step-2").is_some(), "y seguir sin medir");
    let rec = wizard.read_with(&cx, |w, cx| w.recommendation(cx));
    assert!(rec.upload_budget_mbps.is_none());
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn fresh_install_opens_the_wizard_not_the_news(cx: &mut TestAppContext) {
    let mut config = test_config();
    config.fresh = true;
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("setup-step-0").is_some(), "el asistente, en la primera instalación");
    main.read_with(&vcx, |m, _| assert_eq!(m.config.ui.seen_version, env!("CARGO_PKG_VERSION")));
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn existing_config_does_not_open_the_wizard(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("setup-step-0").is_none());
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn settings_has_a_setup_wizard_button(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| settings::open_tab(m, 0, window, cx));
        frame(window, cx);
    })
    .unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    click(&mut vcx, "settings-setup-wizard");
    assert!(vcx.debug_bounds("setup-step-0").is_some());
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

#[test]
fn apply_never_turns_dynamic_bitrate_off() {
    use crate::setup::recommend::{Activities, Hardware, recommend};
    let rec = recommend(
        &Hardware { hardware_encoder: Some("NVENC".into()), cores: 8, ram_gb: 16.0, ..Default::default() },
        Some(&crate::setup::recommend::Speed { down_mbps: 300.0, up_mbps: 300.0, ping_ms: 5.0, jitter_ms: 1.0, ..Default::default() }),
        &[Platform::Twitch],
        160,
        Activities { game: false, music: false },
    );
    assert!(!rec.dynamic_bitrate, "con mucha subida no hace falta recomendarlo");
    let mut config = Config::default();
    config.output.dynamic_bitrate = true;
    super::setup_wizard::apply_recommendation(&mut config, &rec, false).unwrap();
    assert!(config.output.dynamic_bitrate, "pero no se apaga la red de seguridad");
    assert_eq!(config.network.upload_kbps, Some(300_000), "la subida medida queda para la calidad automática");
}

/// Con una subida guardada que no da para 1080p60 a dos destinos, el directo
/// sale a lo que cabe y el chat identifica el presupuesto y dónde revisarlo.
#[gpui_kit::test]
fn automatic_quality_streams_what_the_upload_holds(cx: &mut TestAppContext) {
    let mut config = test_config();
    config.video.width = 1920;
    config.video.height = 1080;
    config.video.fps = 60;
    config.output.video_bitrate_kbps = 5600;
    config.network.upload_kbps = Some(3500);
    for dest in &mut config.destinations {
        dest.enabled = matches!(dest.platform, Platform::Twitch | Platform::Kick);
        dest.server = "rtmp://127.0.0.1:9/live".into();
        dest.key = "test".into();
    }
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| m.start_stream(window, cx))).unwrap();
    let size = main.read_with(cx, |m, _| m.engine.stream_size(crate::config::Canvas::Main));
    assert_eq!(size, Some((854, 480, 30)), "lo que cabe en ~3,5 Mbps para dos destinos");
    let notes: Vec<String> = main.read_with(cx, |m, cx| {
        m.chat.read(cx).lines().iter().filter_map(|l| match &l.line {
            super::chat::Line::Notice(n) if n.to_lowercase().contains("calidad automática") => Some(n.clone()),
            _ => None,
        }).collect()
    });
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("480p30"), "{notes:?}");
    assert!(notes[0].contains("presupuesto de 3.5 Mbps"), "{notes:?}");
    // El interruptor está en el grupo «Red» de la pestaña «Salida».
    assert!(notes[0].contains("Ajustes → Salida → Red"), "{notes:?}");
    main.update(cx, |m, _| {
        m.engine.stop_stream();
        m.engine.shutdown();
    });
}

/// En Linux, si el sistema usa cubic pero tiene BBR, Ajustes → Salida → Red
/// dice cómo activarlo: con servidores lejanos y pérdidas aguanta mucho más.
#[test]
fn bbr_is_suggested_only_when_installed_and_off() {
    let hint = settings::bbr_hint(Some("cubic"), true).expect("cubic con BBR instalado");
    assert!(hint.contains("BBR") && hint.contains("cubic"), "{hint}");
    assert!(hint.contains("net.ipv4.tcp_congestion_control=bbr"), "{hint}");
    assert_eq!(settings::bbr_hint(Some("bbr"), true), None, "ya lo usa");
    assert_eq!(settings::bbr_hint(Some("cubic"), false), None, "sin BBR en el sistema");
    assert_eq!(settings::bbr_hint(None, true), None, "no se sabe (Windows, macOS)");
}

/// Ajustes → Salida → Red dice qué subida tiene guardada la calidad
/// automática y cómo medirla otra vez si se quedó corta.
#[test]
fn the_saved_upload_is_shown_with_how_to_measure_it() {
    let saved = settings::upload_note(Some(954));
    assert!(saved.contains("1.0 Mbps"), "{saved}");
    assert!(saved.contains("«Medir»"), "{saved}");
    let none = settings::upload_note(None);
    assert!(none.contains("«Medir»") && !none.contains("Mbps"), "{none}");
}

#[gpui_kit::test]
fn apply_waits_for_the_hardware_check(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    let wizard = cx
        .update_window(handle, |_, window, cx| {
            let wizard = super::setup_wizard::open(main.downgrade(), window, cx);
            wizard.update(cx, |w, cx| w.set_step(2, cx));
            frame(window, cx);
            wizard
        })
        .unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("setup-apply").is_none(), "sin saber qué GPU hay, no se aplica");
    assert!(vcx.debug_bounds("setup-checking").is_some());
    // Si la detección falla, se sigue con lo prudente y se dice.
    wizard.update(&mut vcx, |w, cx| w.on_detected(Err("sin acceso".into()), cx));
    vcx.update(|window, cx| frame(window, cx));
    assert!(vcx.debug_bounds("setup-apply").is_some());
    assert!(vcx.debug_bounds("setup-checking").is_none());
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn no_speed_test_while_live(cx: &mut TestAppContext) {
    let (main, wizard, mut cx) = open_wizard(cx);
    wizard.update(&mut cx, |w, cx| {
        w.fake_live(true);
        w.set_step(1, cx);
    });
    cx.update(|window, cx| frame(window, cx));
    assert!(cx.debug_bounds("setup-speed-live").is_some(), "explica por qué no se mide");
    wizard.update(&mut cx, |w, cx| w.start_test(cx));
    assert!(!wizard.read_with(&cx, |w, _| w.measuring()), "y no arranca");
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn going_on_without_measuring_stops_the_test(cx: &mut TestAppContext) {
    let (main, wizard, mut cx) = open_wizard(cx);
    wizard.update(&mut cx, |w, cx| {
        w.set_step(1, cx);
        w.start_test(cx);
    });
    assert!(wizard.read_with(&cx, |w, _| w.measuring()));
    cx.update(|window, cx| frame(window, cx));
    click(&mut cx, "setup-next");
    assert!(!wizard.read_with(&cx, |w, _| w.measuring()), "«Seguir sin medir» para la prueba");
    // Un resultado nuevo quita el «aplicado» de una recomendación anterior.
    click(&mut cx, "setup-apply");
    assert!(cx.debug_bounds("setup-applied").is_some());
    wizard.update(&mut cx, |w, cx| w.on_progress(crate::setup::speed::Progress::Done(wizard_speed()), cx));
    cx.update(|window, cx| frame(window, cx));
    assert!(cx.debug_bounds("setup-applied").is_none());
    main.update(&mut cx, |m, _| m.engine.shutdown());
}

// ----- claves de un solo directo (Instagram, TikTok) -----

#[gpui_kit::test]
fn a_used_instagram_key_asks_for_a_new_one_before_streaming(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    let id = main.update(cx, |m, _| {
        let d = m.config.destinations.iter_mut().find(|d| d.platform == Platform::Instagram).unwrap();
        d.key = "vieja".into();
        d.enabled = true;
        let id = d.id;
        m.config.mark_session_keys_used();
        id
    });
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| m.toggle_stream(window, cx));
        frame(window, cx);
    })
    .unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("session-keys").is_some(), "pide la clave nueva");
    assert!(!main.read_with(&vcx, |m, _| m.engine.is_streaming()), "y aún no emite");
    let targets = main.read_with(&vcx, |m, _| super::session_keys::targets(&m.config, &[id]));
    let keys = vcx.update(|window, cx| super::session_keys::open(main.downgrade(), targets, window, cx));
    vcx.update(|window, cx| keys.update(cx, |k, cx| k.fill_for_test("nueva", window, cx)));
    let keys = main.read_with(&vcx, |m, _| m.config.destinations.iter().find(|d| d.id == id).unwrap().key.clone());
    assert_eq!(keys, "nueva");
    assert!(main.read_with(&vcx, |m, _| m.config.stale_session_keys().is_empty()));
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn a_fresh_instagram_key_does_not_ask(cx: &mut TestAppContext) {
    let (handle, main) = open(cx);
    main.update(cx, |m, _| {
        let d = m.config.destinations.iter_mut().find(|d| d.platform == Platform::Instagram).unwrap();
        d.key = "recien".into();
        d.enabled = true;
    });
    assert!(main.read_with(cx, |m, _| m.config.stale_session_keys().is_empty()));
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("session-keys").is_none());
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

#[gpui_kit::test]
fn going_live_spends_the_instagram_key(cx: &mut TestAppContext) {
    let mut config = test_config();
    let dest = config.destinations.iter_mut().find(|d| d.platform == Platform::Instagram).unwrap();
    dest.server = "rtmp://127.0.0.1:9/live".into();
    dest.key = "test".into();
    dest.enabled = true;
    let (window, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    cx.update_window(window, |_, window, cx| main.update(cx, |m, cx| m.start_stream(window, cx))).unwrap();
    main.read_with(cx, |m, _| {
        assert!(m.engine.is_streaming());
        // La conexión al puerto 9 falla y el destino puede desactivarse solo:
        // lo que importa es que la clave queda gastada.
        let ig = m.config.destinations.iter().find(|d| d.platform == Platform::Instagram).unwrap();
        assert!(ig.key_used, "la próxima vez pedirá otra");
        assert!(m.is_dirty(), "y se guarda");
    });
    main.update(cx, |m, _| m.engine.shutdown());
}

/// «Clip» se mantiene pulsado para empezar y otra vez para parar; un clic no
/// hace nada. Lo guardado va desde que se empezó.
#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
fn holding_clip_starts_a_take_and_holding_again_saves_it(cx: &mut TestAppContext) {
    use super::main_view::HOLD_TO_TOGGLE;
    use crate::engine::clip::ClipKind;
    use gpui_kit::{Modifiers, MouseButton};
    let (port, _received) = crate::engine::core::fake_server();
    let files = tempfile::tempdir().unwrap();
    let mut config = local_stream_config(port, false);
    config.output.record_dir = files.path().to_string_lossy().into_owned();
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    start_live(handle, &main, cx);
    assert!(wait_clip_ready(&main, 0, cx));
    refresh(handle, &main, cx);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let hold = |vcx: &mut gpui_kit::VisualTestContext, held| {
        let at = vcx.debug_bounds("save-clip").expect("botón «Clip»").center();
        vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        vcx.executor().advance_clock(held);
        vcx.run_until_parked();
        vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
    };
    let taking = |vcx: &mut gpui_kit::VisualTestContext| main.read_with(vcx, |m, _| m.taking(ClipKind::Clip));

    hold(&mut vcx, HOLD_TO_TOGGLE / 2);
    assert!(!taking(&mut vcx), "soltar antes de tiempo no empieza nada");
    hold(&mut vcx, HOLD_TO_TOGGLE);
    assert!(taking(&mut vcx), "mantener pulsado empieza el clip");
    std::thread::sleep(std::time::Duration::from_secs(2));
    vcx.update(|window, cx| {
        window.refresh();
        let _ = window.draw(cx);
    });
    hold(&mut vcx, HOLD_TO_TOGGLE);
    assert!(!taking(&mut vcx), "mantener otra vez lo para");
    let file = wait_clip_file(files.path(), cx, |n| n.ends_with(".mp4"));
    main.update(cx, |m, _| m.engine.shutdown());
    let file = file.expect("al parar se guarda el clip");
    assert!(file.starts_with("Clip "), "{file}");
}

#[gpui_kit::test]
fn a_take_stops_and_saves_itself_after_three_minutes(cx: &mut TestAppContext) {
    use crate::engine::clip::{ClipKind, TAKE_SECONDS};
    let (port, _received) = crate::engine::core::fake_server();
    let files = tempfile::tempdir().unwrap();
    let mut config = local_stream_config(port, false);
    config.output.record_dir = files.path().to_string_lossy().into_owned();
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    start_live(handle, &main, cx);
    assert!(wait_clip_ready(&main, 0, cx));
    main.update(cx, |m, cx| m.toggle_take(ClipKind::Clip, cx));
    assert!(main.read_with(cx, |m, _| m.taking(ClipKind::Clip)));
    cx.executor().advance_clock(std::time::Duration::from_secs(u64::from(TAKE_SECONDS) - 2));
    cx.run_until_parked();
    assert!(main.read_with(cx, |m, _| m.taking(ClipKind::Clip)), "antes del tope sigue");
    cx.executor().advance_clock(std::time::Duration::from_secs(3));
    cx.run_until_parked();
    assert!(!main.read_with(cx, |m, _| m.taking(ClipKind::Clip)), "al tope se para solo");
    let file = wait_clip_file(files.path(), cx, |n| n.ends_with(".mp4"));
    main.update(cx, |m, _| m.engine.shutdown());
    assert!(file.is_some(), "y se guarda");
}

#[gpui_kit::test]
fn deleting_a_scene_while_live_asks_first(cx: &mut TestAppContext) {
    let mut config = test_config();
    let dest = config.destinations.iter_mut().find(|d| d.platform == Platform::Instagram).unwrap();
    dest.server = "rtmp://127.0.0.1:9/live".into();
    dest.key = "test".into();
    dest.enabled = true;
    let (window, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    let (live, other) = main.update(cx, |m, cx| {
        m.add_scene(cx);
        m.engine.start_stream(&m.config).unwrap();
        (m.config.active_scene, m.config.scenes[0].id)
    });
    // Una escena que no está en directo tampoco se borra sin preguntar.
    cx.update_window(window, |_, window, cx| main.update(cx, |m, cx| m.delete_scene(other, window, cx))).unwrap();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancelar");
    cx.run_until_parked();
    main.read_with(cx, |m, _| assert_eq!(m.config.scenes.len(), 2));
    cx.update_window(window, |_, window, cx| main.update(cx, |m, cx| m.delete_scene(other, window, cx))).unwrap();
    cx.simulate_prompt_answer("Eliminar");
    cx.run_until_parked();
    main.read_with(cx, |m, _| {
        assert_eq!(m.config.scenes.len(), 1);
        assert_eq!(m.config.active_scene, live, "la escena en directo no cambia");
    });
    main.update(cx, |m, _| {
        m.engine.stop_stream();
        m.engine.shutdown();
    });
}

#[gpui_kit::test]
fn deleting_the_active_scene_goes_to_the_next(cx: &mut TestAppContext) {
    let (window, main) = open(cx);
    let (first, second) = main.update(cx, |m, cx| {
        m.add_scene(cx);
        m.add_scene(cx);
        (m.config.scenes[0].id, m.config.scenes[1].id)
    });
    main.update(cx, |m, _| m.config.active_scene = first);
    cx.update_window(window, |_, window, cx| main.update(cx, |m, cx| m.delete_scene(first, window, cx))).unwrap();
    assert!(!cx.has_pending_prompt(), "sin directo no pregunta");
    main.read_with(cx, |m, _| assert_eq!(m.config.active_scene, second));
    main.update(cx, |m, _| m.engine.shutdown());
}


/// Ajustes → Salida, junto a la calidad automática, deja decir qué se emite
/// (juegos, pantalla o charla) y la calidad rebajada lo sigue.
#[gpui_kit::test]
fn the_output_tab_asks_what_you_stream(cx: &mut TestAppContext) {
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| settings::open_tab(m, 1, window, cx));
        frame(window, cx);
    })
    .unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("stream-content").is_some(), "falta el selector de contenido");
    main.update(&mut vcx, |m, _| {
        m.config.network.upload_kbps = Some(9000);
        (m.config.video.width, m.config.video.height, m.config.video.fps) = (1920, 1080, 60);
        m.config.output.video_bitrate_kbps = 5600;
        for d in m.config.destinations.iter_mut().filter(|d| matches!(d.platform, Platform::Twitch | Platform::Kick)) {
            d.server = "rtmp://127.0.0.1:9/app".into();
            d.key = "test".into();
            d.enabled = true;
        }
        m.config.output.content = crate::config::Content::Game;
        let game = m.config.stream_plan();
        m.config.output.content = crate::config::Content::Screen;
        let screen = m.config.stream_plan();
        assert!(game.lowered && screen.lowered, "{game:?} {screen:?}");
        assert!(game.fps > screen.fps && game.height < screen.height, "{game:?} {screen:?}");
        m.engine.shutdown();
    });
}

/// Ajustes → Grabación deja elegir el formato y dice cuál está puesto.
#[gpui_kit::test]
fn the_recording_tab_offers_mkv(cx: &mut TestAppContext) {
    let mut config = test_config();
    config.output.record_format = crate::config::RecordFormat::Mkv;
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| settings::open_tab(m, 4, window, cx));
        frame(window, cx);
    })
    .unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("record-format").is_some(), "falta el selector de formato");
    main.update(cx, |m, _| m.engine.shutdown());
}

/// Ajustes → General → Atajos: «Cambiar» espera las teclas, que se guardan sin
/// hacer lo que hacían; una ya usada se rechaza y lo dice.
#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
fn a_shortcut_is_changed_by_pressing_it(cx: &mut TestAppContext) {
    use crate::shortcuts::ShortcutAction;
    let (handle, shell) = open_shell(cx, test_config());
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    cx.update(|cx| super::bind_keys(cx, &Default::default()));
    cx.update_window(handle, |_, window, cx| {
        main.update(cx, |m, cx| settings::open_tab(m, 5, window, cx));
        frame(window, cx);
    })
    .unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let muted = main.read_with(&vcx, |m, _| m.config.audio.mic_muted);
    let change = vcx.debug_bounds("shortcut-change-toggle-mic").expect("botón para cambiar el atajo del micro");
    vcx.simulate_click(change.center(), gpui_kit::Modifiers::none());
    vcx.simulate_keystrokes("ctrl-shift-s");
    vcx.run_until_parked();
    assert!(!main.read_with(&vcx, |m, _| m.engine.is_streaming()), "mientras espera, las teclas no hacen nada");
    let get = |vcx: &gpui_kit::VisualTestContext| main.read_with(vcx, |m, _| m.config.ui.shortcuts.get(ShortcutAction::ToggleMic));
    assert_eq!(get(&vcx).as_deref(), Some("ctrl-shift-m"), "ya lo usa emitir: no cambia");
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("shortcut-error").is_some(), "dice por qué no");
    let change = vcx.debug_bounds("shortcut-change-toggle-mic").unwrap();
    vcx.simulate_click(change.center(), gpui_kit::Modifiers::none());
    vcx.simulate_keystrokes("alt-k");
    vcx.run_until_parked();
    assert_eq!(get(&vcx).as_deref(), Some("alt-k"));
    assert_eq!(main.read_with(&vcx, |m, _| m.config.audio.mic_muted), muted, "guardarlo no silencia");
    // El interruptor de los atajos globales está (al final, bajo la lista);
    // en los tests no se registran en el sistema.
    assert_eq!(vcx.debug_bounds("shortcuts-global").is_some(), cfg!(not(target_os = "macos")));
    main.update(&mut vcx, |m, cx| m.set_global_shortcuts(true, cx));
    assert!(main.read_with(&vcx, |m, _| m.config.ui.shortcuts.global && m.global_shortcuts_error.is_none()));
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

/// Modo estudio: elegir otra escena la prepara en el preview sin sacarla en
/// directo; «Pasar a directo» la lleva al programa. Al salir se queda la que
/// está en directo.
#[gpui_kit::test]
#[cfg_attr(not(debug_assertions), ignore = "los selectores de depuración sólo existen en debug")]
fn studio_mode_prepares_a_scene_before_it_goes_live(cx: &mut TestAppContext) {
    let mut config = test_config();
    config.scenes.push(crate::config::Scene::new("Segunda"));
    let (first, second) = (config.scenes[0].id, config.scenes[1].id);
    config.active_scene = first;
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("studio-go-live").is_none(), "sin modo estudio no hay botón");
    let toggle = vcx.debug_bounds("studio-toggle").expect("botón de modo estudio");
    vcx.simulate_click(toggle.center(), gpui_kit::Modifiers::none());
    main.update(&mut vcx, |m, cx| m.focus_scene(second, cx));
    let program = |vcx: &gpui_kit::VisualTestContext| main.read_with(vcx, |m, _| m.engine.program_scene());
    assert_eq!(program(&vcx), first, "la elegida no sale en directo");
    assert_eq!(main.read_with(&vcx, |m, _| m.config.active_scene), second, "se edita la elegida");
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let go = vcx.debug_bounds("studio-go-live").expect("botón para pasarla a directo");
    vcx.simulate_click(go.center(), gpui_kit::Modifiers::none());
    assert_eq!(program(&vcx), second, "ahora sí");
    // El atajo de «Pasar a directo» hace lo mismo.
    cx.update(|cx| super::bind_keys(cx, &Default::default()));
    main.update(&mut vcx, |m, cx| m.focus_scene(first, cx));
    assert_eq!(program(&vcx), second);
    vcx.simulate_keystrokes("ctrl-shift-t");
    assert_eq!(program(&vcx), first, "con Ctrl+Mayús+T");
    main.update(&mut vcx, |m, cx| m.focus_scene(second, cx));
    main.update(&mut vcx, |m, cx| m.toggle_studio(cx));
    assert_eq!(main.read_with(&vcx, |m, _| (m.studio_program, m.config.active_scene)), (None, first), "al salir se queda la de directo");
    assert_eq!(program(&vcx), first);
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

/// En columnas, los canales que no caben quedan detrás del scroll del
/// mezclador y su nivel no se pinta: antes, el recorte vacío se redondeaba a un
/// píxel y el máster dejaba dos líneas encima de Destinos.
#[gpui_kit::test]
fn meters_scrolled_out_of_the_mixer_are_not_painted(cx: &mut TestAppContext) {
    use super::main_view::meter_clip;
    // Como en la captura: zoom 1,2, sus anchos de columna y un canal de Chrome
    // que aparece y empuja el máster fuera de la vista.
    let mut config = test_config();
    config.ui.mixer_vertical = true;
    config.ui.zoom = 1.2;
    config.ui.dock_columns = vec![157., 201., 226., 206., 200.];
    config.ui.dock_height = 295.;
    let (handle, shell) = open_shell_sized(cx, config, Some((1300., 1200.)));
    let main = shell.read_with(cx, |shell, _| shell.main().clone());
    let (track, visible) = shell.read_with(cx, |shell, _| shell.meter_slots())[4].expect("máster");
    assert!(meter_clip(track, visible).is_some(), "antes cabe");
    main.update(cx, |m, cx| m.add_app_audio("chrome".into(), "Google Chrome".into(), cx));
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let area = vcx.debug_bounds("mixer-columns").expect("columnas");
    let slots = shell.read_with(&vcx, |shell, _| shell.meter_slots());
    for ix in [4, 5] {
        let (track, visible) = slots[ix].expect("máster");
        assert!(track.origin.x >= area.right(), "el máster ya no cabe: {track:?} vs {area:?}");
        assert_eq!(meter_clip(track, visible), None, "barra {ix}");
    }
    // Los que se ven, sí.
    for ix in [0, 1, 6, 7] {
        let (track, visible) = slots[ix].expect("canal a la vista");
        assert!(meter_clip(track, visible).is_some_and(|clip| clip.size.width > gpui_kit::px(4.)), "barra {ix}");
    }
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

/// Ajustes → Salida → Red: «Medir subida» guarda sólo la subida sostenida
/// (sin tocar resolución, fps ni bitrate) y no se puede usar en directo.
#[gpui_kit::test]
fn measuring_the_upload_only_saves_the_upload(cx: &mut TestAppContext) {
    use super::main_view::UploadTest;
    use crate::setup::recommend::{Speed, Stability};
    use crate::setup::speed::Progress;
    let (handle, main) = open(cx);
    let before = main.read_with(cx, |m, _| m.config.output.clone());
    main.update(cx, |m, cx| m.measure_upload(cx));
    assert!(main.read_with(cx, |m, _| matches!(m.upload_test(), UploadTest::Running(_))));
    // Las ráfagas dan 19 Mbps, pero a ritmo de directo sólo se sostienen ~6.
    let stability = Stability { pace_mbps: 12.0, per_second_mbps: vec![6.0; 40], ..Default::default() };
    let speed = Speed { up_mbps: 19.0, down_mbps: 100.0, stability: Some(stability), ..Default::default() };
    main.update(cx, |m, cx| m.on_upload_progress(Progress::Done(speed), cx));
    main.read_with(cx, |m, _| {
        assert_eq!(m.config.network.upload_kbps, Some(6000));
        assert_eq!(m.config.output, before, "no toca la calidad");
        assert!(matches!(m.upload_test(), UploadTest::Done(6000)));
    });
    // Un fallo se dice y no borra lo guardado.
    main.update(cx, |m, cx| {
        m.measure_upload(cx);
        m.on_upload_progress(Progress::Failed("sin red".into()), cx);
    });
    main.read_with(cx, |m, _| {
        assert_eq!(m.config.network.upload_kbps, Some(6000));
        assert!(matches!(m.upload_test(), UploadTest::Failed(e) if e == "sin red"));
    });
    // Se ve en Ajustes → Salida.
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| settings::open_tab(m, 1, window, cx))).unwrap();
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("measure-upload").is_some(), "botón «Medir subida»");
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}

/// Lo que se aprende cada segundo de directo baja lo guardado como mucho a la
/// mitad de lo que había al empezar: antes se encadenaba (9000 → 4500 → 2623
/// en un segundo) y el siguiente directo salió a 480p.
#[test]
fn a_stream_lowers_the_saved_upload_at_most_by_half() {
    use super::main_view::upload_to_save;
    use crate::engine::LinkEstimate;
    let at_start = Some(9000);
    let mut saved = at_start;
    for kbps in [4000, 2600, 1500] {
        if let Some(next) = upload_to_save(LinkEstimate::Measured(kbps), at_start, saved) {
            saved = Some(next);
        }
    }
    assert_eq!(saved, Some(4500));
    // Un cambio de menos del 10 % no se guarda.
    assert_eq!(upload_to_save(LinkEstimate::Measured(4600), at_start, Some(4500)), None);
    assert_eq!(upload_to_save(LinkEstimate::AtLeast(1218), Some(1744), Some(1744)), Some(1827));
    assert_eq!(upload_to_save(LinkEstimate::AtLeast(1218), Some(1744), Some(1827)), None);
    assert_eq!(upload_to_save(LinkEstimate::AtLeast(1218), Some(1744), Some(2400)), None);
    assert_eq!(upload_to_save(LinkEstimate::Measured(120), at_start, Some(4500)), None);
}

/// «Subir calidad» y «Bajar calidad»: cuándo se ofrecen. Subir va un
/// escalón cada vez (con dos destinos, saltar a lo elegido duplica de golpe
/// lo que se sube y puede atascar).
#[test]
fn quality_changes_are_offered_only_when_they_help() {
    use super::main_view::{QualityChange, quality_change};
    use crate::setup::recommend::StreamPlan;
    let plan = |height, fps, video_kbps, lowered| StreamPlan { width: height * 16 / 9, height, fps, video_kbps, lowered };
    let full = plan(1080, 60, 5600, false);
    let mid = plan(720, 60, 3100, true);
    let low = plan(480, 30, 1500, true);
    let ladder = |u: Option<u32>| match u {
        None => full,
        Some(u) if u >= 12_000 => full,
        Some(u) if u >= 7_000 => mid,
        Some(_) => low,
    };
    // Salió bajo y el enlace va holgado: subir al escalón siguiente, no a lo elegido.
    assert_eq!(quality_change(low, Some(5789), true, ladder), Some(QualityChange::Up { plan: mid, upload: Some(7_000) }));
    assert_eq!(quality_change(mid, Some(7_000), true, ladder), Some(QualityChange::Up { plan: full, upload: Some(12_000) }));
    // Sin subida guardada (se borró a mano en pleno directo): directamente lo elegido.
    assert_eq!(quality_change(low, None, true, ladder), Some(QualityChange::Up { plan: full, upload: None }));
    // Sin un minuto de calma no se sabe si aguanta más.
    assert_eq!(quality_change(low, Some(5789), false, ladder), None);
    // Ya sale a lo elegido: nada que subir.
    assert_eq!(quality_change(full, Some(12_000), true, ladder), None);
    // Lo aprendido en directo no da para lo que sale: bajar a lo que cabe.
    assert_eq!(quality_change(full, Some(4_200), false, ladder), Some(QualityChange::Down(low)));
    // Un poco menos de bitrate no merece un corte.
    let near = plan(1080, 60, 5000, true);
    assert_eq!(quality_change(full, Some(11_000), false, |_| near), None);
}

/// Al pulsarlos, el directo se reconecta con la calidad nueva sin parar la
/// grabación; subir olvida la subida guardada (se vuelve a aprender).
#[gpui_kit::test]
fn changing_quality_reconnects_at_the_new_plan(cx: &mut TestAppContext) {
    use super::main_view::QualityChange;
    let mut config = test_config();
    config.output.record_dir = Config::path().parent().unwrap().to_string_lossy().into_owned();
    config.network.upload_kbps = Some(2623);
    let dest = config.destinations.iter_mut().find(|d| d.platform == Platform::Kick).unwrap();
    dest.server = "rtmp://127.0.0.1:9/app".into();
    dest.key = "test".into();
    dest.enabled = true;
    let (handle, shell) = open_shell(cx, config);
    let main = shell.read_with(cx, |s, _| s.main().clone());
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| {
        m.start_stream(window, cx);
        m.toggle_record(window, cx);
    }))
    .unwrap();
    let low = main.read_with(cx, |m, _| m.live_plan().expect("en directo"));
    assert!(low.lowered && low.height < 1080, "{low:?}");
    let full = main.read_with(cx, |m, _| m.config.stream_plan_with(None));
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| m.change_quality(QualityChange::Up { plan: full, upload: None }, window, cx)))
        .unwrap();
    // Reconecta cuando la publicación anterior ha cerrado.
    cx.run_until_parked();
    main.read_with(cx, |m, _| {
        assert!(m.engine.is_streaming() && m.engine.is_recording());
        assert_eq!(m.live_plan(), Some(full));
        assert_eq!(m.config.network.upload_kbps, None, "se vuelve a aprender");
    });
    // Bajar: con lo aprendido, a lo que cabe.
    main.update(cx, |m, _| m.config.network.upload_kbps = Some(4200));
    let fits = main.read_with(cx, |m, _| m.config.stream_plan());
    assert!(fits.height * fits.fps < full.height * full.fps);
    cx.update_window(handle, |_, window, cx| main.update(cx, |m, cx| m.change_quality(QualityChange::Down(fits), window, cx)))
        .unwrap();
    // Reconecta cuando la publicación anterior ha cerrado.
    cx.run_until_parked();
    main.read_with(cx, |m, _| {
        assert!(m.engine.is_streaming() && m.engine.is_recording());
        assert_eq!(m.live_plan(), Some(fits));
        assert_eq!(m.config.network.upload_kbps, Some(4200));
    });
    main.update(cx, |m, _| {
        m.engine.stop_stream();
        m.engine.stop_record();
        m.engine.shutdown();
    });
}

/// Las preguntas de confirmación usan el tema de la app (no la blanca de
/// GPUI): Escape cancela e Intro elige el botón principal.
#[gpui_kit::test]
fn the_confirmation_prompt_follows_the_theme_and_the_keyboard(cx: &mut TestAppContext) {
    let (handle, shell) = open_shell(cx, test_config());
    cx.update(super::prompt::install);
    let ask = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.prompt(gpui_kit::PromptLevel::Warning, "¿Emitir?", Some("Micrófono apagado"), &["Emitir igualmente", "Cancelar"], cx)
        })
        .unwrap()
    };
    let mut answer = ask(cx);
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("prompt").is_some(), "la pregunta se dibuja con la app");
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert_eq!(answer.try_recv().ok().flatten(), Some(1), "Escape es Cancelar");
    let mut answer = ask(cx);
    cx.update_window(handle, |_, window, cx| frame(window, cx)).unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert_eq!(answer.try_recv().ok().flatten(), Some(0), "Intro es el botón principal");
    let main = shell.read_with(&vcx, |s, _| s.main().clone());
    main.update(&mut vcx, |m, _| m.engine.shutdown());
}
