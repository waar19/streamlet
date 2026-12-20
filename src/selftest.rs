//! Prueba de extremo a extremo sin UI: compone, codifica, graba y emite.
//! Uso: midulive --selftest [rtmp://127.0.0.1:1935/live clave] [--hevc] [--secs N] [--video RUTA]
//! (con --vertical y --late-vertical, el destino vertical entra y sale en pleno directo)
//! [--resync] resincroniza dos veces durante la emisión de prueba.
//! [--chat MS] añade la fuente «Chat» con un mensaje cada MS milisegundos (0 = sin mensajes).
//! [--browser URL] [--effects] [--remove-bg] [--vertical] [--transition] [--snapshot RUTA.png]
//! [--show-notifications] captura la pantalla sin ocultar los avisos de macOS.
//! [--system-audio] mezcla también el audio del sistema (sin capturar la pantalla).
//! [--app NOMBRE] canal propio para el audio de una app («chrome», «pw-play»…).
//! Con cualquiera de los dos no se mezcla el tono de prueba.
//! [--video-full] el vídeo de --video llena el lienzo (ver scripts/bench-network.sh).
//! [--window HWND --window-full] graba una sola ventana a lienzo completo en H.264.
//! [--switch-window HWND] con --window-full, cambia de ventana a mitad de la grabación local.
//! [--window HWND --window-phases --secs N] Windows, diagnóstico local 1080p60 o --720p60
//!     por etapas de N segundos. Audio de salida opcional con --system-audio.
//!     --ram-fallback fuerza el respaldo y --timing-tsv guarda tiempos por etapa junto al MP4.
//!     --scaled-480p reproduce el plan de 1744 kbps en un lienzo 1080p30, sin red.
//! [--twitch-test] emite a tu Twitch en modo prueba (`bandwidthtest`: no sale en
//!     directo) con la clave guardada, para medir la red. [--kbps N] el bitrate.
//! [--fixed-bitrate] sin bitrate dinámico, para comparar.
//! [--perf] banco de rendimiento: al final, percentiles de cada imagen, CPU,
//!     memoria y CPU por hilo (Linux), sin los 5 primeros segundos.

use crate::config::{Config, Destination, EncoderKind, Platform, Scene, Source, SourceKind};
use crate::engine::Engine;
use std::time::Duration;

#[cfg(windows)]
mod phases;
#[cfg(windows)]
pub use phases::window_phases;

pub fn run(args: &[String]) -> i32 {
    let mut config = Config::default();
    let (width, height, fps, kbps) = if args.iter().any(|a| a == "--1080p60") {
        (1920, 1080, 60, 6000)
    } else if args.iter().any(|a| a == "--720p60") {
        (1280, 720, 60, 4500)
    } else if args.iter().any(|a| a == "--1080p30") {
        (1920, 1080, 30, 10_000)
    } else {
        (1280, 720, 30, 2500)
    };
    config.video.width = width;
    config.video.height = height;
    config.video.fps = fps;
    config.output.video_bitrate_kbps = kbps;
    config.output.record_dir = std::env::temp_dir().join("midulive-selftest").to_string_lossy().to_string();
    config.audio.mic_enabled = false;
    config.audio.system_enabled = false;
    // Para comparar el coste de ocultar los avisos de macOS en la captura.
    config.hide_notifications = !args.iter().any(|a| a == "--show-notifications");
    if args.iter().any(|a| a == "--hevc") {
        config.output.encoder = EncoderKind::HevcHardware;
    }
    if args.iter().any(|a| a == "--software") {
        config.output.encoder = EncoderKind::H264Software;
    }
    // --upload <kbps>: la subida guardada, para que la calidad automática
    // rebaje el directo como en casa (p. ej. 9000 con dos destinos: 720p60).
    if let Some(kbps) = args.iter().position(|a| a == "--upload").and_then(|i| args.get(i + 1)).and_then(|s| s.parse().ok()) {
        config.network.upload_kbps = Some(kbps);
        config.output.auto_quality = true;
    }
    let secs: u64 = args
        .iter()
        .position(|a| a == "--secs")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(4);
    let rtmp: Vec<&String> = args.iter().filter(|a| a.starts_with("rtmp")).collect();

    let canvas = (config.video.width, config.video.height);
    let window_full = args.iter().any(|a| a == "--window-full");
    let mut scene = Scene::new("Selftest");
    scene.sources.push(Source::new("Fondo", SourceKind::Color { rgb: 0x1E3A8A }, canvas));
    let mut bar = Source::new("Barra", SourceKind::Color { rgb: 0xFF0000 }, canvas);
    (bar.x, bar.y, bar.w, bar.h) = (0.0, 0.0, 200.0, 200.0);
    scene.sources.push(bar);
    let text = SourceKind::Text { text: concat!(app_name!(), " selftest").into(), size: 96.0, rgb: 0xFFFFFF };
    scene.sources.push(Source::new("Texto", text, canvas));
    if args.iter().any(|a| a == "--demo-config") {
        // Genera un perfil de demostración en MIDULIVE_CONFIG_DIR (para capturas y pruebas de UI).
        let mut demo = Config::default();
        let canvas = (demo.video.width, demo.video.height);
        let scene = &mut demo.scenes[0];
        scene.name = "Directo".into();
        scene.sources.push(Source::new("Fondo", SourceKind::Color { rgb: 0x141B3A }, canvas));
        let mut title = Source::new(
            "Título",
            SourceKind::Text { text: concat!(app_name!(), " en directo").into(), size: 120.0, rgb: 0xFFFFFF },
            canvas,
        );
        (title.x, title.y, title.w, title.h) = (120.0, 120.0, 1200.0, 160.0);
        scene.sources.push(title);
        let mut bar = Source::new("Barra", SourceKind::Color { rgb: 0x7C6CFF }, canvas);
        (bar.x, bar.y, bar.w, bar.h) = (120.0, 300.0, 420.0, 14.0);
        scene.sources.push(bar);
        let camera = value_of_arg(args, "--camera-id").unwrap_or_default();
        scene.sources.push(Source::new("Cámara", SourceKind::Camera { device_id: camera }, canvas));
        let mut second = Scene::new("Pausa");
        second.sources.push(Source::new("Fondo", SourceKind::Color { rgb: 0x0F172A }, canvas));
        demo.scenes.push(second);
        for (i, url) in rtmp.iter().enumerate() {
            if let Some(dest) = demo.destinations.get_mut(i) {
                dest.server = (*url).clone();
                dest.key = "selftest".into();
                dest.enabled = true;
            }
        }
        demo.output.record_dir = config.output.record_dir.clone();
        return match demo.save() {
            Ok(()) => {
                println!("perfil escrito en {}", Config::path().display());
                0
            }
            Err(e) => {
                eprintln!("FALLO: {e}");
                1
            }
        };
    }
    if args.iter().any(|a| a == "--probe") {
        return probe_platforms();
    }
    if args.iter().any(|a| a == "--list") {
        use crate::engine::devices;
        println!("permiso de pantalla: {}", devices::screen_permission());
        println!("contenido: {:#?}", devices::list_shareable());
        println!("cámaras: {:?}", devices::list_cameras());
        println!("micrófonos: {:?}", devices::list_microphones());
        #[cfg(not(target_os = "macos"))]
        {
            println!("hardware de vídeo:");
            for line in platform::hw::report_blocking().summary() {
                println!("  {line}");
            }
        }
        return 0;
    }
    if args.iter().any(|a| a == "--display") {
        // La pantalla pedida o la primera que ofrezca ScreenCaptureKit (puede no
        // estar la principal: dormida o apagada).
        use crate::engine::devices;
        let display_id = args.iter().position(|a| a == "--display-id").and_then(|i| args.get(i + 1)?.parse().ok())
            .or_else(|| devices::list_shareable().displays.first().map(|d| d.id))
            .unwrap_or_else(devices::main_display_id);
        let display = SourceKind::Display { display_id, show_cursor: true, uuid: None };
        let mut src = Source::new("Pantalla", display, canvas);
        (src.x, src.y, src.w, src.h) = (320.0, 180.0, 640.0, 360.0);
        scene.sources.push(src);
        config.audio.system_enabled = true;
    }
    if let Some(id) = args.iter().position(|a| a == "--window").and_then(|i| args.get(i + 1)) {
        let window = SourceKind::Window { window_id: id.parse().unwrap_or(0), title: String::new() };
        let mut src = Source::new("Ventana", window, canvas);
        if window_full {
            scene.sources.clear();
            config.output.record_codec = crate::config::RecordCodec::H264;
        } else {
            (src.x, src.y, src.w, src.h) = (320.0, 240.0, 900.0, 440.0);
        }
        scene.sources.push(src);
    }
    let value_of = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    if args.iter().any(|a| a == "--camera") {
        let device_id = value_of("--camera-id").unwrap_or_default();
        scene.sources.push(Source::new("Cámara", SourceKind::Camera { device_id }, canvas));
    }
    if let Some(path) = value_of("--video") {
        // Vídeo en bucle en el cuadrante inferior derecho; su audio sustituye al tono de prueba.
        let mut src = Source::new("Vídeo", SourceKind::Video { path, looping: true, muted: false }, canvas);
        let (w, h) = (canvas.0 as f32, canvas.1 as f32);
        // --video-full: llena el lienzo (el banco de red necesita un vídeo que
        // ocupe todo el bitrate; una escena de colores planos casi no ocupa).
        (src.x, src.y, src.w, src.h) =
            if args.iter().any(|a| a == "--video-full") { (0.0, 0.0, w, h) } else { (w / 2.0, h / 2.0, w / 2.0, h / 2.0) };
        scene.sources.push(src);
    }
    if args.iter().any(|a| a == "--countdown") {
        // Cuenta atrás de 3 s que arranca ya: permite ver el cambio de texto cada segundo.
        let mut countdown = crate::config::Countdown { duration_secs: 3, ..Default::default() };
        countdown.style.prefix = "Empezamos en".into();
        countdown.style.end_text = "¡Empezamos!".into();
        countdown.start(crate::config::now_ms());
        let mut src = Source::new("Cuenta atrás", SourceKind::Countdown(countdown.clone()), canvas);
        if let Some((w, h)) = crate::engine::compositor::countdown_size(&countdown) {
            let (cw, ch) = (canvas.0 as f32, canvas.1 as f32);
            src.set_rect((((cw - w) / 2.).round(), ((ch - h) / 2.).round(), w, h));
        }
        scene.sources.push(src);
    }
    if let Some(url) = value_of("--browser") {
        let mut browser = crate::config::BrowserSource { url, width: 1280, height: 720, ..Default::default() };
        if let Some(fps) = value_of("--browser-fps").and_then(|v| v.parse().ok()) {
            browser.fps = fps;
        }
        scene.sources.push(Source::new("Navegador", SourceKind::Browser(browser), canvas));
    }
    let chat_ms: Option<u64> = value_of("--chat").and_then(|v| v.parse().ok());
    if chat_ms.is_some() {
        scene.sources.push(Source::new("Chat", SourceKind::ChatFeed(Default::default()), canvas));
    }
    // Efectos sobre la cámara o el vídeo: círculo con borde y sombra, y quitar el fondo.
    for source in scene.sources.iter_mut().filter(|s| s.kind.supports_background_removal()) {
        if args.iter().any(|a| a == "--effects") {
            source.effects.mask = crate::config::Mask::Circle;
            source.effects.border_width = 8.0;
            source.effects.border_rgb = 0x7C6CFF;
            source.effects.shadow = true;
        }
        source.effects.remove_background = args.iter().any(|a| a == "--remove-bg");
    }
    if args.iter().any(|a| a == "--system-audio") {
        config.audio.system_enabled = true;
    }
    if let Some(app) = value_of("--app") {
        config.audio.system_enabled = true;
        config.audio.apps.push(crate::config::AppAudio { id: 1, name: app.clone(), app, ..Default::default() });
    }
    let captures_output = args.iter().any(|a| a == "--system-audio" || a == "--app");
    if args.iter().any(|a| a == "--mic") {
        config.audio.mic_enabled = true;
        config.audio.mic_device = value_of("--mic-id");
    }
    if args.iter().any(|a| a == "--vertical") {
        config.vertical.enabled = true;
        config.vertical.width = height;
        config.vertical.height = width;
        config.vertical.bitrate_kbps = kbps;
    }
    if window_full && !matches!(scene.sources.as_slice(), [Source { kind: SourceKind::Window { window_id, .. }, .. }] if *window_id != 0) {
        eprintln!("FALLO: --window-full requiere un identificador de ventana válido y ninguna otra fuente de vídeo");
        return 1;
    }
    config.active_scene = scene.id;
    config.scenes = vec![scene];
    config.ensure_vertical_layouts();

    config.destinations.clear();
    for (i, url) in rtmp.iter().enumerate() {
        let mut dest = Destination::new(Platform::Custom);
        dest.name = format!("Destino {}", i + 1);
        dest.server = (*url).clone();
        dest.key = "selftest".into();
        dest.enabled = true;
        // Con --vertical, el último destino recibe el lienzo vertical.
        if config.vertical.enabled && i + 1 == rtmp.len() {
            dest.canvas = crate::config::Canvas::Vertical;
        }
        config.destinations.push(dest);
    }
    if args.iter().any(|a| a == "--twitch-test") {
        match twitch_test_destination(&Config::load()) {
            Some(dest) => config.destinations = vec![dest],
            None => {
                eprintln!("FALLO: no hay un Twitch con clave en la configuración");
                return 1;
            }
        }
    }
    if let Some(kbps) = value_of("--kbps").and_then(|v| v.parse().ok()) {
        config.output.video_bitrate_kbps = kbps;
    }
    if args.iter().any(|a| a == "--fixed-bitrate") {
        config.output.dynamic_bitrate = false;
    }
    let switch_window = if let Some(value) = value_of("--switch-window") {
        let current = match config.scenes[0].sources.as_slice() {
            [Source { kind: SourceKind::Window { window_id, .. }, .. }] => Some(*window_id),
            _ => None,
        };
        let target = value.parse::<u32>().ok().filter(|&id| id != 0 && Some(id) != current);
        if !cfg!(windows) || !window_full || !config.destinations.is_empty() || target.is_none() {
            eprintln!("FALLO: --switch-window requiere otra ventana, --window-full y sólo grabación local en Windows");
            return 1;
        }
        target
    } else {
        None
    };
    let snapshot = value_of("--snapshot");
    let preview_canvas =
        if config.vertical.enabled && args.iter().any(|a| a == "--preview-vertical") { crate::config::Canvas::Vertical } else { crate::config::Canvas::Main };

    // --perf: banco de rendimiento (tiempos de cada imagen, CPU y memoria).
    let perf = args.iter().any(|a| a == "--perf");
    if perf {
        crate::engine::perf::collect();
    }
    let (engine, _preview_rx) = Engine::new(&config);
    engine.set_transition(config.transition);
    engine.set_preview_canvases(&[preview_canvas]);
    let size = config.canvas_size(preview_canvas);
    engine.set_preview_size(preview_canvas, size.0, size.1);
    if let Some(ms) = chat_ms.filter(|ms| *ms > 0) {
        let engine = engine.clone();
        std::thread::spawn(move || {
            let mut messages = std::collections::VecDeque::new();
            for key in 1..u64::MAX {
                let platform = if key % 2 == 0 { Platform::Twitch } else { Platform::YouTube };
                let text = format!("Mensaje número {key} {}", "del chat de prueba ".repeat(key as usize % 5));
                let content = crate::config::ChatHighlight { key, name: "espectador".into(), color: 0xFF8FB1, text, ..Default::default() };
                messages.push_back(crate::config::ChatMessage { platform, content });
                if messages.len() > 100 {
                    messages.pop_front();
                }
                engine.set_chat_messages(messages.iter().cloned().collect());
                std::thread::sleep(Duration::from_millis(ms));
            }
        });
    }
    // Señal de audio de prueba: tono de 440 Hz.
    let mic = engine.mixer().mic.clone();
    let tone = !config.audio.mic_enabled && value_of("--video").is_none() && !captures_output;
    std::thread::spawn(move || {
        if !tone {
            return;
        }
        let mut n = 0u64;
        loop {
            let block: Vec<f32> = (0..480)
                .map(|i| (((n + i) as f32 / 48000.0) * 440.0 * std::f32::consts::TAU).sin() * 0.3)
                .collect();
            n += 480;
            mic.push_interleaved(&block, 1, None);
            std::thread::sleep(Duration::from_millis(10));
        }
    });

    // Con el preview ya a la vista, como en la app.
    engine.preview_seen();
    std::thread::sleep(Duration::from_millis(300));
    if chat_ms.is_some() && let Some(path) = value_of("--snapshot") {
        save_png(engine.preview_frame(preview_canvas), &path.replace(".png", "-antes.png"));
    }
    let path = match engine.start_record(&config) {
        Ok(path) => path,
        Err(e) => {
            eprintln!("FALLO start_record: {e:#}");
            return 1;
        }
    };
    // --late-vertical: el destino vertical se suma a un tercio de la prueba y se
    // quita a dos tercios, con la emisión en marcha (como el interruptor de la app).
    let late = args.iter().any(|a| a == "--late-vertical") && config.vertical.enabled && config.destinations.len() > 1;
    let late_dest = late.then(|| config.destinations.last().cloned()).flatten();
    if let Some(dest) = &late_dest {
        config.destinations.last_mut().unwrap().enabled = false;
        println!("destino tardío: {}", dest.name);
    }
    if !config.destinations.is_empty()
        && let Err(e) = engine.start_stream(&config) {
            eprintln!("FALLO start_stream: {e:#}");
            return 1;
        }
    let resync = args.iter().any(|a| a == "--resync");
    let transition = args.iter().any(|a| a == "--transition");
    let mut bench = PerfRun::default();
    for i in 0..secs {
        for _ in 0..10 {
            // Mantiene vivo el preview (en la app lo marca la ventana al pintarse).
            engine.preview_seen();
            std::thread::sleep(Duration::from_millis(100));
        }
        // Como la interfaz cada segundo: reabre cámaras y micro caídos o colgados.
        engine.check_audio_devices();
        if resync && (i + 1 == secs / 3 || i + 1 == secs * 2 / 3) {
            if !engine.resync_stream() {
                eprintln!("FALLO: ningún destino conectado para resincronizar");
                return 1;
            }
            println!("t={}s resincronización solicitada", i + 1);
        }
        // A mitad de prueba se cambia la escena para verificar la recomposición en vivo.
        if let Some(next) = switch_window && i == secs / 2
            && let SourceKind::Window { window_id, .. } = &mut config.scenes[0].sources[0].kind
        {
            *window_id = next;
            engine.set_scene(&config.scenes[0]);
            println!("t={}s cambio de ventana local a {next}", i + 1);
        }
        if !window_full && i == secs / 2 {
            let mut scene = config.scenes[0].clone();
            scene.sources[0].kind = SourceKind::Color { rgb: 0x166534 };
            if transition {
                // Otra escena: el cambio pasa por la transición (fundido de 300 ms).
                scene.id = crate::config::new_id();
                engine.set_scene(&scene);
                std::thread::sleep(Duration::from_millis(150));
                println!("en transición: {}", engine.in_transition());
                if let Some(path) = &snapshot {
                    let path = path.replace(".png", "-transicion.png");
                    save_png(engine.preview_frame(preview_canvas), &path);
                }
            } else {
                engine.set_scene(&scene);
            }
        }
        if let Some(dest) = &late_dest {
            if i == secs / 3 {
                match engine.add_destination(dest, &config) {
                    Ok(()) => println!("t={}s + {} (en directo)", i + 1, dest.name),
                    Err(e) => {
                        eprintln!("FALLO add_destination: {e:#}");
                        return 1;
                    }
                }
            }
            if i == secs * 2 / 3 {
                engine.remove_destination(dest.id);
                println!("t={}s − {} (en directo)", i + 1, dest.name);
            }
        }
        let s = engine.stats();
        let levels = engine.levels();
        println!(
            "t={}s audio: mic={:.3}{} sistema={:.3}{}",
            i + 1,
            levels.mic.0.max(levels.mic.1),
            if levels.mic_live { "" } else { " (sin señal)" },
            levels.system.0.max(levels.system.1),
            if levels.system_live { "" } else { " (sin señal)" },
        );
        println!(
            "t={}s fps={:.1} codificados={} retrasados={} kbps={} cpu={:.1}% mem={:.0}MB grab={}KB destinos={:?}",
            i + 1,
            s.render_fps,
            s.frames_encoded,
            s.frames_lagged,
            s.total_kbps,
            s.cpu_percent,
            s.mem_mb,
            s.record_bytes / 1024,
            s.dests.iter().map(|d| (d.state.clone(), d.kbps, d.dropped_frames)).collect::<Vec<_>>()
        );
        if late_dest.is_some() {
            println!("t={}s lienzos={:?}", i + 1, s.bitrates.iter().map(|b| b.canvas).collect::<Vec<_>>());
        }
        if perf {
            bench.second(i + 1, &s);
        }
    }
    if perf {
        bench.report(&engine.stats());
    }
    let preview = engine.preview_frame(preview_canvas).map(|p| (p.width(), p.height()));
    println!("preview={preview:?} bitrates={:?}", engine.stats().bitrates);
    let health = engine.frame_health(&config.scenes[0]);
    println!("estado de las fuentes: {health:?}");
    if let Some(path) = &snapshot {
        save_png(engine.preview_frame(preview_canvas), path);
    }
    engine.stop_stream();
    engine.stop_record();
    engine.wait_for_outputs();
    let s = engine.stats();
    if let Some(err) = s.record_error {
        eprintln!("FALLO grabación: {err}");
        return 1;
    }
    println!("ARCHIVO {}", path.display());
    0
}

/// Los primeros segundos (abrir codificadores, decodificar, conectar) no cuentan.
const PERF_WARMUP_SECS: u64 = 5;

/// Lo que acumula `--perf` segundo a segundo tras el arranque.
#[derive(Default)]
struct PerfRun {
    cpu: Vec<f32>,
    mem_max_mb: f32,
    lagged_at_start: u64,
    threads_at_start: Vec<(String, u64)>,
    started: Option<std::time::Instant>,
}

impl PerfRun {
    fn second(&mut self, t: u64, s: &crate::engine::Stats) {
        if t == PERF_WARMUP_SECS {
            crate::engine::perf::take();
            self.lagged_at_start = s.frames_lagged;
            self.threads_at_start = thread_cpu_ticks();
            self.started = Some(std::time::Instant::now());
        } else if t > PERF_WARMUP_SECS {
            self.cpu.push(s.cpu_percent);
            self.mem_max_mb = self.mem_max_mb.max(s.mem_mb);
        }
    }

    /// Una línea que se puede comparar entre versiones (y entre sistemas).
    fn report(&self, s: &crate::engine::Stats) {
        let Some(started) = self.started else {
            println!("RENDIMIENTO sin datos: hacen falta más de {PERF_WARMUP_SECS} s (--secs)");
            return;
        };
        let frames = crate::engine::perf::take();
        let mut cpu = self.cpu.clone();
        cpu.sort_by(f32::total_cmp);
        let cpu_avg = cpu.iter().sum::<f32>() / cpu.len().max(1) as f32;
        let cpu_p95 = cpu.get((cpu.len() * 95).div_ceil(100).saturating_sub(1)).copied().unwrap_or(0.0);
        let encoders: Vec<String> = s
            .encoders
            .iter()
            .map(|e| format!("{:?}{}", e.kind, match e.hardware { Some(true) => "/gpu", Some(false) => "/cpu", None => "" }))
            .collect();
        match crate::engine::perf::summarize(&frames) {
            Some(f) => println!(
                "RENDIMIENTO codificadores={encoders:?} imágenes={} vuelta_p50={:.2} p95={:.2} p99={:.2} max={:.2} ms programa_p95={:.2} ms tarde={:.2}% retrasados={} cpu_media={cpu_avg:.1}% cpu_p95={cpu_p95:.1}% mem_max={:.0}MB",
                f.frames,
                f.p50_ms,
                f.p95_ms,
                f.p99_ms,
                f.max_ms,
                f.program_p95_ms,
                f.late_percent,
                s.frames_lagged.saturating_sub(self.lagged_at_start),
                self.mem_max_mb,
            ),
            None => println!("RENDIMIENTO sin imágenes compuestas"),
        }
        // CPU de cada hilo (% de un núcleo), de más a menos.
        let secs = started.elapsed().as_secs_f32().max(0.001);
        let mut threads: Vec<(String, f32)> = thread_cpu_ticks()
            .into_iter()
            .map(|(name, ticks)| {
                let before = self.threads_at_start.iter().find(|(n, _)| *n == name).map_or(0, |(_, t)| *t);
                (name, ticks.saturating_sub(before) as f32 / CLOCK_TICKS / secs * 100.0)
            })
            .filter(|(_, pct)| *pct >= 0.5)
            .collect();
        threads.sort_by(|a, b| b.1.total_cmp(&a.1));
        if threads.is_empty() {
            println!("RENDIMIENTO por hilo: no disponible en este sistema");
        } else {
            let list: Vec<String> = threads.iter().take(10).map(|(n, p)| format!("{n}={p:.1}%")).collect();
            println!("RENDIMIENTO por hilo: {}", list.join(" "));
        }
    }
}

/// Ticks de reloj del núcleo por segundo (`USER_HZ`: 100 en todo Linux de escritorio).
const CLOCK_TICKS: f32 = 100.0;

/// CPU usada por cada nombre de hilo de este proceso (los del mismo nombre se suman).
#[cfg(target_os = "linux")]
fn thread_cpu_ticks() -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = Vec::new();
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return out };
    for task in tasks.flatten() {
        let Ok(stat) = std::fs::read_to_string(task.path().join("stat")) else { continue };
        if let Some((name, ticks)) = parse_thread_stat(&stat) {
            match out.iter_mut().find(|(n, _)| *n == name) {
                Some((_, total)) => *total += ticks,
                None => out.push((name, ticks)),
            }
        }
    }
    out
}

#[cfg(not(target_os = "linux"))]
fn thread_cpu_ticks() -> Vec<(String, u64)> {
    Vec::new()
}

/// Nombre y utime+stime de una línea de `/proc/<pid>/task/<tid>/stat`. El
/// nombre va entre paréntesis y puede llevar espacios o paréntesis.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_thread_stat(stat: &str) -> Option<(String, u64)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let name = stat.get(open + 1..close)?.to_string();
    // Tras el nombre: estado (campo 3) … utime (14) y stime (15).
    let fields: Vec<&str> = stat.get(close + 2..)?.split(' ').collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some((name, utime + stime))
}

#[cfg(test)]
mod perf_tests {
    #[test]
    fn a_thread_stat_line_gives_its_name_and_cpu() {
        let line = "4242 (midulive (gpu)) S 1 2 3 4 5 6 7 8 9 10 150 25 0 0 20 0 1 0 100 0 0";
        assert_eq!(super::parse_thread_stat(line), Some(("midulive (gpu)".into(), 175)));
        assert_eq!(super::parse_thread_stat("sin paréntesis"), None);
    }
}

/// Guarda un frame (NV12 o BGRA) como PNG.
fn save_png(frame: Option<crate::engine::sys::PixelBuffer>, path: &str) {
    let Some(frame) = frame else {
        eprintln!("sin frame para {path}");
        return;
    };
    platform::autoreleasepool(|| {
        match platform::ci::write_png(&frame, path) {
            Ok(()) => println!("PNG {path}"),
            Err(e) => eprintln!("no se pudo guardar {path}: {e}"),
        }
    });
}

/// El Twitch guardado, forzado a modo prueba: nunca sale en directo. `None` si
/// no hay clave o si la marca de prueba no llegaría a Twitch.
fn twitch_test_destination(saved: &Config) -> Option<Destination> {
    let mut dest = saved.destinations.iter().find(|d| d.platform == Platform::Twitch && d.is_configured())?.clone();
    dest.name = "Twitch (prueba)".into();
    dest.enabled = true;
    dest.enhanced = false;
    dest.enhanced_vertical = false;
    dest.canvas = crate::config::Canvas::Main;
    dest.bandwidth_test = true;
    dest.for_stream().key.split(['?', '&']).any(|p| p == "bandwidthtest=true").then_some(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_twitch_test_never_goes_live() {
        let mut saved = Config::default();
        saved.destinations.clear();
        assert!(twitch_test_destination(&saved).is_none(), "sin Twitch");
        let mut twitch = Destination::new(Platform::Twitch);
        twitch.enhanced = true;
        saved.destinations.push(twitch);
        assert!(twitch_test_destination(&saved).is_none(), "sin clave");
        for (key, ok) in [("live_x", true), ("live_x?a=1", true), ("live_x?bandwidthtest=false", false)] {
            saved.destinations[0].key = key.into();
            let dest = twitch_test_destination(&saved);
            assert_eq!(dest.is_some(), ok, "{key}");
            assert!(dest.is_none_or(|d| d.test_mode() && !d.enhanced && d.for_stream().key.ends_with("bandwidthtest=true")));
        }
    }
}

fn value_of_arg(args: &[String], flag: &str) -> Option<String> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned()
}

/// Sonda de conectividad: abre una sesión RTMP(S) real contra el servidor de ingesta
/// por defecto de cada plataforma con una clave inventada. No envía audio ni vídeo.
/// Sirve para comprobar DNS, TLS, handshake RTMP y el comando `connect`.
fn probe_platforms() -> i32 {
    use crate::engine::rtmp::RtmpClient;
    let mut failures = 0;
    for platform in Platform::ALL {
        let server = platform.default_server();
        if server.is_empty() {
            println!("{:<10} (sin servidor por defecto: lo indica la propia plataforma)", platform.label());
            continue;
        }
        let started = std::time::Instant::now();
        let outcome = match RtmpClient::connect(server, "midulive-probe-clave-invalida", false) {
            Ok(client) => {
                client.close();
                "OK    sesión RTMP completa; el servidor aceptó `publish` (valida la clave al recibir vídeo)".to_string()
            }
            Err(e) => {
                let text = format!("{e:#}");
                // Llegar hasta `publish` y que rechace la clave inventada es el resultado esperado.
                if text.contains("rechazó la publicación") {
                    format!("OK    handshake y `connect` correctos; clave inventada rechazada ({text})")
                } else {
                    failures += 1;
                    format!("FALLO {text}")
                }
            }
        };
        println!("{:<10} {server}\n           {outcome} [{} ms]", platform.label(), started.elapsed().as_millis());
    }
    (failures > 0) as i32
}
