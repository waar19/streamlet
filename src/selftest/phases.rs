//! Diagnóstico local por etapas. No carga cuentas ni abre destinos de red.

use super::value_of_arg;
use crate::config::{Canvas, Config, RecordCodec, RecordQuality, Scene, Source, SourceKind};
use crate::engine::Engine;
use platform::process::window_timing;
use std::time::{Duration, Instant};

struct Run {
    window: u32,
    seconds: u64,
}

impl Run {
    fn mark(&self, name: &str) {
        let (qpc, focused, idle) = window_timing(self.window);
        log::info!("FASE {name} qpc={qpc} foco={focused} inactividad_ms={idle:?}");
    }

    fn measure(&self, name: &str, engine: Option<&Engine>, visible: bool) {
        self.mark(name);
        let start = Instant::now();
        let mut last = start;
        let mut cpu = platform::process::cpu_time_secs();
        let mut encoded = engine.map_or(0, |e| e.stats().frames_encoded);
        for second in 1..=self.seconds {
            let mut focused = 0;
            for tick in 0..10 {
                if let Some(e) = engine.filter(|_| visible) {
                    e.preview_seen();
                }
                focused += u32::from(window_timing(self.window).1);
                let deadline = Duration::from_millis(((second - 1) * 10 + tick + 1) * 100);
                std::thread::sleep(deadline.saturating_sub(start.elapsed()));
            }
            let (qpc, _, idle) = window_timing(self.window);
            let now = Instant::now();
            let dt = now.duration_since(last).as_secs_f64();
            let current = platform::process::cpu_time_secs();
            let load = (current - cpu) * 100.0 / dt;
            let mb = platform::process::phys_footprint().unwrap_or(0) / (1024 * 1024);
            let private = platform::process::private_bytes().map(|v| v / 1_048_576);
            let pressure = platform::gpu_monitor::under_pressure();
            let stats = engine.map(Engine::stats).unwrap_or_default();
            let fps = stats.frames_encoded.saturating_sub(encoded) as f64 / dt;
            let preview = engine.is_some_and(Engine::preview_visible);
            let direct_preview = engine
                .and_then(|e| e.preview_frame(Canvas::Main))
                .is_some_and(|frame| frame.window_preview_size().is_some());
            let (shared, generation) = engine
                .and_then(|e| e.window_sample(self.window))
                .unwrap_or_default();
            let levels = engine.map(Engine::levels).unwrap_or_default();
            let peak = levels.system.0.max(levels.system.1);
            for d in &stats.gpu.devices {
                if let Some(own) = d.process {
                    log::info!(
                        "GPU_PROCESO {name} t={second} id={} render={:.4} encode={:.4} copy={:.4} W_totales={:?} temperatura={:?} estado={:?}",
                        d.pci, own.render, own.encode, own.copy, d.power_w, d.temperature, d.thermal
                    );
                }
            }
            let gpu = stats
                .gpu
                .devices
                .iter()
                .map(|d| (d.pci.as_str(), d.utilization, d.encoder, d.temperature, d.clock_mhz, d.thermal))
                .collect::<Vec<_>>();
            log::info!(
                "MUESTRA {name} t={second} qpc={qpc} foco={focused}/10 inactividad_ms={idle:?} preview={preview} compartida={shared} generación={generation} sistema={peak:.3} CPU={load:.1}% RAM={mb}MiB privada_MiB={private:?} compositor={:.1} salida={fps:.1} descartes={} descartes_grabador={} presión={pressure} GPU_3D_ENC_C_MHz_térmica={gpu:?} previa_directa={direct_preview}",
                stats.render_fps,
                stats.frames_dropped,
                stats.record_dropped
            );
            encoded = stats.frames_encoded;
            last = now;
            cpu = current;
        }
    }
}

pub fn window_phases(args: &[String]) -> i32 {
    let Some(window) = value_of_arg(args, "--window")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|id| *id != 0)
    else {
        eprintln!("FALLO: indica --window HWND para el diagnóstico local");
        return 1;
    };
    let Ok(seconds @ 5..=300) = value_of_arg(args, "--secs")
        .as_deref()
        .unwrap_or("20")
        .parse::<u64>()
    else {
        eprintln!("FALLO: --secs debe estar entre 5 y 300 por etapa");
        return 1;
    };
    if args
        .iter()
        .any(|a| a.starts_with("rtmp") || matches!(a.as_str(), "--twitch-test" | "--mic" | "--app"))
    {
        eprintln!("FALLO: --window-phases sólo admite grabación local y audio de salida opcional");
        return 1;
    }
    // Una grabación larga no necesita alargar también las cinco fases de control.
    let record_seconds = match value_of_arg(args, "--record-secs") {
        None => seconds,
        Some(s) => match s.parse::<u64>() {
            Ok(n @ 5..=300) => n,
            _ => {
                eprintln!("FALLO: --record-secs debe estar entre 5 y 300 por etapa");
                return 1;
            }
        },
    };
    let common = std::env::var_os("STREAMLET_DIRECT_VIDEO").is_some_and(|v| v == "0");
    let fallback = args.iter().any(|a| a == "--ram-fallback");
    if common && fallback {
        eprintln!("FALLO: --ram-fallback necesita empezar en la ruta directa");
        return 1;
    }
    let scaled = args.iter().any(|a| a == "--scaled-480p");
    let hd = args.iter().any(|a| a == "--720p60");
    let full_hd = args.iter().any(|a| a == "--1080p60");
    if (hd && full_hd) || (scaled && (hd || full_hd)) {
        eprintln!("FALLO: selecciona un único perfil de vídeo");
        return 1;
    }
    let canvas = if hd { (1280, 720) } else { (1920, 1080) };
    let run = Run { window, seconds };
    // Engine::stats inicia el monitor de GPU y éste solicita el informe
    // de hardware. No crear el motor hasta medir el sondeo por separado.
    run.measure("proceso", None, false);
    run.mark("inicio-sondeo");
    platform::hw::start();
    run.measure("sondeo", None, false);
    if platform::hw::report().is_none() {
        log::warn!("El informe de hardware sigue pendiente al abrir el motor");
    }

    let mut cfg = Config::default();
    cfg.destinations.clear();
    cfg.audio.mic_enabled = false;
    cfg.audio.system_enabled = false;
    cfg.vertical.enabled = false;
    (cfg.video.width, cfg.video.height) = canvas;
    cfg.video.fps = 60;
    cfg.output.record_codec = RecordCodec::H264;
    if hd || full_hd {
        cfg.output.auto_quality = false;
        cfg.output.video_bitrate_kbps = if hd { 4500 } else { 6000 };
        cfg.output.record_quality = RecordQuality::SameAsStream;
    }
    if scaled {
        cfg.video.fps = 30;
        cfg.output.record_quality = RecordQuality::SameAsStream;
        cfg.network.upload_kbps = Some(1744);
        let plan = cfg.stream_plan();
        log::info!("Plan de diagnóstico local {plan:?}");
        if (plan.width, plan.height, plan.fps, plan.video_kbps) != (854, 480, 30, 1000) {
            eprintln!("FALLO: plan de 480p inesperado {plan:?}");
            return 1;
        }
    }
    cfg.output.record_dir = std::env::temp_dir()
        .join("midulive-selftest")
        .to_string_lossy()
        .into_owned();
    let scene = Scene::new("Diagnóstico local");
    cfg.active_scene = scene.id;
    cfg.scenes = vec![scene];
    run.mark("inicio-motor");
    let (engine, _preview) = Engine::new(&cfg);
    engine.set_preview_size(Canvas::Main, 960, 540);
    engine.set_background_preview(true);
    run.measure("motor-sin-fuente", Some(&engine), true);

    let kind = SourceKind::Window {
        window_id: window,
        title: String::new(),
    };
    cfg.scenes[0]
        .sources
        .push(Source::new("Ventana", kind, canvas));
    cfg.audio.system_enabled = args.iter().any(|a| a == "--system-audio");
    run.mark("inicio-captura");
    engine.set_scenes(&cfg.scenes);
    engine.set_scene(&cfg.scenes[0]);
    engine.apply_audio(&cfg.audio);
    run.measure("solo-previa", Some(&engine), true);
    if !matches!(engine.window_sample(window), Some((_, 1..))) {
        eprintln!("FALLO: Windows no entregó ninguna imagen de la ventana");
        engine.shutdown();
        return 1;
    }

    let recording = Run { window, seconds: record_seconds };
    let trace = args
        .iter()
        .any(|a| a == "--timing-tsv")
        .then(|| platform::video_encode::FrameTrace::begin(record_seconds * if fallback { 3 } else { 2 }));
    run.mark("inicio-grabacion");
    let path = match engine.start_record(&cfg) {
        Ok(path) => path,
        Err(e) => {
            eprintln!("FALLO start_record: {e:#}");
            engine.shutdown();
            return 1;
        }
    };
    recording.measure("grabando-con-previa", Some(&engine), true);
    recording.measure("grabando-sin-previa", Some(&engine), false);
    let shared = matches!(engine.window_sample(window), Some((true, _)));
    let mut fallback_ok = true;
    if fallback {
        // Una segunda capa visible hace incompatible la salida directa.
        let mut mark = Source::new("Marca", SourceKind::Color { rgb: 0x00cc88 }, canvas);
        (mark.w, mark.h) = (48.0, 48.0);
        cfg.scenes[0].sources.push(mark);
        let before = engine.stats().frames_encoded;
        run.mark("inicio-respaldo");
        engine.set_scene(&cfg.scenes[0]);
        recording.measure("respaldo-ram", Some(&engine), false);
        fallback_ok = matches!(engine.window_sample(window), Some((false, _)))
            && engine.stats().frames_encoded > before;
        cfg.scenes[0].sources.pop();
        engine.set_scene(&cfg.scenes[0]);
    }
    run.mark("fin-grabacion");
    let final_stats = engine.stats();
    engine.stop_record();
    engine.wait_for_outputs();
    let generation = engine.window_sample(window).map_or(0, |(_, n)| n);
    run.measure("previa-restaurada", Some(&engine), true);
    let restored = matches!(engine.window_sample(window), Some((false, n)) if n > generation)
        && engine.preview_frame(Canvas::Main).is_some();
    let error = engine.stats().record_error;
    engine.shutdown();
    if let Some(trace) = trace {
        let timing = path.with_extension("timing.tsv");
        if let Err(e) = trace.save(&timing) {
            eprintln!("FALLO al guardar la traza: {e}");
            return 1;
        }
        println!("TIEMPOS {}", timing.display());
    }
    if let Some(err) = error {
        eprintln!("FALLO grabación: {err}");
        return 1;
    }
    if final_stats.frames_encoded == 0 || !path.is_file() {
        eprintln!("FALLO: no se generó una grabación con imágenes");
        return 1;
    }
    println!("ARCHIVO {}", path.display());
    if final_stats.record_dropped != 0 {
        eprintln!(
            "FALLO: el grabador descartó {} paquetes",
            final_stats.record_dropped
        );
        return 1;
    }
    if shared == common || !fallback_ok || !restored {
        eprintln!(
            "FALLO: captura compartida={shared}, respaldo={fallback_ok}, previa restaurada={restored}"
        );
        return 1;
    }
    0
}
