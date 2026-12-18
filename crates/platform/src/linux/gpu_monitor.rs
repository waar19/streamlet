//! Uso, temperatura, reloj y consumo de cada GPU, para el panel de GPU.
//!
//! Un hilo propio lee cada GPU de `hw::report` una vez por segundo: AMD por
//! sysfs (`gpu_busy_percent` y su `hwmon`) y NVIDIA con NVML (la biblioteca de
//! `nvidia-smi`, cargada al vuelo). Intel no publica su uso sin `perf`.
//!
//! Una GPU suspendida (`power/runtime_status`) no se lee: leerla la despertaría
//! y, en un portátil, gastaría batería. NVML sólo se abre si la NVIDIA está
//! despierta la primera vez que se mira.

use super::dl::Library;
use super::hw::{self, Vendor};
use std::ffi::{CString, c_char, c_int, c_uint, c_ulonglong, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock};
use std::time::Duration;

/// Cuánto se acerca una GPU a bajar su frecuencia por calor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Thermal {
    #[default]
    Nominal,
    /// Cerca del límite, todavía sin bajar la frecuencia.
    Warm,
    /// Baja la frecuencia para enfriarse.
    Throttling,
    /// La baja el hardware: está en su límite.
    Critical,
}

/// Una lectura de una GPU.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    /// Dirección PCI, como `hw::Gpu::pci`.
    pub pci: String,
    /// Suspendida para ahorrar energía: no se leyó nada más.
    pub asleep: bool,
    /// Uso del motor 3D/cómputo (%).
    pub utilization: Option<f32>,
    /// Uso del codificador (NVENC) y del decodificador (NVDEC) (%).
    pub encoder: Option<f32>,
    pub decoder: Option<f32>,
    /// °C.
    pub temperature: Option<f32>,
    /// Grados que faltan para que la GPU baje su frecuencia por calor (el
    /// «T.Limit» de NVIDIA; negativo, ya la baja).
    pub headroom: Option<f32>,
    pub clock_mhz: Option<u32>,
    /// Vatios de la tarjeta. En las APU de AMD el sensor mide el chip entero
    /// (CPU incluida) y no se da.
    pub power_w: Option<f32>,
    pub thermal: Thermal,
}

/// Las últimas lecturas, en el orden de `hw::report().gpus`. Vacío hasta que
/// termina la detección del hardware y llega la primera vuelta.
pub fn latest() -> Vec<Sample> {
    static START: Once = Once::new();
    START.call_once(|| {
        let spawned = std::thread::Builder::new().name("midulive-gpu-monitor".into()).spawn(|| {
            let report = hw::report_blocking();
            loop {
                let samples: Vec<Sample> = report.gpus.iter().map(sample).collect();
                *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = samples;
                std::thread::sleep(Duration::from_secs(1));
            }
        });
        if let Err(e) = spawned {
            log::warn!("No se pudo arrancar la lectura de las GPUs: {e}");
        }
    });
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

static LATEST: Mutex<Vec<Sample>> = Mutex::new(Vec::new());

/// El perfil de energía de la plataforma (`/sys/firmware/acpi/platform_profile`):
/// «low-power», «balanced», «performance»… `None` si el equipo no lo tiene.
pub fn power_profile() -> Option<String> {
    let profile = std::fs::read_to_string("/sys/firmware/acpi/platform_profile").ok()?;
    Some(profile.trim().to_owned()).filter(|p| !p.is_empty())
}

/// Si el perfil de energía limita el rendimiento (el «Ahorro de energía» de GNOME).
pub fn is_power_saving(profile: &str) -> bool {
    matches!(profile, "low-power" | "quiet" | "cool")
}

fn sample(gpu: &hw::Gpu) -> Sample {
    let device = Path::new("/sys/bus/pci/devices").join(&gpu.pci);
    let mut out = Sample { pci: gpu.pci.clone(), ..Sample::default() };
    if read_trimmed(&device.join("power/runtime_status")).is_some_and(|s| s == "suspended") {
        out.asleep = true;
        return out;
    }
    match gpu.vendor {
        Vendor::Nvidia => nvidia(gpu, &mut out),
        _ => sysfs(&device, &mut out),
    }
    out
}

// ---------- sysfs (AMD, y lo que den los demás) ----------

fn sysfs(device: &Path, out: &mut Sample) {
    out.utilization = read_number(&device.join("gpu_busy_percent")).map(|v| v as f32);
    let Some(hwmon) = hwmon_dir(device) else { return };
    let milli = |name: &str| read_number(&hwmon.join(name)).map(|v| v as f32 / 1000.);
    out.temperature = milli("temp1_input");
    out.clock_mhz = read_number(&hwmon.join("freq1_input")).map(|hz| (hz / 1_000_000) as u32);
    // «PPT» es el consumo de todo el paquete de una APU, no el de la GPU.
    if read_trimmed(&hwmon.join("power1_label")).is_none_or(|label| label != "PPT") {
        let micro = |name: &str| read_number(&hwmon.join(name)).map(|v| v as f32 / 1_000_000.);
        out.power_w = micro("power1_average").or_else(|| micro("power1_input"));
    }
    // Con umbral crítico se mide contra él; sin él (APU), contra el límite de
    // 100 °C de los Ryzen, a partir del que bajan la frecuencia.
    let critical = milli("temp1_crit").filter(|c| *c > 0.).unwrap_or(100.);
    out.headroom = out.temperature.map(|t| critical - t);
    out.thermal = thermal_from_headroom(out.headroom);
}

/// Con menos de 10 °C de margen, cerca; sin margen, ya baja la frecuencia; 5 °C
/// por debajo del límite, en su límite.
fn thermal_from_headroom(headroom: Option<f32>) -> Thermal {
    match headroom {
        Some(h) if h <= -5. => Thermal::Critical,
        Some(h) if h <= 0. => Thermal::Throttling,
        Some(h) if h < 10. => Thermal::Warm,
        _ => Thermal::Nominal,
    }
}

fn hwmon_dir(device: &Path) -> Option<PathBuf> {
    std::fs::read_dir(device.join("hwmon")).ok()?.flatten().map(|e| e.path()).find(|p| p.join("temp1_input").exists())
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

fn read_number(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse().ok()
}

// ---------- NVML (NVIDIA) ----------

type Device = *mut c_void;
const NVML_SUCCESS: c_int = 0;
const NVML_TEMPERATURE_GPU: c_uint = 0;
const NVML_TEMPERATURE_THRESHOLD_SLOWDOWN: c_uint = 1;
const NVML_CLOCK_GRAPHICS: c_uint = 0;
/// `nvmlClocksEventReasons`: el hardware baja el reloj por calor o porque se
/// lo pide la placa. El «SW Thermal Slowdown» no se usa: en los portátiles es
/// el limitador normal de Dynamic Boost y salta también en frío.
const HW_THERMAL_SLOWDOWN: c_ulonglong = 0x40;
const HW_SLOWDOWN: c_ulonglong = 0x8;
/// `nvmlMarginTemperature_v1`: tamaño de la estructura y versión 1.
const MARGIN_TEMPERATURE_V1: c_uint = (size_of::<MarginTemperature>() as c_uint) | (1 << 24);

#[repr(C)]
#[derive(Default)]
struct MarginTemperature {
    version: c_uint,
    margin: c_int,
}

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: c_uint,
    memory: c_uint,
}

/// Las funciones de NVML que se usan.
struct Nvml {
    handle_by_pci: unsafe extern "C" fn(*const c_char, *mut Device) -> c_int,
    utilization: unsafe extern "C" fn(Device, *mut Utilization) -> c_int,
    encoder: unsafe extern "C" fn(Device, *mut c_uint, *mut c_uint) -> c_int,
    decoder: unsafe extern "C" fn(Device, *mut c_uint, *mut c_uint) -> c_int,
    temperature: unsafe extern "C" fn(Device, c_uint, *mut c_uint) -> c_int,
    threshold: unsafe extern "C" fn(Device, c_uint, *mut c_uint) -> c_int,
    clock: unsafe extern "C" fn(Device, c_uint, *mut c_uint) -> c_int,
    power: unsafe extern "C" fn(Device, *mut c_uint) -> c_int,
    reasons: unsafe extern "C" fn(Device, *mut c_ulonglong) -> c_int,
    /// Sólo en drivers recientes (550 en adelante).
    margin: Option<unsafe extern "C" fn(Device, *mut MarginTemperature) -> c_int>,
    /// Manejador por dirección PCI (sólo lo usa el hilo de lectura).
    devices: Mutex<Vec<(String, usize)>>,
}

/// NVML abierta e iniciada, o `None` sin driver de NVIDIA.
fn nvml() -> Option<&'static Nvml> {
    static NVML: OnceLock<Option<Nvml>> = OnceLock::new();
    NVML.get_or_init(|| {
        let lib = Library::open(&["libnvidia-ml.so.1", "libnvidia-ml.so"])?;
        // SAFETY: firmas de nvml.h (todas devuelven `nvmlReturn_t`, un enum de C).
        let nvml = unsafe {
            let init: unsafe extern "C" fn() -> c_int = lib.get(c"nvmlInit_v2")?;
            if init() != NVML_SUCCESS {
                log::info!("NVML no se pudo iniciar: sin uso ni temperatura de la NVIDIA");
                return None;
            }
            Nvml {
                handle_by_pci: lib.get(c"nvmlDeviceGetHandleByPciBusId_v2")?,
                utilization: lib.get(c"nvmlDeviceGetUtilizationRates")?,
                encoder: lib.get(c"nvmlDeviceGetEncoderUtilization")?,
                decoder: lib.get(c"nvmlDeviceGetDecoderUtilization")?,
                temperature: lib.get(c"nvmlDeviceGetTemperature")?,
                threshold: lib.get(c"nvmlDeviceGetTemperatureThreshold")?,
                clock: lib.get(c"nvmlDeviceGetClockInfo")?,
                power: lib.get(c"nvmlDeviceGetPowerUsage")?,
                reasons: lib
                    .get(c"nvmlDeviceGetCurrentClocksEventReasons")
                    .or_else(|| lib.get(c"nvmlDeviceGetCurrentClocksThrottleReasons"))?,
                margin: lib.get(c"nvmlDeviceGetMarginTemperature"),
                devices: Mutex::new(Vec::new()),
            }
        };
        // `Library` no cierra nunca la biblioteca: los punteros siguen válidos.
        Some(nvml)
    })
    .as_ref()
}

impl Nvml {
    fn device(&self, pci: &str) -> Option<Device> {
        let mut devices = self.devices.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, device)) = devices.iter().find(|(p, _)| p == pci) {
            return Some(*device as Device);
        }
        let name = CString::new(pci).ok()?;
        let mut device: Device = std::ptr::null_mut();
        // SAFETY: cadena terminada en nulo y puntero de salida válido.
        let ok = unsafe { (self.handle_by_pci)(name.as_ptr(), &mut device) } == NVML_SUCCESS;
        if !ok || device.is_null() {
            return None;
        }
        devices.push((pci.to_owned(), device as usize));
        Some(device)
    }
}

fn nvidia(gpu: &hw::Gpu, out: &mut Sample) {
    let Some(nvml) = nvml() else { return };
    let Some(device) = nvml.device(&gpu.pci) else { return };
    // SAFETY: manejador de NVML válido mientras dura el proceso (no se llama a
    // nvmlShutdown) y punteros de salida a variables locales.
    unsafe {
        let mut util = Utilization::default();
        if (nvml.utilization)(device, &mut util) == NVML_SUCCESS {
            out.utilization = Some(util.gpu as f32);
        }
        let (mut value, mut period) = (0, 0);
        if (nvml.encoder)(device, &mut value, &mut period) == NVML_SUCCESS {
            out.encoder = Some(value as f32);
        }
        if (nvml.decoder)(device, &mut value, &mut period) == NVML_SUCCESS {
            out.decoder = Some(value as f32);
        }
        if (nvml.temperature)(device, NVML_TEMPERATURE_GPU, &mut value) == NVML_SUCCESS {
            out.temperature = Some(value as f32);
        }
        if (nvml.clock)(device, NVML_CLOCK_GRAPHICS, &mut value) == NVML_SUCCESS {
            out.clock_mhz = Some(value);
        }
        if (nvml.power)(device, &mut value) == NVML_SUCCESS {
            out.power_w = Some(value as f32 / 1000.);
        }
        let mut reasons: c_ulonglong = 0;
        let reasons = if (nvml.reasons)(device, &mut reasons) == NVML_SUCCESS { reasons } else { 0 };
        // El margen hasta el límite; sin él (drivers antiguos), la distancia
        // al umbral de bajada de frecuencia.
        let mut margin = MarginTemperature { version: MARGIN_TEMPERATURE_V1, margin: 0 };
        out.headroom = match nvml.margin {
            Some(get) if get(device, &mut margin) == NVML_SUCCESS => Some(margin.margin as f32),
            _ => ((nvml.threshold)(device, NVML_TEMPERATURE_THRESHOLD_SLOWDOWN, &mut value) == NVML_SUCCESS)
                .then_some(value as f32)
                .zip(out.temperature)
                .map(|(limit, t)| limit - t),
        };
        out.thermal = if reasons & (HW_THERMAL_SLOWDOWN | HW_SLOWDOWN) != 0 {
            Thermal::Critical
        } else {
            thermal_from_headroom(out.headroom)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thermal_follows_the_headroom() {
        assert_eq!(thermal_from_headroom(None), Thermal::Nominal);
        assert_eq!(thermal_from_headroom(Some(32.)), Thermal::Nominal);
        assert_eq!(thermal_from_headroom(Some(8.)), Thermal::Warm);
        assert_eq!(thermal_from_headroom(Some(0.)), Thermal::Throttling);
        assert_eq!(thermal_from_headroom(Some(-6.)), Thermal::Critical);
    }

    #[test]
    fn power_saving_profiles() {
        assert!(is_power_saving("low-power"));
        assert!(is_power_saving("quiet"));
        assert!(!is_power_saving("balanced"));
        assert!(!is_power_saving("performance"));
    }

    /// Lee las GPUs de este equipo: `cargo test -p midulive-platform -- --ignored reads_the_gpus --nocapture`.
    #[test]
    #[ignore = "lee las GPUs de este equipo"]
    fn reads_the_gpus() {
        let report = hw::report_blocking();
        let samples: Vec<Sample> = report.gpus.iter().map(sample).collect();
        for (gpu, s) in report.gpus.iter().zip(&samples) {
            println!("{}: {s:?}", gpu.name);
        }
        assert_eq!(samples.len(), report.gpus.len());
        assert!(samples.iter().any(|s| s.asleep || s.utilization.is_some() || s.temperature.is_some()));
    }
}
