//! Uso, temperatura y consumo de cada GPU. Fase 0 del port a Windows: todavía
//! no se lee nada (llegará con DXGI y NVML), así que el panel de GPU queda vacío.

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

/// Las últimas lecturas: de momento, ninguna.
pub fn latest() -> Vec<Sample> {
    Vec::new()
}

/// El plan de energía. De momento no se lee.
pub fn power_profile() -> Option<String> {
    None
}

/// Si el perfil de energía limita el rendimiento.
pub fn is_power_saving(profile: &str) -> bool {
    matches!(profile, "low-power" | "quiet" | "cool")
}
