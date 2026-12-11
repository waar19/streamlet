//! Uso de cada GPU en Windows, con los contadores de rendimiento del sistema
//! («GPU Engine», los mismos que el Administrador de tareas): el motor 3D, el
//! codificador y el decodificador de vídeo, en %. Cada contador lleva el LUID
//! de su adaptador, que es el `pci` de `hw::Gpu` en Windows.
//!
//! La temperatura, la frecuencia y el consumo no tienen una API común en
//! Windows (cada fabricante la suya): no se leen.

use super::hw;
use std::collections::HashMap;
use std::sync::{Mutex, Once};
use std::time::Duration;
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
    pub thermal: Thermal,
}

static LATEST: Mutex<Vec<Sample>> = Mutex::new(Vec::new());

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
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let usage = counters.read();
                let samples: Vec<Sample> = report
                    .gpus
                    .iter()
                    .map(|gpu| {
                        let usage = usage.get(&gpu.pci.to_ascii_uppercase()).copied().unwrap_or_default();
                        Sample {
                            pci: gpu.pci.clone(),
                            utilization: Some(usage.render),
                            encoder: Some(usage.encode),
                            decoder: Some(usage.decode),
                            ..Sample::default()
                        }
                    })
                    .collect();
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
        aggregate(&items)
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
fn aggregate(items: &[(String, f64)]) -> HashMap<String, Usage> {
    let mut engines: HashMap<(String, String, String), f64> = HashMap::new();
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
        *engines.entry((luid, engine, kind)).or_default() += value;
    }
    let mut usage: HashMap<String, Usage> = HashMap::new();
    for ((luid, _, kind), total) in engines {
        let total = total.clamp(0., 100.) as f32;
        let entry = usage.entry(luid).or_default();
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
        let usage = aggregate(&items);
        let gpu = usage[&luid.to_ascii_uppercase()];
        assert_eq!(gpu, Usage { render: 35., encode: 42.5, decode: 0. });
    }
}
