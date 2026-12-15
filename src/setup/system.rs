//! Lo que el asistente cuenta del equipo: sistema, procesador, memoria,
//! tarjetas gráficas y el codificador de vídeo que se usará.

use super::recommend::Hardware;
use crate::i18n::tr;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuLine {
    pub name: String,
    /// «NVENC H.264, HEVC» o «no codifica por hardware».
    pub encoders: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemInfo {
    /// «Ubuntu 26.04 LTS», «Windows 11 Pro»…
    pub os: String,
    /// Wayland o X11 (sólo Linux).
    pub session: Option<String>,
    pub cpu: String,
    /// Núcleos físicos (si el sistema no lo dice, los hilos).
    pub cores: usize,
    pub threads: usize,
    pub ram_gb: f64,
    pub gpus: Vec<GpuLine>,
    /// Codificador por hardware que se usará («NVENC · NVIDIA GeForce…»).
    pub encoder: Option<String>,
    /// Software que falta o se puede mejorar.
    pub notes: Vec<String>,
    /// Tiene batería (un portátil) y si ahora va con ella.
    pub laptop: bool,
    pub on_battery: bool,
}

impl SystemInfo {
    pub fn hardware(&self) -> Hardware {
        Hardware {
            hardware_encoder: self.encoder.clone(),
            cores: self.cores,
            ram_gb: self.ram_gb,
            laptop: self.laptop,
            on_battery: self.on_battery,
        }
    }
}

/// Lee el equipo (tarda: prueba la GPU). Llamar fuera del hilo de la interfaz.
pub fn detect() -> SystemInfo {
    use sysinfo::{CpuRefreshKind, System};
    let mut sys = System::new();
    sys.refresh_cpu_list(CpuRefreshKind::new());
    sys.refresh_memory();
    let threads = sys.cpus().len().max(1);
    let os = if cfg!(target_os = "linux") {
        [System::name(), System::os_version()].into_iter().flatten().collect::<Vec<_>>().join(" ")
    } else {
        System::long_os_version().unwrap_or_default()
    };
    let session = if cfg!(target_os = "linux") {
        std::env::var("XDG_SESSION_TYPE").ok().filter(|s| !s.is_empty()).map(|s| match s.as_str() {
            "wayland" => "Wayland".to_string(),
            "x11" => "X11".to_string(),
            _ => s,
        })
    } else {
        None
    };
    #[cfg(not(target_os = "macos"))]
    let (gpus, encoder, notes) = {
        use platform::video_encode::{self as ve, Backend};
        let installed = |api: platform::hw::Api| {
            let backend = match api {
                platform::hw::Api::Nvenc => Backend::Nvenc,
                platform::hw::Api::VaApi => Backend::VaApi,
                platform::hw::Api::Amf => Backend::Amf,
                platform::hw::Api::Qsv => Backend::Qsv,
                platform::hw::Api::MediaFoundation => Backend::MediaFoundation,
            };
            ve::installed(backend, ve::Codec::H264)
        };
        from_report(platform::hw::report_blocking(), installed)
    };
    #[cfg(target_os = "macos")]
    let (gpus, encoder, notes) = (Vec::new(), Some("VideoToolbox".to_string()), Vec::new());
    #[cfg(not(target_os = "macos"))]
    let power = platform::net::power();
    #[cfg(not(target_os = "macos"))]
    let (laptop, on_battery) = (power.has_battery, power.on_battery);
    #[cfg(target_os = "macos")]
    let (laptop, on_battery) = (false, false);
    SystemInfo {
        os: if os.trim().is_empty() { std::env::consts::OS.to_string() } else { os },
        session,
        cpu: sys.cpus().first().map(|c| c.brand().trim().to_string()).filter(|b| !b.is_empty()).unwrap_or_else(|| tr("Procesador", "Processor").into()),
        cores: sys.physical_core_count().unwrap_or(threads),
        threads,
        ram_gb: ram_gb(sys.total_memory()),
        gpus,
        encoder,
        notes,
        laptop,
        on_battery,
    }
}

/// Tarjetas gráficas, el codificador por hardware que se usará para H.264
/// (el primero cuyo plugin está `installed`, en el orden de la app) y avisos.
#[cfg(not(target_os = "macos"))]
fn from_report(
    report: &platform::hw::Report,
    installed: impl Fn(platform::hw::Api) -> bool,
) -> (Vec<GpuLine>, Option<String>, Vec<String>) {
    use platform::hw::{Codec, Vendor};
    let lines = report
        .gpus
        .iter()
        .map(|gpu| {
            let mut by_api: Vec<(platform::hw::Api, Vec<&str>)> = Vec::new();
            for e in &gpu.encoders {
                match by_api.iter_mut().find(|(api, _)| *api == e.api) {
                    Some((_, codecs)) => codecs.push(e.codec.label()),
                    None => by_api.push((e.api, vec![e.codec.label()])),
                }
            }
            let encoders = if by_api.is_empty() {
                tr("no codifica por hardware", "no hardware encoding").to_string()
            } else {
                by_api.iter().map(|(api, codecs)| format!("{} {}", api.label(), codecs.join(", "))).collect::<Vec<_>>().join(" · ")
            };
            GpuLine { name: gpu.name.clone(), encoders }
        })
        .collect();
    let mut candidates: Vec<_> = report
        .gpus
        .iter()
        .flat_map(|gpu| gpu.encoders.iter().filter(|e| e.codec == Codec::H264).map(move |e| (gpu, e)))
        .collect();
    candidates.sort_by_key(|(gpu, e)| (e.api, gpu.vendor != Vendor::Nvidia));
    let mut notes: Vec<String> = report.gpus.iter().flat_map(|gpu| gpu.notes.iter().cloned()).collect();
    let usable = candidates.iter().find(|(_, e)| installed(e.api));
    if let Some((gpu, e)) = candidates.first()
        && usable.is_none_or(|(_, u)| u.api != e.api)
    {
        notes.push(trf!(
            "{} puede codificar con {}, pero falta su plugin de GStreamer.",
            "{} can encode with {}, but its GStreamer plugin is missing.",
            gpu.name,
            e.api.label()
        ));
    }
    if !report.x264 {
        notes.push(
            tr(
                "Falta x264 (H.264 por software): sin él no hay plan B si la tarjeta gráfica falla.",
                "x264 (software H.264) is missing: without it there's no fallback if the graphics card fails.",
            )
            .to_string(),
        );
    }
    let encoder = usable.map(|(gpu, e)| format!("{} · {}", e.api.label(), gpu.name));
    (lines, encoder, notes)
}

fn ram_gb(bytes: u64) -> f64 {
    (bytes as f64 / (1024.0 * 1024.0 * 1024.0) * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(target_os = "macos"))]
    use platform::hw::{Api, Codec, Encoder, Gpu, Report, Vendor};

    #[cfg(not(target_os = "macos"))]
    fn gpu(name: &str, vendor: Vendor, encoders: &[(Api, Codec)], notes: &[&str]) -> Gpu {
        Gpu {
            name: name.into(),
            vendor,
            device_id: 0,
            dedicated_memory: 0,
            shared_memory: 0,
            driver_version: String::new(),
            pci: String::new(),
            driver: String::new(),
            render_node: Default::default(),
            primary: false,
            encoders: encoders.iter().map(|(api, codec)| Encoder { api: *api, codec: *codec, ten_bit: None, max_size: None }).collect(),
            decoders: Vec::new(),
            notes: notes.iter().map(|n| n.to_string()).collect(),
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn gpu_lines_name_the_encoder_that_will_be_used() {
        let report = Report {
            gpus: vec![
                gpu("AMD Radeon 780M", Vendor::Amd, &[(Api::VaApi, Codec::H264)], &[]),
                gpu("NVIDIA GeForce RTX 4060", Vendor::Nvidia, &[(Api::Nvenc, Codec::H264), (Api::Nvenc, Codec::Hevc)], &[]),
            ],
            nvidia_driver: Some("580".into()),
            x264: true,
        };
        let (lines, encoder, notes) = from_report(&report, |_| true);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].encoders, "NVENC H.264, HEVC");
        assert_eq!(encoder.as_deref(), Some("NVENC · NVIDIA GeForce RTX 4060"));
        assert!(notes.is_empty(), "{notes:?}");
        // Sin el plugin de NVENC se usa la otra tarjeta.
        let (_, encoder, notes) = from_report(&report, |api| api != Api::Nvenc);
        assert_eq!(encoder.as_deref(), Some("VA-API · AMD Radeon 780M"));
        assert!(notes.iter().any(|n| n.contains("NVENC")), "{notes:?}");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn no_hardware_encoder_falls_back_to_x264_note() {
        let report = Report { gpus: vec![gpu("Intel UHD", Vendor::Intel, &[], &["falta intel-media-va-driver"])], nvidia_driver: None, x264: true };
        let (lines, encoder, notes) = from_report(&report, |_| true);
        assert_eq!(lines[0].encoders, "no codifica por hardware");
        assert!(encoder.is_none());
        assert!(notes.iter().any(|n| n.contains("intel-media-va-driver")), "{notes:?}");
        let (_, _, notes) = from_report(&Report { x264: false, ..report }, |_| true);
        assert!(notes.iter().any(|n| n.contains("x264")), "{notes:?}");
    }

    #[test]
    fn ram_in_gigabytes() {
        assert_eq!(ram_gb(16 * 1024 * 1024 * 1024), 16.0);
        assert_eq!(ram_gb(15_700_000_000), 14.6);
    }

    #[test]
    #[ignore = "lee el equipo de verdad"]
    fn detect_reads_this_machine() {
        let info = detect();
        eprintln!("{info:#?}");
        assert!(!info.os.is_empty() && info.cores > 0 && info.ram_gb > 0.0);
    }
}
