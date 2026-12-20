//! Uso de cada GPU en Windows, con los contadores de rendimiento del sistema
//! («GPU Engine», los mismos que el Administrador de tareas): el motor 3D, el
//! codificador y el decodificador de vídeo, en %. Cada contador lleva el LUID
//! de su adaptador, que es el `pci` de `hw::Gpu` en Windows.
//!
//! Con una sola NVIDIA activa se añaden las lecturas opcionales de NVML.

use super::hw;
use std::collections::HashMap;
use std::sync::{Mutex, Once};
use std::time::Duration;
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery,
    PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};

/// Cuánto se acerca una GPU a bajar su frecuencia por calor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Thermal {
    #[default]
    Nominal,
    Warm,
    Throttling,
    Critical,
}

/// Una lectura de una GPU (los mismos campos que en Linux).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    pub pci: String,
    pub asleep: bool,
    pub utilization: Option<f32>,
    pub encoder: Option<f32>,
    pub decoder: Option<f32>,
    pub temperature: Option<f32>,
    pub headroom: Option<f32>,
    pub clock_mhz: Option<u32>,
    pub power_w: Option<f32>,
    /// Motor más ocupado de cada tipo, sólo para el PID de Streamlet.
    pub process: Option<ProcessUsage>,
    pub thermal: Thermal,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProcessUsage {
    pub render: f32,
    pub encode: f32,
    pub copy: f32,
}

static LATEST: Mutex<Vec<Sample>> = Mutex::new(Vec::new());
static PRESSURE: AtomicBool = AtomicBool::new(false);

pub fn under_pressure() -> bool {
    PRESSURE.load(Ordering::Relaxed)
}

#[derive(Default)]
struct Pressure {
    limited: bool,
    ticks: u8,
}

impl Pressure {
    fn update(&mut self, samples: &[Sample]) -> bool {
        let threshold = if self.limited { 85.0 } else { 95.0 };
        // Margen preventivo para la vista previa. No es una alarma del
        // controlador ni modifica los límites térmicos de la tarjeta.
        let temperature = if self.limited { 80.0 } else { 83.0 };
        let busy = samples.iter().any(|s| {
            s.thermal >= Thermal::Throttling
                || s.utilization.is_some_and(|u| u >= threshold)
                || s.temperature.is_some_and(|t| t >= temperature)
        });
        self.ticks = if busy == self.limited { 0 } else { self.ticks + 1 };
        if self.ticks >= if busy { 3 } else { 10 } {
            self.limited = busy;
            self.ticks = 0;
        }
        self.limited
    }
}

type Device = *mut std::ffi::c_void;
type Sensor = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;
type Reasons = unsafe extern "C" fn(Device, *mut u64) -> i32;
type Power = unsafe extern "C" fn(Device, *mut u32) -> i32;

/// Sólo se usa desde el hilo de PDH. No se emparejan adaptadores por el
/// orden de enumeración si hay más de una NVIDIA en DXGI o en NVML.
struct Nvidia {
    device: Device,
    temperature: Sensor,
    clock: Sensor,
    power: Option<Power>,
    reasons: Reasons,
}

impl Nvidia {
    fn open() -> Option<Self> {
        let lib = super::dl::Library::system("nvml.dll")?;
        // SAFETY: firmas de nvml.h. DLL y sesión viven hasta el cierre del proceso.
        unsafe {
            let init: unsafe extern "C" fn() -> i32 = lib.get(c"nvmlInit_v2")?;
            let count: unsafe extern "C" fn(*mut u32) -> i32 = lib.get(c"nvmlDeviceGetCount_v2")?;
            let get: unsafe extern "C" fn(u32, *mut Device) -> i32 = lib.get(c"nvmlDeviceGetHandleByIndex_v2")?;
            let mut n = 0;
            let mut device = std::ptr::null_mut();
            if init() != 0 || count(&mut n) != 0 || n != 1 || get(0, &mut device) != 0 || device.is_null() {
                return None;
            }
            Some(Self {
                device,
                temperature: lib.get(c"nvmlDeviceGetTemperature")?,
                clock: lib.get(c"nvmlDeviceGetClockInfo")?,
                power: lib.get(c"nvmlDeviceGetPowerUsage"),
                reasons: lib.get(c"nvmlDeviceGetCurrentClocksEventReasons")
                    .or_else(|| lib.get(c"nvmlDeviceGetCurrentClocksThrottleReasons"))?,
            })
        }
    }

    fn sample(&self, out: &mut Sample) {
        let (mut value, mut reasons) = (0, 0);
        // SAFETY: handle de NVML, sensor GPU y reloj de gráficos (ambos 0).
        unsafe {
            if (self.temperature)(self.device, 0, &mut value) == 0 {
                out.temperature = Some(value as f32);
            }
            if (self.clock)(self.device, 0, &mut value) == 0 {
                out.clock_mhz = Some(value);
            }
            if let Some(read) = self.power && read(self.device, &mut value) == 0 {
                out.power_w = Some(value as f32 / 1000.);
            }
            if (self.reasons)(self.device, &mut reasons) == 0 {
                out.thermal = thermal_state(reasons);
            }
        }
    }
}

fn thermal_state(reasons: u64) -> Thermal {
    // Sólo HW Thermal Slowdown y SW Thermal Slowdown. El límite de potencia
    // y HW Slowdown genérico no identifican un problema de temperatura.
    if reasons & 0x40 != 0 { Thermal::Critical }
    else if reasons & 0x20 != 0 { Thermal::Throttling }
    else { Thermal::Nominal }
}

#[test]
fn heat_alone_limits_preview_without_claiming_driver_throttling() {
    let mut p = Pressure::default();
    let mut tick = |temperature| p.update(&[Sample { temperature, ..Default::default() }]);
    for t in [83., 82., 84., 83.] { assert!(!tick(Some(t))); }
    assert!(tick(Some(83.)));
    for _ in 0..12 { assert!(tick(Some(80.))); }
    for _ in 0..9 { assert!(tick(Some(79.))); }
    assert!(!tick(None));
}

#[test]
fn thermal_and_load_have_hysteresis() {
    assert_eq!(thermal_state(0x0c), Thermal::Nominal);
    assert_eq!(thermal_state(0x24), Thermal::Throttling);
    assert_eq!(thermal_state(0x60), Thermal::Critical);
    let mut p = Pressure::default();
    let mut gpu = Sample { utilization: Some(96.), ..Default::default() };
    let mut tick = |s: &Sample| p.update(std::slice::from_ref(s));
    assert!(!tick(&gpu));
    assert!(!tick(&gpu));
    assert!(tick(&gpu));
    gpu.utilization = Some(88.);
    assert!(tick(&gpu));
    gpu.utilization = None;
    for _ in 0..9 { assert!(tick(&gpu)); }
    assert!(!tick(&gpu));
    gpu.thermal = Thermal::Throttling;
    assert!(!tick(&gpu));
    assert!(!tick(&gpu));
    assert!(tick(&gpu));
}

/// Las últimas lecturas, en el orden de `hw::report().gpus`. Vacío hasta que
/// termina la detección del hardware y llega la primera vuelta.
pub fn latest() -> Vec<Sample> {
    static START: Once = Once::new();
    START.call_once(|| {
        let spawned = std::thread::Builder::new().name("midulive-gpu-monitor".into()).spawn(|| {
            let report = hw::report_blocking();
            let Some(counters) = Counters::open() else {
                log::warn!("Los contadores de uso de la GPU no están disponibles");
                return;
            };
            let single_nvidia = report.gpus.iter().filter(|g| g.vendor == hw::Vendor::Nvidia).count() == 1;
            let nvml = std::cell::OnceCell::new();
            let mut pressure = Pressure::default();
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let usage = counters.read();
                let samples: Vec<Sample> = report
                    .gpus
                    .iter()
                    .map(|gpu| {
                        let usage = usage.get(&gpu.pci.to_ascii_uppercase());
                        let mut sample = Sample {
                            pci: gpu.pci.clone(),
                            utilization: usage.map(|u| u.render),
                            encoder: usage.map(|u| u.encode),
                            decoder: usage.map(|u| u.decode),
                            process: usage.map(|u| u.process),
                            ..Sample::default()
                        };
                        if single_nvidia && gpu.vendor == hw::Vendor::Nvidia
                            && usage.is_some_and(|u| u.render.max(u.encode).max(u.decode) > 0.)
                            && let Some(driver) = nvml.get_or_init(Nvidia::open)
                        {
                            driver.sample(&mut sample);
                        }
                        sample
                    })
                    .collect();
                let limited = pressure.update(&samples);
                if PRESSURE.swap(limited, Ordering::Relaxed) != limited {
                    log::info!("Presión de GPU sostenida: {limited}");
                }
                *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = samples;
            }
        });
        if let Err(e) = spawned {
            log::warn!("No se pudo arrancar la lectura de las GPUs: {e}");
        }
    });
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// El plan de energía. No se lee en Windows.
pub fn power_profile() -> Option<String> {
    None
}

/// Si el perfil de energía limita el rendimiento.
pub fn is_power_saving(profile: &str) -> bool {
    matches!(profile, "low-power" | "quiet" | "cool")
}

/// Uso de una GPU (%).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Usage {
    render: f32,
    encode: f32,
    decode: f32,
    process: ProcessUsage,
}

/// La consulta «\GPU Engine(*)\Utilization Percentage», abierta.
struct Counters {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

// SAFETY: los handles de PDH se usan sólo desde el hilo del monitor.
unsafe impl Send for Counters {}

impl Counters {
    fn open() -> Option<Self> {
        let path: Vec<u16> = r"\GPU Engine(*)\Utilization Percentage".encode_utf16().chain([0]).collect();
        let mut query: PDH_HQUERY = std::ptr::null_mut();
        let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
        // SAFETY: consulta local (sin origen de datos) con un contador; se cierra en `Drop`.
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                return None;
            }
            if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) != 0 {
                PdhCloseQuery(query);
                return None;
            }
            // Un porcentaje necesita dos lecturas: ésta es la primera.
            PdhCollectQueryData(query);
            Some(Self { query, counter })
        }
    }

    /// El uso por adaptador (clave: «LUID_0X…_0X…», en mayúsculas).
    fn read(&self) -> HashMap<String, Usage> {
        let mut items: Vec<(String, f64)> = Vec::new();
        // SAFETY: primero se pide el tamaño y luego se lee en un búfer de ese
        // tamaño, alineado para las estructuras que PDH escribe al principio.
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return HashMap::new();
            }
            let (mut size, mut count) = (0u32, 0u32);
            let status = PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, std::ptr::null_mut());
            if status != PDH_MORE_DATA || size == 0 {
                return HashMap::new();
            }
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            let first = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, first) != 0 {
                return HashMap::new();
            }
            for item in std::slice::from_raw_parts(first, count as usize) {
                // 0: dato válido; 1: dato nuevo.
                if item.FmtValue.CStatus > 1 || item.szName.is_null() {
                    continue;
                }
                let len = (0..).take_while(|&i| *item.szName.add(i) != 0).count();
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(item.szName, len));
                items.push((name, item.FmtValue.Anonymous.doubleValue));
            }
        }
        aggregate(&items, std::process::id())
    }
}

impl Drop for Counters {
    fn drop(&mut self) {
        // SAFETY: la consulta abierta en `open`.
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// Junta las instancias («pid_1234_luid_0x…_0x…_phys_0_eng_3_engtype_VideoEncode»)
/// como el Administrador de tareas: cada motor suma lo de todos los procesos y
/// cada tipo de motor da el más ocupado.
fn aggregate(items: &[(String, f64)], pid: u32) -> HashMap<String, Usage> {
    let mut engines: HashMap<(String, String, String), (f64, f64)> = HashMap::new();
    let prefix = format!("PID_{pid}_");
    for (name, value) in items {
        let upper = name.to_ascii_uppercase();
        let (Some(luid_at), Some(phys_at), Some(type_at)) = (upper.find("LUID_"), upper.find("_PHYS_"), upper.find("_ENGTYPE_")) else {
            continue;
        };
        if phys_at < luid_at || type_at < phys_at {
            continue;
        }
        let luid = upper[luid_at..phys_at].to_string();
        let engine = upper[phys_at..type_at].to_string();
        let kind = upper[type_at + "_ENGTYPE_".len()..].to_string();
        let (total, own) = engines.entry((luid, engine, kind)).or_default();
        *total += value;
        if upper.starts_with(&prefix) {
            *own += value;
        }
    }
    let mut usage: HashMap<String, Usage> = HashMap::new();
    for ((luid, _, kind), (total, own)) in engines {
        let total = total.clamp(0., 100.) as f32;
        let entry = usage.entry(luid).or_default();
        let own = own.clamp(0., 100.) as f32;
        match kind.as_str() {
            "3D" => entry.process.render = entry.process.render.max(own),
            "VIDEOENCODE" => entry.process.encode = entry.process.encode.max(own),
            "COPY" => entry.process.copy = entry.process.copy.max(own),
            _ => {}
        }
        let slot = match kind.as_str() {
            "3D" => &mut entry.render,
            "VIDEOENCODE" => &mut entry.encode,
            "VIDEODECODE" => &mut entry.decode,
            _ => continue,
        };
        *slot = slot.max(total);
    }
    usage
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_add_up_per_process_and_the_busiest_counts() {
        let luid = "luid_0x00000000_0x0000D2C1";
        let items = [
            (format!("pid_10_{luid}_phys_0_eng_0_engtype_3D"), 20.),
            (format!("pid_11_{luid}_phys_0_eng_0_engtype_3D"), 15.),
            (format!("pid_11_{luid}_phys_0_eng_1_engtype_3D"), 30.),
            (format!("pid_12_{luid}_phys_0_eng_4_engtype_VideoEncode"), 42.5),
            (format!("pid_12_{luid}_phys_0_eng_5_engtype_Copy"), 99.),
            ("basura".to_string(), 50.),
        ];
        let usage = aggregate(&items, 11);
        let gpu = usage[&luid.to_ascii_uppercase()];
        assert_eq!(gpu, Usage { render: 35., encode: 42.5, decode: 0.,
            process: ProcessUsage { render: 30., encode: 0., copy: 0. } });
        let other = aggregate(&items, 12);
        assert_eq!(other[&luid.to_ascii_uppercase()].process, ProcessUsage { render: 0., encode: 42.5, copy: 99. });
        assert_eq!(aggregate(&items, 1)[&luid.to_ascii_uppercase()].process, ProcessUsage::default());
    }
}
