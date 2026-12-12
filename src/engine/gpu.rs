//! Estado de la GPU para la barra de estado: uso, dispositivo Metal, límites
//! que impone macOS (temperatura, bajo consumo) y qué parte del pipeline se
//! está haciendo de verdad en la GPU o, sin avisar, en la CPU.

use crate::config::EncoderKind;
use crate::i18n::tr;
#[cfg(target_os = "macos")]
use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState};
use std::time::{Duration, Instant};
use crate::APP_NAME;

/// Estado del compositor Metal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Renderer {
    /// Todavía no se ha compuesto nada.
    #[default]
    Pending,
    /// Compone en la GPU con este dispositivo. `pci` sólo fuera de macOS: la
    /// dirección PCI de la GPU, para leer su uso y su temperatura.
    Metal { name: String, registry_id: u64, pci: Option<String> },
    /// No se pudo crear el dispositivo Metal o compilar los shaders.
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Thermal {
    #[default]
    Nominal,
    Fair,
    Serious,
    Critical,
}

/// Codificador activo de un lienzo y si VideoToolbox confirma que usa el chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncoderStatus {
    pub canvas: crate::config::Canvas,
    pub kind: EncoderKind,
    /// `None`: VideoToolbox no lo informa.
    pub hardware: Option<bool>,
    /// Para quién es, si no es el codificador del lienzo (p. ej. «Twitch 1280×720»).
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuStats {
    pub renderer: Renderer,
    /// Uso de la GPU en todo el sistema (%), como el Monitor de Actividad.
    pub utilization: Option<f32>,
    /// Media de los últimos segundos: los avisos no saltan por un pico suelto.
    pub utilization_avg: Option<f32>,
    pub thermal: Thermal,
    pub low_power_mode: bool,
    /// Linux: la última lectura de cada GPU, en el orden de `hw::report().gpus`.
    #[cfg(not(target_os = "macos"))]
    pub devices: Vec<platform::gpu_monitor::Sample>,
    /// Linux: el perfil de energía («low-power», «balanced»…), si el equipo lo tiene.
    #[cfg(not(target_os = "macos"))]
    pub power_profile: Option<String>,
}

impl GpuStats {
    /// Linux: la lectura de la GPU con la que compone el compositor.
    #[cfg(not(target_os = "macos"))]
    pub fn compositor_device(&self) -> Option<&platform::gpu_monitor::Sample> {
        let Renderer::Metal { pci: Some(pci), .. } = &self.renderer else { return None };
        self.devices.iter().find(|d| &d.pci == pci)
    }
}

/// Lee el uso de GPU una vez por segundo como mucho.
#[derive(Default)]
pub(crate) struct GpuSampler {
    last: Option<Instant>,
    utilization: Option<f32>,
    avg: Option<f32>,
    thermal: Thermal,
    low_power_mode: bool,
    #[cfg(not(target_os = "macos"))]
    devices: Vec<platform::gpu_monitor::Sample>,
    #[cfg(not(target_os = "macos"))]
    power_profile: Option<String>,
}

impl GpuSampler {
    pub fn sample(&mut self, renderer: &Renderer) -> GpuStats {
        let now = Instant::now();
        if !self.last.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(900)) {
            self.last = Some(now);
            #[cfg(target_os = "macos")]
            {
                let registry_id = match renderer {
                    Renderer::Metal { registry_id, .. } => Some(*registry_id),
                    _ => None,
                };
                self.utilization = device_utilization(registry_id);
            }
            #[cfg(not(target_os = "macos"))]
            self.sample_linux(renderer);
            self.avg = match (self.avg, self.utilization) {
                (Some(avg), Some(u)) => Some(avg + (u - avg) * 0.35),
                (_, u) => u,
            };
            #[cfg(target_os = "macos")]
            platform::autoreleasepool(|| {
                let info = NSProcessInfo::processInfo();
                self.thermal = match info.thermalState() {
                    NSProcessInfoThermalState::Fair => Thermal::Fair,
                    NSProcessInfoThermalState::Serious => Thermal::Serious,
                    NSProcessInfoThermalState::Critical => Thermal::Critical,
                    _ => Thermal::Nominal,
                };
                self.low_power_mode = info.isLowPowerModeEnabled();
            });
        }
        GpuStats {
            renderer: renderer.clone(),
            utilization: self.utilization,
            utilization_avg: self.avg,
            thermal: self.thermal,
            low_power_mode: self.low_power_mode,
            #[cfg(not(target_os = "macos"))]
            devices: self.devices.clone(),
            #[cfg(not(target_os = "macos"))]
            power_profile: self.power_profile.clone(),
        }
    }

    /// Linux: el uso es el de la GPU del compositor (una suspendida no hace
    /// nada); la temperatura, la de la GPU más cerca de su límite, porque
    /// cualquiera que baje su frecuencia puede retrasar la composición o la
    /// codificación.
    #[cfg(not(target_os = "macos"))]
    fn sample_linux(&mut self, renderer: &Renderer) {
        use platform::gpu_monitor::{self as monitor, Thermal as T};
        self.devices = monitor::latest();
        self.power_profile = monitor::power_profile();
        self.low_power_mode = self.power_profile.as_deref().is_some_and(monitor::is_power_saving);
        let pci = match renderer {
            Renderer::Metal { pci, .. } => pci.as_deref(),
            _ => None,
        };
        self.utilization = self
            .devices
            .iter()
            .find(|d| Some(d.pci.as_str()) == pci)
            .and_then(|d| if d.asleep { Some(0.) } else { d.utilization });
        self.thermal = match self.devices.iter().map(|d| d.thermal).max().unwrap_or_default() {
            T::Nominal => Thermal::Nominal,
            T::Warm => Thermal::Fair,
            T::Throttling => Thermal::Serious,
            T::Critical => Thermal::Critical,
        };
    }
}

// ---------- IOKit ----------

/// «Device Utilization %» de las estadísticas del acelerador (IOAccelerator).
/// Con varias GPU se queda con la del compositor; si no la encuentra, la más usada.
#[cfg(target_os = "macos")]
fn device_utilization(registry_id: Option<u64>) -> Option<f32> {
    platform::iokit::accelerator_utilization(registry_id)
}

// ---------- Diagnóstico ----------

/// El códec que pide cada opción de codificador por hardware (`None`: software).
#[cfg(not(target_os = "macos"))]
pub fn hardware_codec(kind: EncoderKind) -> Option<platform::hw::Codec> {
    match kind {
        EncoderKind::H264Hardware => Some(platform::hw::Codec::H264),
        EncoderKind::HevcHardware => Some(platform::hw::Codec::Hevc),
        EncoderKind::H264Software => None,
    }
}

/// Avisos de Linux: sin GPU para el compositor, o el codificador elegido no
/// lo ofrece ninguna GPU (o falta el plugin de GStreamer que lo usa).
#[cfg(not(target_os = "macos"))]
fn linux_findings(gpu: &GpuStats, configured: EncoderKind, out: &mut Vec<Finding>) {
    if gpu.renderer == Renderer::Failed {
        out.push(Finding {
            level: Level::Bad,
            title: tr("No hay GPU para componer", "No GPU to composite with").into(),
            why: tr(
                "El compositor necesita Vulkan (u OpenGL) y no encontró ninguna GPU que lo ofrezca: el preview, la emisión y la grabación se quedan sin imagen.",
                "The compositor needs Vulkan (or OpenGL) and found no GPU offering it: the preview, stream and recording get no picture.",
            )
            .into(),
            fix: tr(
                "Instala el driver Vulkan de tu GPU (AMD e Intel: mesa-vulkan-drivers; NVIDIA: el driver propietario) y vuelve a abrir la app.",
                "Install your GPU's Vulkan driver (AMD and Intel: mesa-vulkan-drivers; NVIDIA: the proprietary driver) and reopen the app.",
            )
            .into(),
            action: None,
        });
    }
    let (Some(report), Some(codec)) = (platform::hw::report(), hardware_codec(configured)) else { return };
    let Some((gpu, encoder)) = report.best_encoder(codec) else {
        let notes: Vec<&str> = report.gpus.iter().flat_map(|g| g.notes.iter().map(String::as_str)).collect();
        out.push(Finding {
            level: Level::Warn,
            title: trf!("Ninguna GPU codifica {} por hardware", "No GPU encodes {} in hardware", codec.label()),
            why: if notes.is_empty() {
                let apis = if cfg!(windows) { "NVENC, AMF, Quick Sync / Media Foundation" } else { "NVENC / VA-API" };
                let result = if codec == platform::hw::Codec::Hevc {
                    tr("HEVC no se puede codificar en la CPU: elige H.264.", "HEVC can't be encoded on the CPU: choose H.264.")
                } else {
                    tr("se codificaría en la CPU.", "it would be encoded on the CPU.")
                };
                trf!(
                    "Ninguna tarjeta gráfica ofrece {} por hardware ({apis}): {result}",
                    "No graphics card offers {} in hardware ({apis}): {result}",
                    codec.label()
                )
            } else {
                notes.join(". ")
            },
            fix: if cfg!(windows) {
                tr(
                    "Actualiza el driver de tu tarjeta gráfica desde la web de NVIDIA, AMD o Intel, o elige otro codificador.",
                    "Update your graphics card's driver from NVIDIA's, AMD's or Intel's website, or choose another encoder.",
                )
            } else {
                tr(
                    "Instala el driver de tu GPU (NVIDIA: el driver propietario con libnvidia-encode; AMD e Intel: su driver VA-API) o elige otro codificador.",
                    "Install your GPU's driver (NVIDIA: the proprietary driver with libnvidia-encode; AMD and Intel: their VA-API driver) or choose another encoder.",
                )
            }
            .into(),
            action: None,
        });
        return;
    };
    // La GPU lo ofrece, pero la app codifica a través de GStreamer.
    use platform::video_encode::{self as ve, Backend};
    let ve_codec = match codec {
        platform::hw::Codec::Hevc => ve::Codec::Hevc,
        _ => ve::Codec::H264,
    };
    let backend = match encoder.api {
        platform::hw::Api::Nvenc => Backend::Nvenc,
        platform::hw::Api::VaApi => Backend::VaApi,
        platform::hw::Api::Amf => Backend::Amf,
        platform::hw::Api::Qsv => Backend::Qsv,
        platform::hw::Api::MediaFoundation => Backend::MediaFoundation,
    };
    if ve::installed(backend, ve_codec) {
        return;
    }
    let package = if backend == Backend::Nvenc { "gstreamer1.0-plugins-bad" } else { "gstreamer1.0-plugins-extra" };
    let fallback = ve::candidates(ve_codec, true)
        .into_iter()
        .filter(|b| b.is_hardware())
        .find(|b| *b != backend && ve::installed(*b, ve_codec));
    let on_cpu = if ve_codec == ve::Codec::Hevc {
        tr("HEVC no funcionará", "HEVC won't work")
    } else {
        tr("se codificaría en la CPU", "it would be encoded on the CPU")
    };
    out.push(Finding {
        level: Level::Warn,
        title: trf!(
            "Falta el plugin de GStreamer para {}",
            "The GStreamer plugin for {} is missing",
            backend.label()
        ),
        why: match fallback {
            Some(other) => trf!(
                "{} puede codificar {} con {}, pero la app lo usa a través de GStreamer y falta su plugin: se usa {} mientras tanto.",
                "{} can encode {} with {}, but the app drives it through GStreamer and its plugin is missing: {} is used meanwhile.",
                gpu.name,
                codec.label(),
                backend.label(),
                other.label()
            ),
            None => trf!(
                "{} puede codificar {} con {}, pero la app lo usa a través de GStreamer y falta su plugin: {on_cpu}.",
                "{} can encode {} with {}, but the app drives it through GStreamer and its plugin is missing: {on_cpu}.",
                gpu.name,
                codec.label(),
                backend.label()
            ),
        },
        fix: if cfg!(windows) {
            // En Windows GStreamer va dentro de la app: falta en esta instalación.
            tr(
                "Vuelve a instalar la app con el instalador oficial y actualiza el driver de la tarjeta gráfica.",
                "Reinstall the app with the official installer and update your graphics card's driver.",
            )
            .to_string()
        } else {
            trf!(
                "Instálalo con «sudo apt install {package}» y vuelve a abrir la app.",
                "Install it with “sudo apt install {package}” and reopen the app."
            )
        },
        action: None,
    });
}

/// Avisos de energía de Linux: una GPU que baja su frecuencia por calor y el
/// perfil de ahorro de energía.
#[cfg(not(target_os = "macos"))]
fn linux_power_findings(gpu: &GpuStats, out: &mut Vec<Finding>) {
    use platform::gpu_monitor::Thermal as T;
    let report = platform::hw::report();
    let hottest = gpu.devices.iter().filter(|d| d.thermal >= T::Throttling).max_by_key(|d| d.thermal);
    if let Some(device) = hottest {
        let critical = device.thermal == T::Critical;
        let name = report
            .and_then(|r| r.gpus.iter().find(|g| g.pci == device.pci))
            .map_or_else(|| tr("La GPU", "The GPU").to_owned(), |g| g.name.clone());
        let temperature = device.temperature.map(|t| format!(" ({t:.0} °C)")).unwrap_or_default();
        out.push(Finding {
            level: if critical { Level::Bad } else { Level::Warn },
            title: trf!("{name} se está calentando{temperature}", "{name} is heating up{temperature}"),
            why: if critical {
                tr(
                    "Ha llegado a su límite de temperatura y el hardware baja mucho su frecuencia: pueden perderse frames.",
                    "It has reached its temperature limit and the hardware lowers its clock speed a lot: frames may be dropped.",
                )
            } else {
                tr(
                    "Está en su límite de temperatura y baja su frecuencia para enfriarse: pueden perderse frames.",
                    "It is at its temperature limit and lowers its clock speed to cool down: frames may be dropped.",
                )
            }
            .into(),
            fix: tr(
                "Deja espacio para la ventilación (en un portátil, levántalo de la mesa), cierra apps pesadas o baja los fps o la resolución.",
                "Leave room for ventilation (lift a laptop off the desk), close heavy apps or lower the fps or resolution.",
            )
            .into(),
            action: Some(Fix::OpenVideoSettings),
        });
    }
    if gpu.low_power_mode {
        out.push(Finding {
            level: Level::Warn,
            title: tr("Perfil de ahorro de energía", "Power saver profile").into(),
            why: tr(
                "El sistema limita el rendimiento de la CPU y la GPU para gastar menos.",
                "The system limits CPU and GPU performance to use less power.",
            )
            .into(),
            fix: tr(
                "Cambia a «Equilibrado» o «Rendimiento» en el menú del sistema (arriba a la derecha) o en Configuración → Energía.",
                "Switch to “Balanced” or “Performance” in the system menu (top right) or in Settings → Power.",
            )
            .into(),
            action: Some(Fix::OpenBatterySettings),
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ok,
    Warn,
    Bad,
}

/// Arreglo que el panel puede aplicar con un botón.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    UseHardwareEncoder,
    OpenBatterySettings,
    OpenVideoSettings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub level: Level,
    pub title: String,
    /// Por qué pasa.
    pub why: String,
    /// Qué hacer.
    pub fix: String,
    pub action: Option<Fix>,
}

/// Uso de GPU (media de unos segundos) a partir del que se avisa.
pub const BUSY_PERCENT: f32 = 90.;

/// Qué no va como debería, de más a menos grave. `configured` es el
/// codificador elegido en Ajustes (para avisar antes de emitir).
pub fn diagnose(
    gpu: &GpuStats,
    encoders: &[EncoderStatus],
    configured: EncoderKind,
    frames_lagged: u64,
) -> Vec<Finding> {
    let mut out = Vec::new();
    #[cfg(not(target_os = "macos"))]
    linux_findings(gpu, configured, &mut out);
    #[cfg(target_os = "macos")]
    if gpu.renderer == Renderer::Failed {
        out.push(Finding {
            level: Level::Bad,
            title: tr("La composición no tiene GPU", "Compositing has no GPU").into(),
            why: tr(
                "No se pudo crear el dispositivo Metal del compositor: la escena no se compone y el preview, la emisión y la grabación se quedan sin imagen.",
                "Could not create the compositor's Metal device: the scene is not composited and the preview, stream and recording get no picture.",
            )
            .into(),
            fix: tr(
                concat!("Reinicia ", app_name!(), " y, si sigue igual, el Mac. En una máquina virtual, activa la aceleración gráfica (Metal)."),
                concat!("Restart ", app_name!(), " and, if it persists, the Mac. In a virtual machine, turn on graphics acceleration (Metal)."),
            )
            .into(),
            action: None,
        });
    }
    for e in encoders.iter().filter(|e| e.kind != EncoderKind::H264Software && e.hardware == Some(false)) {
        out.push(Finding {
            level: Level::Bad,
            title: trf!(
                "El codificador del lienzo {} va por CPU",
                "The {} canvas encoder is running on the CPU",
                e.canvas.label().to_lowercase()
            ),
            why: trf!(
                "Se pidió {} pero VideoToolbox informa de que no usa el codificador del chip: la CPU hace el trabajo.",
                "{} was requested but VideoToolbox reports it is not using the chip's encoder: the CPU is doing the work.",
                e.kind.label()
            ),
            fix: tr(
                "Detén y vuelve a iniciar la emisión. Si se repite, cierra otras apps que codifiquen vídeo (videollamadas, otra app de streaming o grabación): el chip admite pocas sesiones a la vez.",
                "Stop and restart the stream. If it happens again, close other apps that encode video (video calls, another streaming or recording app): the chip only supports a few sessions at once.",
            )
            .into(),
            action: None,
        });
    }
    let software_live = encoders.iter().any(|e| e.kind == EncoderKind::H264Software);
    if software_live || (encoders.is_empty() && configured == EncoderKind::H264Software) {
        out.push(Finding {
            level: Level::Warn,
            title: tr("Codificación por software", "Software encoding").into(),
            why: trf!(
                "{} codifica en la CPU: más carga y más calor que el codificador por hardware, que deja la CPU libre.",
                "{} encodes on the CPU: more load and more heat than the hardware encoder, which leaves the CPU free.",
                EncoderKind::H264Software.label()
            ),
            fix: if software_live {
                tr(
                    "Cambia a H.264 por hardware; se aplicará en la próxima emisión.",
                    "Switch to hardware H.264; it will apply on the next stream.",
                )
                .into()
            } else {
                tr("Cambia a H.264 por hardware antes de emitir.", "Switch to hardware H.264 before going live.").into()
            },
            action: (configured == EncoderKind::H264Software).then_some(Fix::UseHardwareEncoder),
        });
    }
    #[cfg(not(target_os = "macos"))]
    linux_power_findings(gpu, &mut out);
    #[cfg(target_os = "macos")]
    if gpu.thermal >= Thermal::Serious {
        let critical = gpu.thermal == Thermal::Critical;
        out.push(Finding {
            level: if critical { Level::Bad } else { Level::Warn },
            title: tr("El Mac se está calentando", "The Mac is heating up").into(),
            why: if critical {
                tr(
                    "Estado térmico crítico: macOS baja la frecuencia de la GPU y la CPU para enfriarse y pueden perderse frames.",
                    "Critical thermal state: macOS lowers the GPU and CPU clock speeds to cool down and frames may be dropped.",
                )
            } else {
                tr(
                    "Estado térmico alto: macOS baja la frecuencia de la GPU y la CPU para enfriarse y pueden perderse frames.",
                    "High thermal state: macOS lowers the GPU and CPU clock speeds to cool down and frames may be dropped.",
                )
            }
            .into(),
            fix: tr(
                "Deja espacio para la ventilación, cierra apps pesadas o baja los fps o la resolución.",
                "Leave room for ventilation, close heavy apps or lower the fps or resolution.",
            )
            .into(),
            action: Some(Fix::OpenVideoSettings),
        });
    }
    #[cfg(target_os = "macos")]
    if gpu.low_power_mode {
        out.push(Finding {
            level: Level::Warn,
            title: tr("Modo de bajo consumo activado", "Low Power Mode is on").into(),
            why: tr(
                "macOS limita el rendimiento de la GPU y la CPU para ahorrar batería.",
                "macOS limits GPU and CPU performance to save battery.",
            )
            .into(),
            fix: tr(
                "Desactívalo en Ajustes del Sistema → Batería (o conecta el cargador si sólo se activa con batería).",
                "Turn it off in System Settings → Battery (or plug in the charger if it only turns on while on battery).",
            )
            .into(),
            action: Some(Fix::OpenBatterySettings),
        });
    }
    if let Some(avg) = gpu.utilization_avg.filter(|u| *u >= BUSY_PERCENT) {
        let lagged = if frames_lagged > 0 {
            trf!(
                " Ya se han perdido {frames_lagged} frames por retraso de renderizado.",
                " {frames_lagged} frames have already been dropped due to rendering lag."
            )
        } else {
            String::new()
        };
        out.push(Finding {
            level: Level::Warn,
            title: trf!("GPU casi al límite ({avg:.0} %)", "GPU almost maxed out ({avg:.0}%)"),
            why: if cfg!(target_os = "macos") {
                trf!(
                    "La GPU de todo el sistema está ocupada: la composición puede no llegar a tiempo a cada frame.{lagged}",
                    "The system-wide GPU is busy: compositing may not make it in time for every frame.{lagged}"
                )
            } else {
                trf!(
                    "La GPU con la que compone {APP_NAME} está ocupada: la composición puede no llegar a tiempo a cada frame.{lagged}",
                    "The GPU {APP_NAME} composites with is busy: compositing may not make it in time for every frame.{lagged}"
                )
            },
            fix: tr(
                "Cierra apps que usen la GPU (juegos, vídeo en el navegador), quita fuentes de navegador o vídeo que no se vean, o baja los fps o la resolución.",
                "Close apps that use the GPU (games, video in the browser), remove browser or video sources that are not visible, or lower the fps or resolution.",
            )
            .into(),
            action: Some(Fix::OpenVideoSettings),
        });
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.level));
    out
}

/// Nivel global (el del aviso más grave).
pub fn level(findings: &[Finding]) -> Level {
    findings.iter().map(|f| f.level).max().unwrap_or(Level::Ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Canvas;

    fn metal() -> GpuStats {
        GpuStats {
            renderer: Renderer::Metal { name: "Apple M3".into(), registry_id: 1, pci: None },
            utilization: Some(30.),
            utilization_avg: Some(30.),
            ..GpuStats::default()
        }
    }

    #[test]
    fn todo_en_gpu_es_verde() {
        let enc = [EncoderStatus { canvas: Canvas::Main, kind: EncoderKind::H264Hardware, hardware: Some(true), detail: None }];
        assert!(diagnose(&metal(), &enc, EncoderKind::H264Hardware, 0).is_empty());
        assert_eq!(level(&[]), Level::Ok);
    }

    #[test]
    fn codificador_que_cae_a_cpu_es_rojo() {
        let enc = [EncoderStatus { canvas: Canvas::Main, kind: EncoderKind::HevcHardware, hardware: Some(false), detail: None }];
        let f = diagnose(&metal(), &enc, EncoderKind::HevcHardware, 0);
        assert_eq!(level(&f), Level::Bad);
        assert!(f[0].title.contains("CPU"));
    }

    #[test]
    fn software_avisa_antes_y_durante_la_emision() {
        let f = diagnose(&metal(), &[], EncoderKind::H264Software, 0);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].action, Some(Fix::UseHardwareEncoder));
        let enc = [EncoderStatus { canvas: Canvas::Main, kind: EncoderKind::H264Software, hardware: Some(false), detail: None }];
        let f = diagnose(&metal(), &enc, EncoderKind::H264Software, 0);
        assert_eq!(f.len(), 1, "el software elegido no es una caída a CPU");
        assert_eq!(level(&f), Level::Warn);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sin_metal_y_gpu_saturada() {
        let mut gpu = metal();
        gpu.renderer = Renderer::Failed;
        gpu.utilization_avg = Some(97.);
        gpu.low_power_mode = true;
        let f = diagnose(&gpu, &[], EncoderKind::H264Hardware, 12);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].level, Level::Bad, "lo más grave primero");
        assert!(f.iter().any(|f| f.why.contains("12 frames")));
    }

    /// Linux: sin compositor (fase 1 del port) es un aviso, no un fallo.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn linux_sin_gpu_para_componer_es_grave() {
        let mut gpu = metal();
        gpu.renderer = Renderer::Failed;
        let f = diagnose(&gpu, &[], EncoderKind::H264Hardware, 0);
        assert_eq!(f[0].level, Level::Bad);
        assert!(f[0].title.contains("GPU"));
        assert_eq!(hardware_codec(EncoderKind::HevcHardware), Some(platform::hw::Codec::Hevc));
        assert_eq!(hardware_codec(EncoderKind::H264Software), None);
    }

    /// Linux: una GPU que baja su frecuencia por calor y el perfil de ahorro
    /// avisan; el uso y la temperatura son los de la GPU del compositor.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn linux_calor_y_ahorro_de_energia() {
        use platform::gpu_monitor::{Sample, Thermal as T};
        let mut sampler = GpuSampler::default();
        let mut gpu = metal();
        gpu.renderer = Renderer::Metal { name: "RTX".into(), registry_id: 0, pci: Some("0000:01:00.0".into()) };
        gpu.devices = vec![
            Sample { pci: "0000:05:00.0".into(), temperature: Some(70.), ..Sample::default() },
            Sample { pci: "0000:01:00.0".into(), utilization: Some(40.), temperature: Some(86.), thermal: T::Throttling, ..Sample::default() },
        ];
        assert_eq!(gpu.compositor_device().and_then(|d| d.temperature), Some(86.));
        let f = diagnose(&gpu, &[], EncoderKind::H264Software, 0);
        let heat = f.iter().find(|f| f.title.contains("86 °C")).expect("aviso de calor");
        assert_eq!(heat.level, Level::Warn);
        gpu.devices[1].thermal = T::Critical;
        gpu.low_power_mode = true;
        let f = diagnose(&gpu, &[], EncoderKind::H264Software, 0);
        assert_eq!(f[0].level, Level::Bad, "lo más grave primero");
        assert!(f.iter().any(|f| f.action == Some(Fix::OpenBatterySettings)));
        // Sin calor ni ahorro, nada de esto.
        gpu.devices[1].thermal = T::Nominal;
        gpu.low_power_mode = false;
        assert!(!diagnose(&gpu, &[], EncoderKind::H264Software, 0).iter().any(|f| f.action == Some(Fix::OpenBatterySettings) || f.title.contains("°C")));
        // El muestreo real: la lista sale de este equipo y nunca falla.
        let stats = sampler.sample(&gpu.renderer);
        assert!(stats.utilization.is_none_or(|u| (0.0..=100.0).contains(&u)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn lee_el_uso_de_gpu() {
        // En cualquier Mac con GPU hay un IOAccelerator con estadísticas.
        let u = device_utilization(None).expect("uso de GPU");
        assert!((0.0..=100.0).contains(&u));
    }
}
