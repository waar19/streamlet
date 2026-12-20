//! Prueba aislada de composición Direct3D11 y NVENC. Ver docs/WINDOWS-PERFORMANCE.md.

#[cfg(not(windows))]
fn main() {
    eprintln!("Este banco necesita Windows y Direct3D11.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    if let Err(error) = windows::run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod windows {
    use gst::prelude::*;
    use gstreamer as gst;
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant, SystemTime};

    const DEVICE_CONTEXT: &str = "gst.d3d11.device.handle";
    const INPUT_CAPS: &str = "video/x-raw(memory:D3D11Memory),format=BGRA";

    #[derive(Default)]
    struct OutputStats {
        frames: AtomicU64,
        bytes: AtomicU64,
        missing_pts: AtomicU64,
        headers_without_pts: AtomicU64,
    }

    struct Options {
        ram: bool,
        adapter: i32,
        frames: u32,
        window: Option<u64>,
        telemetry: Option<String>,
        recording: Option<String>,
    }

    impl Options {
        fn parse() -> Result<Self, String> {
            let mut args = std::env::args().skip(1);
            let ram = match args.next().as_deref() {
                Some("gpu") => false,
                Some("ram") => true,
                _ => {
                    return Err(
                        "Uso: bench_d3d11 gpu|ram [--adapter=N] [--frames=N] [--window=HWND] [--telemetry=archivo.jsonl] [--record=archivo.mp4]"
                            .into(),
                    );
                }
            };
            let mut options = Self {
                ram,
                adapter: -1,
                frames: 600,
                window: None,
                telemetry: None,
                recording: None,
            };
            for arg in args {
                let (key, value) = arg
                    .split_once('=')
                    .ok_or_else(|| format!("Falta el valor de {arg}"))?;
                let invalid = || format!("Valor inválido para {key}");
                match key {
                    "--adapter" => options.adapter = value.parse().map_err(|_| invalid())?,
                    "--frames" => options.frames = value.parse().map_err(|_| invalid())?,
                    "--window" => options.window = Some(value.parse().map_err(|_| invalid())?),
                    "--telemetry" if !value.is_empty() => options.telemetry = Some(value.into()),
                    "--record" if !value.is_empty() => options.recording = Some(value.into()),
                    _ => return Err(format!("Opción desconocida: {key}")),
                }
            }
            if options.adapter < -1
                || !(1..=3600).contains(&options.frames)
                || options.window == Some(0)
            {
                return Err(
                    "Indica un adaptador válido, entre 1 y 3600 cuadros y un HWND positivo.".into(),
                );
            }
            Ok(options)
        }

        fn pipeline(&self) -> String {
            let adapter = self.adapter;
            let frames = self.frames;
            let source = match self.window {
                Some(hwnd) => format!(
                    "d3d11screencapturesrc name=source capture-api=wgc window-handle={hwnd} adapter={adapter} show-cursor=false"
                ),
                None => format!(
                    "d3d11testsrc name=source pattern=ball adapter={adapter} num-buffers={frames}"
                ),
            };
            let source_size = if self.window.is_some() {
                ""
            } else {
                ",width=1920,height=1080"
            };
            let live = self.window.is_some();
            let limit = if live {
                format!("identity eos-after={} ! ", frames + 1)
            } else {
                String::new()
            };
            let overlay_limit = if live {
                String::new()
            } else {
                format!("num-buffers={frames}")
            };
            let roundtrip = if self.ram {
                "d3d11download ! video/x-raw,format=NV12 ! d3d11upload ! video/x-raw(memory:D3D11Memory),format=NV12 ! "
            } else {
                ""
            };
            // NVENC produce unidades AVC con PTS y codec_data. mp4mux las
            // acepta directamente; h264parse perdía un PTS con la fuente WGC.
            let output = if self.recording.is_some() {
                "video/x-h264,stream-format=avc,alignment=au ! identity name=encoded ! mp4mux ! filesink name=recording sync=false"
            } else {
                "h264parse ! video/x-h264,alignment=au ! identity name=encoded ! fakesink sync=false"
            };
            format!(
                "d3d11compositor name=mix adapter={adapter} background=black \
                 sink_0::width=1920 sink_0::height=1080 sink_1::xpos=1540 sink_1::ypos=860 sink_1::alpha=0.75 \
                 ! video/x-raw(memory:D3D11Memory),format=NV12,width=1920,height=1080,framerate=60/1 \
                 ! {limit}{roundtrip}nvd3d11h264enc name=encoder bitrate=6000 gop-size=120 bframes=0 zerolatency=true \
                 ! {output} \
                 {source} ! {INPUT_CAPS},framerate=60/1{source_size} ! queue ! mix.sink_0 \
                 d3d11testsrc name=overlay adapter={adapter} pattern=smpte is-live={live} {overlay_limit} \
                 ! {INPUT_CAPS},width=320,height=180,framerate=60/1 ! queue ! mix.sink_1",
            )
        }
    }

    fn device_luid(element: &gst::Element) -> Option<i64> {
        let mut query = gst::query::Context::new(DEVICE_CONTEXT);
        let pad = element.static_pad("src")?;
        if !pad.query(&mut query) {
            return None;
        }
        let device = query
            .context()?
            .structure()
            .get::<gst::glib::Object>("device")
            .ok()?;
        device.find_property("adapter-luid")?;
        Some(device.property("adapter-luid"))
    }

    /// JSONL local, sin títulos de ventanas, endpoints ni contenido capturado.
    struct Telemetry {
        file: File,
        started: Instant,
        cpu: f64,
        mode: &'static str,
    }

    impl Telemetry {
        fn open(path: &str, mode: &'static str) -> Result<Self, String> {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|e| format!("No se pudo abrir la telemetría local: {e}"))?;
            Ok(Self {
                file,
                started: Instant::now(),
                cpu: platform::process::cpu_time_secs(),
                mode,
            })
        }

        fn event(&mut self, event: &str, counts: &OutputStats) -> Result<(), String> {
            let cpu = platform::process::cpu_time_secs() - self.cpu;
            let ram = platform::process::phys_footprint().map_or_else(
                || "null".into(),
                |bytes| format!("{:.1}", bytes as f64 / 1_048_576.0),
            );
            let unix_ms = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |time| time.as_millis());
            writeln!(self.file,
                r#"{{"event":"{}","mode":"{}","pid":{},"unix_ms":{},"elapsed_ms":{},"cpu_s":{:.3},"ram_mib":{},"encoded_frames":{},"encoded_bytes":{},"missing_output_pts":{}}}"#,
                event, self.mode, std::process::id(), unix_ms, self.started.elapsed().as_millis(), cpu, ram,
                counts.frames.load(Ordering::Relaxed), counts.bytes.load(Ordering::Relaxed), counts.missing_pts.load(Ordering::Relaxed),
            ).map_err(|e| format!("No se pudo escribir la telemetría local: {e}"))
        }
    }

    pub fn run() -> Result<(), String> {
        let options = Options::parse()?;
        let mode = if options.ram { "ram" } else { "gpu" };
        let counts = Arc::new(OutputStats::default());
        let mut telemetry = options
            .telemetry
            .as_deref()
            .map(|path| Telemetry::open(path, mode))
            .transpose()?;
        if let Some(log) = &mut telemetry {
            log.event("start", &counts)?;
        }
        gst::init().map_err(|e| e.to_string())?;
        let pipeline = gst::parse::launch(&options.pipeline())
            .map_err(|e| e.to_string())?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "No se pudo crear el pipeline")?;
        let element = |name| {
            pipeline
                .by_name(name)
                .ok_or_else(|| format!("Falta el elemento {name}"))
        };
        let partial = if let Some(path) = &options.recording {
            if std::path::Path::new(path).exists() {
                return Err(format!("Ya existe la grabación {path}"));
            }
            let partial = format!("{path}.partial");
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial)
                .map_err(|e| format!("No se pudo reservar el MP4 temporal: {e}"))?;
            element("recording")?.set_property("location", &partial);
            Some(partial)
        } else {
            None
        };
        let source = element("source")?;
        let overlay = element("overlay")?;
        let mix = element("mix")?;
        let encoder = element("encoder")?;
        let encoder_input = encoder
            .static_pad("sink")
            .ok_or("El codificador no tiene entrada")?;
        let missing_input_pts = Arc::new(AtomicU64::new(0));
        let missing = missing_input_pts.clone();
        encoder_input
            .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if info.buffer().is_some_and(|buffer| buffer.pts().is_none()) {
                    missing.fetch_add(1, Ordering::Relaxed);
                }
                gst::PadProbeReturn::Ok
            })
            .ok_or("No se pudo medir la entrada del codificador")?;
        let missing_encoder_pts = Arc::new(AtomicU64::new(0));
        let missing = missing_encoder_pts.clone();
        encoder
            .static_pad("src")
            .ok_or("El codificador no tiene salida")?
            .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if info.buffer().is_some_and(|buffer| buffer.pts().is_none()) {
                    missing.fetch_add(1, Ordering::Relaxed);
                }
                gst::PadProbeReturn::Ok
            })
            .ok_or("No se pudo medir la salida del codificador")?;
        let encoded = element("encoded")?
            .static_pad("sink")
            .ok_or("El contador necesita un pad de entrada")?;
        let output = counts.clone();
        encoded
            .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(buffer) = info.buffer() {
                    output.frames.fetch_add(1, Ordering::Relaxed);
                    output
                        .bytes
                        .fetch_add(buffer.size() as u64, Ordering::Relaxed);
                    if buffer.pts().is_none() {
                        output.missing_pts.fetch_add(1, Ordering::Relaxed);
                        if buffer.flags().contains(gst::BufferFlags::HEADER) {
                            output.headers_without_pts.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                gst::PadProbeReturn::Ok
            })
            .ok_or("No se pudo instalar el contador de salida")?;
        let bus = pipeline.bus().ok_or("El pipeline no tiene bus")?;
        let deadline = Duration::from_secs(30 + u64::from(options.frames) / 15);
        let cpu = platform::process::cpu_time_secs();
        let start = Instant::now();
        let result = (|| -> Result<(), String> {
            let start_state = pipeline.set_state(gst::State::Playing);
            let timeout = if start_state.is_ok() {
                deadline
            } else {
                Duration::from_secs(1)
            };
            let limit = Instant::now() + timeout;
            let message = loop {
                let left = limit.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(match start_state {
                        Ok(_) => "El pipeline agotó el tiempo de espera".into(),
                        Err(error) => format!("No se pudo iniciar el pipeline: {error}"),
                    });
                }
                let wait = if telemetry.is_some() {
                    left.min(Duration::from_secs(1))
                } else {
                    left
                };
                if let Some(message) = bus.timed_pop_filtered(
                    gst::ClockTime::from_nseconds(wait.as_nanos() as u64),
                    &[gst::MessageType::Eos, gst::MessageType::Error],
                ) {
                    break message;
                }
                if let Some(log) = &mut telemetry {
                    log.event("sample", &counts)?;
                }
            };
            let elapsed = start.elapsed().as_secs_f64();
            let cpu = platform::process::cpu_time_secs() - cpu;
            if let gst::MessageView::Error(error) = message.view() {
                return Err(format!(
                    "{}: {} ({:?})",
                    error.src().map(|s| s.path_string()).unwrap_or_default(),
                    error.error(),
                    error.debug()
                ));
            }
            let luid = encoder.property::<i64>("adapter-luid");
            let devices = [
                device_luid(&source),
                device_luid(&overlay),
                device_luid(&mix),
            ];
            let caps = encoder_input
                .current_caps()
                .ok_or("El codificador no negoció caps")?;
            let gpu_memory = caps
                .features(0)
                .is_some_and(|f| f.contains("memory:D3D11Memory"));
            let frames = counts.frames.load(Ordering::Relaxed);
            let bytes = counts.bytes.load(Ordering::Relaxed);
            if !gpu_memory
                || frames == 0
                || luid == 0
                || devices.iter().any(|&device| device != Some(luid))
            {
                return Err(format!(
                    "Ruta sin verificar: adaptadores={devices:?}, NVENC={luid}, superficie D3D11={gpu_memory}, cuadros={frames}"
                ));
            }
            let peak_ram = platform::process::peak_working_set().map_or_else(
                || "n/a".into(),
                |bytes| format!("{:.1}", bytes as f64 / 1_048_576.0),
            );
            let no_input_pts = missing_input_pts.load(Ordering::Relaxed);
            let no_encoder_pts = missing_encoder_pts.load(Ordering::Relaxed);
            let no_output_pts = counts.missing_pts.load(Ordering::Relaxed);
            let no_header_pts = counts.headers_without_pts.load(Ordering::Relaxed);
            println!(
                "mode={mode} adapter_luid={luid} frames={frames} bytes={bytes} wall_s={elapsed:.3} cpu_s={cpu:.3} fps={:.1} peak_ram_mib={peak_ram} missing_input_pts={no_input_pts} missing_encoder_pts={no_encoder_pts} missing_output_pts={no_output_pts} missing_header_pts={no_header_pts}",
                frames as f64 / elapsed
            );
            Ok(())
        })();
        let stop = pipeline
            .set_state(gst::State::Null)
            .map_err(|e| e.to_string());
        let result = result.and(stop.map(|_| ())).and_then(|()| {
            if let (Some(partial), Some(path)) = (&partial, &options.recording) {
                let from: Vec<u16> = partial.encode_utf16().chain([0]).collect();
                let to: Vec<u16> = path.encode_utf16().chain([0]).collect();
                // Ambos nombres están en el mismo directorio. MoveFileW
                // renombra el temporal sin reemplazar un archivo existente.
                // SAFETY: Los dos buffers UTF-16 terminan en NUL y viven durante la llamada.
                if unsafe {
                    windows_sys::Win32::Storage::FileSystem::MoveFileW(from.as_ptr(), to.as_ptr())
                } == 0
                {
                    let error = std::io::Error::last_os_error();
                    return Err(format!("No se pudo guardar {path}: {error}"));
                }
            }
            Ok(())
        });
        let final_event = if result.is_ok() { "finished" } else { "error" };
        let logged = telemetry
            .as_mut()
            .map(|log| log.event(final_event, &counts))
            .transpose();
        result.and(logged.map(|_| ()))
    }
}
