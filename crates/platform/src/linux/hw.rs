//! Detección de GPUs y de los códecs que cada una codifica y decodifica.
//!
//! - GPUs: `/sys/class/drm/renderD*` (una por nodo de render), con su PCI, driver
//!   y si es la principal (`boot_vga`).
//! - VA-API (AMD, Intel; NVIDIA sólo con nvidia-vaapi-driver, y sólo decodifica):
//!   perfiles y puntos de entrada de `libva` en cada nodo de render.
//! - NVENC (NVIDIA con su driver propietario): sesión de prueba con la API de
//!   NVENC sobre un contexto CUDA; da los códecs, el tamaño máximo y si admite 10 bits.
//!
//! Se consulta al driver de verdad, sin suponer nada por el modelo: lo que sale
//! aquí es lo que el sistema acepta ahora mismo. Tarda unos cientos de ms (crear
//! el contexto CUDA): `start` lo hace en segundo plano al abrir la app.
//!
//! En Windows, las GPUs salen de `EnumDisplayDevices` y lo que codifica cada una
//! se prueba con su codificador de GStreamer (NVENC, AMF, Quick Sync y, para la
//! que no tenga ninguno, Media Foundation), codificando un par de frames.

#[cfg(target_os = "linux")]
use super::dl::Library;
#[cfg(target_os = "linux")]
use std::ffi::{CStr, c_char, c_int, c_void};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    Vp9,
}

impl Codec {
    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
            Codec::Av1 => "AV1",
            Codec::Vp9 => "VP9",
        }
    }
}

/// API con la que se usa el chip de vídeo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Api {
    Nvenc,
    VaApi,
    /// AMD en Windows.
    Amf,
    /// Intel Quick Sync en Windows.
    Qsv,
    /// El codificador de Windows, para la GPU que no tenga otra API.
    MediaFoundation,
}

impl Api {
    pub fn label(self) -> &'static str {
        match self {
            Api::Nvenc => "NVENC",
            Api::VaApi => "VA-API",
            Api::Amf => "AMD AMF",
            Api::Qsv => "Intel Quick Sync",
            Api::MediaFoundation => "Media Foundation",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Other(u16),
}

impl Vendor {
    /// Identificador PCI del fabricante (el que piden servicios como Twitch).
    pub fn pci_id(self) -> u16 {
        match self {
            Vendor::Nvidia => 0x10de,
            Vendor::Amd => 0x1002,
            Vendor::Intel => 0x8086,
            Vendor::Other(id) => id,
        }
    }

    fn from_pci(id: u16) -> Self {
        match id {
            0x10de => Vendor::Nvidia,
            0x1002 => Vendor::Amd,
            0x8086 => Vendor::Intel,
            other => Vendor::Other(other),
        }
    }
}

/// Un códec que el chip codifica.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoder {
    pub api: Api,
    pub codec: Codec,
    /// Admite 10 bits (HDR). `None`: la API no lo dice.
    pub ten_bit: Option<bool>,
    /// Tamaño máximo de imagen, si la API lo dice.
    pub max_size: Option<(u32, u32)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gpu {
    /// «NVIDIA GeForce RTX 4060 Laptop GPU», «AMD Radeon 780M Graphics»…
    pub name: String,
    pub vendor: Vendor,
    /// Id PCI del modelo (0x28e0…); 0 si no se sabe. Twitch lo pide para
    /// Enhanced Broadcasting y rechaza el 0.
    pub device_id: u16,
    /// Memoria propia de la gráfica y memoria del sistema que puede usar, en
    /// bytes (0 si no se sabe).
    pub dedicated_memory: u64,
    pub shared_memory: u64,
    /// Versión del driver («32.0.15.6094», «580.95.05»…); vacía si no se sabe.
    /// Twitch la pide para Enhanced Broadcasting.
    pub driver_version: String,
    /// Dirección PCI («0000:01:00.0»).
    pub pci: String,
    /// Driver del kernel («nvidia», «amdgpu», «i915», «xe», «nouveau»…).
    pub driver: String,
    /// `/dev/dri/renderD128`…
    pub render_node: PathBuf,
    /// La GPU con la que arrancó el sistema (la que suele pintar el escritorio).
    pub primary: bool,
    /// Lo que codifica, de mejor a peor API (NVENC antes que VA-API).
    pub encoders: Vec<Encoder>,
    /// Lo que decodifica por hardware (VA-API).
    pub decoders: Vec<Codec>,
    /// Por qué falta algo que esta GPU podría hacer (driver, paquetes).
    pub notes: Vec<String>,
}

impl Gpu {
    pub fn encodes(&self, codec: Codec) -> bool {
        self.encoders.iter().any(|e| e.codec == codec)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub gpus: Vec<Gpu>,
    /// Versión del driver de NVIDIA, si está cargado.
    pub nvidia_driver: Option<String>,
    /// libx264 instalada (H.264 por software).
    pub x264: bool,
}

impl Report {
    /// La GPU y el codificador por hardware que se usaría para `codec`: NVENC
    /// antes que VA-API y, a igualdad, la GPU dedicada antes que la integrada.
    pub fn best_encoder(&self, codec: Codec) -> Option<(&Gpu, &Encoder)> {
        self.gpus
            .iter()
            .flat_map(|gpu| gpu.encoders.iter().filter(move |e| e.codec == codec).map(move |e| (gpu, e)))
            .min_by_key(|(gpu, e)| (e.api, gpu.vendor != Vendor::Nvidia))
    }

    /// Resumen para el registro, una línea por GPU.
    pub fn summary(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.gpus.iter().map(describe).collect();
        if self.gpus.is_empty() {
            lines.push(if cfg!(windows) {
                "ninguna tarjeta gráfica con codificador conocido".into()
            } else {
                "ninguna GPU con nodo de render (/dev/dri/renderD*)".into()
            });
        }
        lines.push(format!("x264 (software): {}", if self.x264 { "sí" } else { "no" }));
        lines
    }
}

fn describe(gpu: &Gpu) -> String {
    let encoders = if gpu.encoders.is_empty() {
        "no codifica por hardware".to_string()
    } else {
        gpu.encoders
            .iter()
            .map(|e| {
                let ten = if e.ten_bit == Some(true) { " 10-bit" } else { "" };
                format!("{} {}{ten}", e.api.label(), e.codec.label())
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let decoders = gpu.decoders.iter().map(|c| c.label()).collect::<Vec<_>>().join(", ");
    let node = if gpu.render_node.as_os_str().is_empty() { String::new() } else { format!(" · {}", gpu.render_node.display()) };
    let mut line = format!(
        "{} [{}{node}{}] codifica: {encoders}",
        gpu.name,
        gpu.driver,
        if gpu.primary { " · principal" } else { "" },
    );
    if !decoders.is_empty() {
        line.push_str(&format!(" · decodifica: {decoders}"));
    }
    for note in &gpu.notes {
        line.push_str(&format!(" · {note}"));
    }
    line
}

static REPORT: OnceLock<Report> = OnceLock::new();

/// Empieza la detección en segundo plano (una vez por proceso).
pub fn start() {
    if REPORT.get().is_some() {
        return;
    }
    super::process::spawn_detached("midulive-hw-probe", || {
        report_blocking();
        // La prueba de cada codificador tarda (hasta 5 s si un driver se
        // atasca): mejor ahora que al pulsar «Iniciar transmisión».
        use super::video_encode as ve;
        for codec in [ve::Codec::H264, ve::Codec::Hevc] {
            // Media Foundation no se prueba por adelantado: con el driver de
            // NVIDIA, abrirlo después de haber usado NVENC hace que el proceso ya
            // no pueda abrir más sesiones de NVENC (NV_ENC_ERR_INVALID_VERSION):
            // la emisión se quedaba sin codificador de la gráfica. Se prueba sólo
            // si hace falta (cuando los de cada fabricante no sirven).
            for backend in ve::candidates(codec, true).into_iter().filter(|b| *b != ve::Backend::MediaFoundation) {
                ve::works(backend, codec);
            }
        }
    });
}

/// El resultado, si ya terminó la detección.
pub fn report() -> Option<&'static Report> {
    REPORT.get()
}

/// El resultado, detectando ahora si hace falta (bloquea; fuera del hilo de UI).
pub fn report_blocking() -> &'static Report {
    REPORT.get_or_init(|| {
        let started = std::time::Instant::now();
        let report = probe();
        log::info!("Hardware de vídeo detectado en {} ms:", started.elapsed().as_millis());
        for line in report.summary() {
            log::info!("  {line}");
        }
        report
    })
}

/// Nombre de la tarjeta gráfica que dibuja el escritorio principal (la
/// primera de DXGI). Rápido: no prueba codificadores.
#[cfg(windows)]
pub fn primary_gpu_name() -> Option<String> {
    windows_gpus::list().into_iter().find(|g| g.primary).map(|g| g.name)
}

/// Detecta todo ahora. En Windows, de momento, sólo si está x264.
#[cfg(windows)]
pub fn probe() -> Report {
    use super::video_encode::{self as ve, Backend};
    let x264 = super::gst_util::init().is_ok() && gstreamer::ElementFactory::find("x264enc").is_some();
    let mut gpus = windows_gpus::list();
    for gpu in &mut gpus {
        let api = match gpu.vendor {
            Vendor::Nvidia => Some((Api::Nvenc, Backend::Nvenc)),
            Vendor::Amd => Some((Api::Amf, Backend::Amf)),
            Vendor::Intel => Some((Api::Qsv, Backend::Qsv)),
            Vendor::Other(_) => None,
        };
        let Some((api, backend)) = api else { continue };
        for (codec, ve_codec) in [(Codec::H264, ve::Codec::H264), (Codec::Hevc, ve::Codec::Hevc)] {
            if ve::works(backend, ve_codec) {
                gpu.encoders.push(Encoder { api, codec, ten_bit: None, max_size: None });
            }
        }
    }
    // Media Foundation usa la GPU principal: sólo si ésta no tiene la API de su
    // fabricante, y nunca con NVENC en uso (ver `start`: lo dejaría inservible).
    let nvenc = gpus.iter().any(|g| g.encoders.iter().any(|e| e.api == Api::Nvenc));
    if let Some(gpu) = gpus.iter_mut().find(|g| g.primary).filter(|g| g.encoders.is_empty() && !nvenc) {
        for (codec, ve_codec) in [(Codec::H264, ve::Codec::H264), (Codec::Hevc, ve::Codec::Hevc)] {
            if ve::works(Backend::MediaFoundation, ve_codec) {
                gpu.encoders.push(Encoder { api: Api::MediaFoundation, codec, ten_bit: None, max_size: None });
            }
        }
    }
    for gpu in gpus.iter_mut().filter(|g| g.encoders.is_empty()) {
        gpu.notes.push(format!("{}: su codificador no respondió (¿driver actualizado?)", gpu.name));
    }
    Report { gpus, nvidia_driver: None, x264 }
}

/// Las tarjetas gráficas de Windows, en el orden de DXGI (la del escritorio
/// principal primero). Su `pci` es el LUID del adaptador («luid_0x…_0x…»), el
/// mismo nombre que usan los contadores de rendimiento (ver `gpu_monitor`).
#[cfg(windows)]
mod windows_gpus {
    use super::{Gpu, Vendor};
    use std::ffi::c_void;
    use std::path::PathBuf;
    use windows_sys::core::GUID;

    /// `DXGI_ADAPTER_DESC1` (windows-sys no incluye DXGI).
    #[repr(C)]
    struct AdapterDesc1 {
        description: [u16; 128],
        vendor_id: u32,
        device_id: u32,
        sub_sys_id: u32,
        revision: u32,
        dedicated_video_memory: usize,
        dedicated_system_memory: usize,
        shared_system_memory: usize,
        luid_low: u32,
        luid_high: i32,
        flags: u32,
    }

    const IID_IDXGI_FACTORY1: GUID = GUID::from_u128(0x770aae78_f26f_4dba_a829_253c83d1b387);
    const ADAPTER_FLAG_SOFTWARE: u32 = 2;
    // Posiciones en las tablas de métodos (IUnknown: 0-2; IDXGIObject: 3-6).
    const RELEASE: usize = 2;
    const ENUM_ADAPTERS1: usize = 12; // IDXGIFactory1
    const CHECK_INTERFACE_SUPPORT: usize = 9; // IDXGIAdapter
    const GET_DESC1: usize = 10; // IDXGIAdapter1
    /// Preguntar por IDXGIDevice devuelve la versión del driver de modo usuario.
    const IID_IDXGI_DEVICE: GUID = GUID::from_u128(0x54ec77fa_1377_44e6_8c32_88fd5f44c84c);

    /// La versión del driver como la muestra Windows: «32.0.15.6094».
    pub fn version_text(umd: i64) -> String {
        let v = umd as u64;
        format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xffff, (v >> 16) & 0xffff, v & 0xffff)
    }

    #[link(name = "dxgi")]
    unsafe extern "system" {
        fn CreateDXGIFactory1(riid: *const GUID, factory: *mut *mut c_void) -> i32;
    }

    /// El método `index` de la tabla del objeto COM `object`.
    unsafe fn method(object: *mut c_void, index: usize) -> *const c_void {
        // SAFETY: un objeto COM empieza por el puntero a su tabla de métodos.
        unsafe { *(*(object as *const *const *const c_void)).add(index) }
    }

    unsafe fn release(object: *mut c_void) {
        // SAFETY: `Release` de IUnknown, presente en todo objeto COM.
        unsafe {
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(method(object, RELEASE));
            release(object);
        }
    }

    pub fn list() -> Vec<Gpu> {
        let mut gpus = Vec::new();
        let mut factory: *mut c_void = std::ptr::null_mut();
        // SAFETY: IID de IDXGIFactory1 y puntero de salida; se libera al final.
        if unsafe { CreateDXGIFactory1(&IID_IDXGI_FACTORY1, &mut factory) } < 0 || factory.is_null() {
            log::warn!("DXGI no está disponible: no se pueden listar las tarjetas gráficas");
            return gpus;
        }
        for index in 0u32.. {
            let mut adapter: *mut c_void = std::ptr::null_mut();
            // SAFETY: `IDXGIFactory1::EnumAdapters1(index, &adapter)`; falla (DXGI_ERROR_NOT_FOUND) tras el último.
            let found = unsafe {
                let enum_adapters: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
                    std::mem::transmute(method(factory, ENUM_ADAPTERS1));
                enum_adapters(factory, index, &mut adapter)
            };
            if found < 0 || adapter.is_null() {
                break;
            }
            // SAFETY: estructura de datos simples; `IDXGIAdapter1::GetDesc1` la rellena y
            // `IDXGIAdapter::CheckInterfaceSupport` escribe un entero. El adaptador se libera.
            let (desc, umd) = unsafe {
                let mut desc: AdapterDesc1 = std::mem::zeroed();
                let get_desc: unsafe extern "system" fn(*mut c_void, *mut AdapterDesc1) -> i32 = std::mem::transmute(method(adapter, GET_DESC1));
                let ok = get_desc(adapter, &mut desc) >= 0;
                let mut umd: i64 = 0;
                let check: unsafe extern "system" fn(*mut c_void, *const GUID, *mut i64) -> i32 =
                    std::mem::transmute(method(adapter, CHECK_INTERFACE_SUPPORT));
                let umd = (check(adapter, &IID_IDXGI_DEVICE, &mut umd) >= 0 && umd != 0).then_some(umd);
                release(adapter);
                (ok.then_some(desc), umd)
            };
            let Some(desc) = desc else { continue };
            if desc.flags & ADAPTER_FLAG_SOFTWARE != 0 || desc.vendor_id == 0x1414 {
                continue; // «Microsoft Basic Render Driver» y otros adaptadores de software.
            }
            gpus.push(Gpu {
                name: text(&desc.description),
                vendor: Vendor::from_pci(desc.vendor_id as u16),
                device_id: desc.device_id as u16,
                dedicated_memory: desc.dedicated_video_memory as u64,
                shared_memory: desc.shared_system_memory as u64,
                driver_version: umd.map(version_text).unwrap_or_default(),
                pci: luid_key(desc.luid_high as u32, desc.luid_low),
                driver: "WDDM".into(),
                render_node: PathBuf::new(),
                primary: index == 0,
                encoders: Vec::new(),
                decoders: Vec::new(),
                notes: Vec::new(),
            });
        }
        // SAFETY: la fábrica creada arriba, que ya no se usa.
        unsafe { release(factory) };
        gpus
    }

    /// El nombre del adaptador en los contadores de rendimiento: `luid_0x00000000_0x0000D2C1`.
    pub fn luid_key(high: u32, low: u32) -> String {
        format!("luid_0x{high:08X}_0x{low:08X}")
    }

    fn text(wide: &[u16]) -> String {
        let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        String::from_utf16_lossy(&wide[..end]).trim().to_string()
    }
}


/// Detecta todo ahora (bloquea unos cientos de ms).
#[cfg(target_os = "linux")]
pub fn probe() -> Report {
    let mut gpus = list_gpus();
    for gpu in &mut gpus {
        va::probe(gpu);
    }
    let nvidia_driver = std::fs::read_to_string("/sys/module/nvidia/version").ok().map(|v| v.trim().to_string());
    if gpus.iter().any(|g| g.driver == "nvidia") {
        nvenc::probe(&mut gpus);
    }
    // amdgpu, i915, xe y nouveau van dentro del kernel: su versión es la de este.
    let kernel = read_trim(Path::new("/proc/sys/kernel/osrelease")).unwrap_or_default();
    for gpu in &mut gpus {
        gpu.driver_version = match (gpu.driver.as_str(), &nvidia_driver) {
            ("nvidia", Some(version)) => version.clone(),
            _ => read_trim(&Path::new("/sys/module").join(&gpu.driver).join("version")).unwrap_or_else(|| kernel.clone()),
        };
        if gpu.vendor == Vendor::Nvidia && gpu.driver == "nouveau" {
            gpu.notes.push("con el driver nouveau no hay NVENC: instala el driver de NVIDIA".into());
        }
        if gpu.name.is_empty() {
            gpu.name = pci_name(&gpu.pci).unwrap_or_else(|| format!("GPU {}", gpu.pci));
        }
        // NVENC primero: es el que se usaría.
        gpu.encoders.sort_by_key(|e| (e.api, e.codec));
    }
    Report { gpus, nvidia_driver, x264: has_x264() }
}

// ---------- GPUs (sysfs) ----------

#[cfg(target_os = "linux")]
fn read_trim(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

#[cfg(target_os = "linux")]
fn read_hex(path: &Path) -> Option<u16> {
    u16::from_str_radix(read_trim(path)?.trim_start_matches("0x"), 16).ok()
}

#[cfg(target_os = "linux")]
fn list_gpus() -> Vec<Gpu> {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else { return Vec::new() };
    let mut nodes: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("renderD"))
        .collect();
    nodes.sort();
    nodes
        .into_iter()
        .filter_map(|node| {
            let device = Path::new("/sys/class/drm").join(&node).join("device");
            let pci = std::fs::canonicalize(&device).ok()?.file_name()?.to_str()?.to_string();
            let vendor = Vendor::from_pci(read_hex(&device.join("vendor"))?);
            let driver = std::fs::read_link(device.join("driver"))
                .ok()
                .and_then(|p| Some(p.file_name()?.to_str()?.to_string()))
                .unwrap_or_default();
            Some(Gpu {
                name: String::new(),
                vendor,
                device_id: read_hex(&device.join("device")).unwrap_or(0),
                // amdgpu dice la VRAM; los demás drivers, no.
                dedicated_memory: read_trim(&device.join("mem_info_vram_total")).and_then(|v| v.parse().ok()).unwrap_or(0),
                shared_memory: 0,
                driver_version: String::new(),
                pci,
                driver,
                render_node: Path::new("/dev/dri").join(&node),
                primary: read_trim(&device.join("boot_vga")).as_deref() == Some("1"),
                encoders: Vec::new(),
                decoders: Vec::new(),
                notes: Vec::new(),
            })
        })
        .collect()
}

/// Nombre del modelo según la base de datos PCI del sistema (hwdata).
#[cfg(target_os = "linux")]
fn pci_name(pci: &str) -> Option<String> {
    let device = Path::new("/sys/bus/pci/devices").join(pci);
    let vendor = read_hex(&device.join("vendor"))?;
    let product = read_hex(&device.join("device"))?;
    let db = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"].iter().find_map(|p| std::fs::read_to_string(p).ok())?;
    pci_name_in(&db, vendor, product)
}

#[cfg(target_os = "linux")]
fn pci_name_in(db: &str, vendor: u16, product: u16) -> Option<String> {
    let (vendor_hex, product_hex) = (format!("{vendor:04x}"), format!("{product:04x}"));
    let mut vendor_name = None;
    for line in db.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if !line.starts_with('\t') {
            if vendor_name.is_some() {
                break;
            }
            if let Some(name) = line.strip_prefix(&vendor_hex).and_then(|rest| rest.strip_prefix("  ")) {
                vendor_name = Some(name.trim().to_string());
            }
            continue;
        }
        if let Some(vendor) = &vendor_name
            && let Some(name) = line.strip_prefix('\t').and_then(|l| l.strip_prefix(&product_hex)).and_then(|r| r.strip_prefix("  "))
        {
            return Some(format!("{vendor} {}", name.trim()));
        }
    }
    vendor_name
}

/// libx264 en las carpetas de bibliotecas del sistema.
#[cfg(target_os = "linux")]
fn has_x264() -> bool {
    ["/usr/lib/x86_64-linux-gnu", "/usr/lib/aarch64-linux-gnu", "/usr/lib64", "/usr/lib", "/usr/local/lib"].iter().any(|dir| {
        std::fs::read_dir(dir).is_ok_and(|entries| {
            entries.filter_map(Result::ok).any(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("libx264.so")))
        })
    })
}

// ---------- VA-API ----------

#[cfg(target_os = "linux")]
mod va {
    use super::*;

    type Display = *mut c_void;
    type Status = c_int;
    type MessageCallback = Option<unsafe extern "C" fn(*mut c_void, *const c_char)>;

    // Valores de `VAProfile` y `VAEntrypoint` (va/va.h).
    const PROFILE_H264_MAIN: i32 = 6;
    const PROFILE_H264_HIGH: i32 = 7;
    const PROFILE_H264_CONSTRAINED_BASELINE: i32 = 13;
    const PROFILE_HEVC_MAIN: i32 = 17;
    const PROFILE_HEVC_MAIN10: i32 = 18;
    const PROFILE_VP9_0: i32 = 19;
    const PROFILE_AV1_0: i32 = 32;
    const ENTRYPOINT_VLD: i32 = 1;
    const ENTRYPOINT_ENC_SLICE: i32 = 6;
    const ENTRYPOINT_ENC_SLICE_LP: i32 = 8;

    struct Api {
        get_display_drm: unsafe extern "C" fn(c_int) -> Display,
        initialize: unsafe extern "C" fn(Display, *mut c_int, *mut c_int) -> Status,
        terminate: unsafe extern "C" fn(Display) -> Status,
        vendor: unsafe extern "C" fn(Display) -> *const c_char,
        max_profiles: unsafe extern "C" fn(Display) -> c_int,
        query_profiles: unsafe extern "C" fn(Display, *mut i32, *mut c_int) -> Status,
        max_entrypoints: unsafe extern "C" fn(Display) -> c_int,
        query_entrypoints: unsafe extern "C" fn(Display, i32, *mut i32, *mut c_int) -> Status,
        set_error_callback: Option<unsafe extern "C" fn(Display, MessageCallback, *mut c_void) -> MessageCallback>,
        set_info_callback: Option<unsafe extern "C" fn(Display, MessageCallback, *mut c_void) -> MessageCallback>,
    }

    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            let va = Library::open(&["libva.so.2", "libva.so"])?;
            let drm = Library::open(&["libva-drm.so.2", "libva-drm.so"])?;
            // SAFETY: cada firma es la de va.h / va_drm.h para ese símbolo.
            let api = unsafe {
                Api {
                    get_display_drm: drm.get(c"vaGetDisplayDRM")?,
                    initialize: va.get(c"vaInitialize")?,
                    terminate: va.get(c"vaTerminate")?,
                    vendor: va.get(c"vaQueryVendorString")?,
                    max_profiles: va.get(c"vaMaxNumProfiles")?,
                    query_profiles: va.get(c"vaQueryConfigProfiles")?,
                    max_entrypoints: va.get(c"vaMaxNumEntrypoints")?,
                    query_entrypoints: va.get(c"vaQueryConfigEntrypoints")?,
                    set_error_callback: va.get(c"vaSetErrorCallback"),
                    set_info_callback: va.get(c"vaSetInfoCallback"),
                }
            };
            // `Library` no cierra nunca la biblioteca: los punteros siguen válidos.
            Some(api)
        })
        .as_ref()
    }

    /// libva escribe en stderr al abrir cada driver; aquí no interesa.
    unsafe extern "C" fn quiet(_context: *mut c_void, _message: *const c_char) {}

    pub(super) fn probe(gpu: &mut Gpu) {
        let Some(api) = api() else {
            if gpu.vendor != Vendor::Nvidia {
                gpu.notes.push("falta libva (VA-API): instala libva2 y libva-drm2".into());
            }
            return;
        };
        let file = match std::fs::OpenOptions::new().read(true).write(true).open(&gpu.render_node) {
            Ok(file) => file,
            Err(e) => {
                gpu.notes.push(format!("no se pudo abrir {}: {e}", gpu.render_node.display()));
                return;
            }
        };
        use std::os::fd::AsRawFd;
        // SAFETY: descriptor abierto de un nodo de render; `file` vive hasta después de vaTerminate.
        let display = unsafe { (api.get_display_drm)(file.as_raw_fd()) };
        if display.is_null() {
            return;
        }
        // SAFETY: pantalla recién creada; callbacks sin estado que no hacen nada.
        unsafe {
            if let Some(set) = api.set_error_callback {
                set(display, Some(quiet), std::ptr::null_mut());
            }
            if let Some(set) = api.set_info_callback {
                set(display, Some(quiet), std::ptr::null_mut());
            }
        }
        let (mut major, mut minor) = (0, 0);
        // SAFETY: pantalla válida y punteros de salida a variables locales.
        if unsafe { (api.initialize)(display, &mut major, &mut minor) } == 0 {
            query(api, display, gpu);
        } else if gpu.vendor != Vendor::Nvidia {
            // En NVIDIA es lo normal (sólo con nvidia-vaapi-driver, que sólo decodifica).
            gpu.notes.push("VA-API no se pudo iniciar: instala el driver VA de Mesa (mesa-va-drivers) o el de Intel (intel-media-va-driver)".into());
        }
        // SAFETY: pantalla de vaGetDisplayDRM; se termina una vez (también si falló vaInitialize).
        unsafe { (api.terminate)(display) };
        drop(file);
    }

    fn query(api: &Api, display: Display, gpu: &mut Gpu) {
        // SAFETY: pantalla iniciada.
        let vendor = unsafe { (api.vendor)(display) };
        if !vendor.is_null() && gpu.name.is_empty() {
            // SAFETY: cadena terminada en nulo que pertenece a libva mientras viva la pantalla.
            let vendor = unsafe { CStr::from_ptr(vendor) }.to_string_lossy();
            gpu.name = name_from_vendor(&vendor).unwrap_or_default();
        }
        // SAFETY: pantalla iniciada.
        let max = unsafe { (api.max_profiles)(display) }.clamp(0, 256);
        let mut profiles = vec![0i32; max as usize];
        let mut count: c_int = 0;
        // SAFETY: `profiles` tiene sitio para vaMaxNumProfiles perfiles.
        if unsafe { (api.query_profiles)(display, profiles.as_mut_ptr(), &mut count) } != 0 {
            return;
        }
        profiles.truncate(count.clamp(0, max) as usize);
        // SAFETY: pantalla iniciada.
        let max_entry = unsafe { (api.max_entrypoints)(display) }.clamp(0, 64);
        let entrypoints = |profile: i32| -> Vec<i32> {
            let mut list = vec![0i32; max_entry as usize];
            let mut n: c_int = 0;
            // SAFETY: `list` tiene sitio para vaMaxNumEntrypoints puntos de entrada.
            if unsafe { (api.query_entrypoints)(display, profile, list.as_mut_ptr(), &mut n) } != 0 {
                return Vec::new();
            }
            list.truncate(n.clamp(0, max_entry) as usize);
            list
        };
        let mut encodes: Vec<(Codec, bool)> = Vec::new();
        for &profile in &profiles {
            let codec = match profile {
                PROFILE_H264_MAIN | PROFILE_H264_HIGH | PROFILE_H264_CONSTRAINED_BASELINE => Codec::H264,
                PROFILE_HEVC_MAIN | PROFILE_HEVC_MAIN10 => Codec::Hevc,
                PROFILE_AV1_0 => Codec::Av1,
                PROFILE_VP9_0 => Codec::Vp9,
                _ => continue,
            };
            let points = entrypoints(profile);
            if points.contains(&ENTRYPOINT_VLD) && !gpu.decoders.contains(&codec) {
                gpu.decoders.push(codec);
            }
            if codec != Codec::Vp9 && points.iter().any(|p| *p == ENTRYPOINT_ENC_SLICE || *p == ENTRYPOINT_ENC_SLICE_LP) {
                encodes.push((codec, profile == PROFILE_HEVC_MAIN10));
            }
        }
        gpu.decoders.sort();
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            if encodes.iter().any(|(c, _)| *c == codec) {
                // AV1 Main incluye 10 bits en el mismo perfil: VA-API no lo distingue.
                let ten_bit = match codec {
                    Codec::Hevc => Some(encodes.iter().any(|(c, ten)| *c == codec && *ten)),
                    Codec::H264 => Some(false),
                    _ => None,
                };
                gpu.encoders.push(Encoder { api: super::Api::VaApi, codec, ten_bit, max_size: None });
            }
        }
    }

    /// «Mesa Gallium driver 26.2.4 for AMD Radeon 780M Graphics (radeonsi, phoenix, …)»
    /// → «AMD Radeon 780M Graphics». Los drivers de Intel no dan el modelo.
    pub(super) fn name_from_vendor(vendor: &str) -> Option<String> {
        let rest = vendor.split_once(" for ")?.1;
        let name = rest.split(" (").next()?.trim();
        (!name.is_empty()).then(|| name.to_string())
    }
}

// ---------- NVENC ----------

#[cfg(target_os = "linux")]
mod nvenc {
    use super::*;

    type CuResult = c_int;
    type CuDevice = c_int;
    type CuContext = *mut c_void;
    type NvStatus = c_int;

    /// Versión de la API de NVENC que se pide: la 12.0 (drivers 520 o posteriores).
    /// Las versiones nuevas del driver aceptan las anteriores.
    const API_MAJOR: u32 = 12;
    const API_MINOR: u32 = 0;
    const API_VERSION: u32 = API_MAJOR | (API_MINOR << 24);
    const fn struct_version(ver: u32) -> u32 {
        API_VERSION | (ver << 16) | (0x7 << 28)
    }
    const DEVICE_TYPE_CUDA: c_int = 1;
    // `NV_ENC_CAPS` (nvEncodeAPI.h).
    const CAPS_WIDTH_MAX: c_int = 16;
    const CAPS_HEIGHT_MAX: c_int = 17;
    const CAPS_SUPPORT_10BIT_ENCODE: c_int = 39;

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const H264: Guid = Guid { data1: 0x6bc8_2762, data2: 0x4e63, data3: 0x4ca4, data4: [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf] };
    const HEVC: Guid = Guid { data1: 0x790c_dc88, data2: 0x4522, data3: 0x4d7b, data4: [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03] };
    const AV1: Guid = Guid { data1: 0x0a35_2289, data2: 0x0aa7, data3: 0x4759, data4: [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54] };

    type OpenSessionEx = unsafe extern "C" fn(*mut OpenSessionParams, *mut *mut c_void) -> NvStatus;
    type GetGuidCount = unsafe extern "C" fn(*mut c_void, *mut u32) -> NvStatus;
    type GetGuids = unsafe extern "C" fn(*mut c_void, *mut Guid, u32, *mut u32) -> NvStatus;
    type GetCaps = unsafe extern "C" fn(*mut c_void, Guid, *mut CapsParam, *mut c_int) -> NvStatus;
    type DestroyEncoder = unsafe extern "C" fn(*mut c_void) -> NvStatus;

    /// `NV_ENCODE_API_FUNCTION_LIST`: versión, reservado y los punteros en este
    /// orden. Sólo se usan los de consulta; el resto queda como direcciones opacas.
    #[repr(C)]
    struct FunctionList {
        version: u32,
        reserved: u32,
        open_encode_session: *mut c_void,
        get_encode_guid_count: Option<GetGuidCount>,
        get_encode_profile_guid_count: *mut c_void,
        get_encode_profile_guids: *mut c_void,
        get_encode_guids: Option<GetGuids>,
        get_input_format_count: *mut c_void,
        get_input_formats: *mut c_void,
        get_encode_caps: Option<GetCaps>,
        // De nvEncGetEncodePresetCount (8) a nvEncUnmapInputResource (26).
        middle: [*mut c_void; 19],
        destroy_encoder: Option<DestroyEncoder>,
        invalidate_ref_frames: *mut c_void,
        open_encode_session_ex: Option<OpenSessionEx>,
        // Sitio de sobra para el resto de la estructura, que crece con cada versión.
        rest: [*mut c_void; 320],
    }

    #[repr(C)]
    struct OpenSessionParams {
        version: u32,
        device_type: c_int,
        device: *mut c_void,
        reserved: *mut c_void,
        api_version: u32,
        reserved1: [u32; 253],
        reserved2: [*mut c_void; 64],
    }

    #[repr(C)]
    struct CapsParam {
        version: u32,
        caps_to_query: c_int,
        reserved: [u32; 62],
    }

    struct Cuda {
        init: unsafe extern "C" fn(u32) -> CuResult,
        device_count: unsafe extern "C" fn(*mut c_int) -> CuResult,
        device_get: unsafe extern "C" fn(*mut CuDevice, c_int) -> CuResult,
        device_name: unsafe extern "C" fn(*mut c_char, c_int, CuDevice) -> CuResult,
        device_pci_bus_id: unsafe extern "C" fn(*mut c_char, c_int, CuDevice) -> CuResult,
        ctx_create: unsafe extern "C" fn(*mut CuContext, u32, CuDevice) -> CuResult,
        ctx_destroy: unsafe extern "C" fn(CuContext) -> CuResult,
    }

    struct Nvenc {
        max_version: unsafe extern "C" fn(*mut u32) -> NvStatus,
        create_instance: unsafe extern "C" fn(*mut FunctionList) -> NvStatus,
    }

    fn libraries() -> Result<(&'static Cuda, &'static Nvenc), &'static str> {
        static LIBS: OnceLock<Result<(Cuda, Nvenc), &'static str>> = OnceLock::new();
        let libs = LIBS.get_or_init(|| {
            let cuda = Library::open(&["libcuda.so.1", "libcuda.so"]).ok_or("falta libcuda (driver de NVIDIA)")?;
            let nvenc = Library::open(&["libnvidia-encode.so.1", "libnvidia-encode.so"])
                .ok_or("falta libnvidia-encode: instala el paquete libnvidia-encode de tu versión del driver")?;
            // SAFETY: cada firma es la de cuda.h / nvEncodeAPI.h para ese símbolo.
            let libs = unsafe {
                (|| {
                    Some((
                        Cuda {
                            init: cuda.get(c"cuInit")?,
                            device_count: cuda.get(c"cuDeviceGetCount")?,
                            device_get: cuda.get(c"cuDeviceGet")?,
                            device_name: cuda.get(c"cuDeviceGetName")?,
                            device_pci_bus_id: cuda.get(c"cuDeviceGetPCIBusId")?,
                            ctx_create: cuda.get(c"cuCtxCreate_v2")?,
                            ctx_destroy: cuda.get(c"cuCtxDestroy_v2")?,
                        },
                        Nvenc {
                            max_version: nvenc.get(c"NvEncodeAPIGetMaxSupportedVersion")?,
                            create_instance: nvenc.get(c"NvEncodeAPICreateInstance")?,
                        },
                    ))
                })()
            }
            .ok_or("el driver de NVIDIA no tiene las funciones esperadas")?;
            // `Library` no cierra nunca la biblioteca: los punteros siguen válidos.
            Ok(libs)
        });
        libs.as_ref().map(|(c, n)| (c, n)).map_err(|e| *e)
    }

    pub(super) fn probe(gpus: &mut [Gpu]) {
        let note_all = |gpus: &mut [Gpu], note: &str| {
            for gpu in gpus.iter_mut().filter(|g| g.driver == "nvidia") {
                gpu.notes.push(note.to_string());
            }
        };
        let (cuda, nvenc) = match libraries() {
            Ok(libs) => libs,
            Err(e) => return note_all(gpus, e),
        };
        let mut max: u32 = 0;
        // SAFETY: puntero de salida a una variable local.
        if unsafe { (nvenc.max_version)(&mut max) } != 0 || (max >> 4, max & 0xf) < (API_MAJOR, API_MINOR) {
            return note_all(gpus, "el driver de NVIDIA es demasiado antiguo para NVENC 12 (hace falta el 520 o posterior)");
        }
        // SAFETY: sin parámetros más allá de las banderas (0).
        if unsafe { (cuda.init)(0) } != 0 {
            return note_all(gpus, "CUDA no se pudo iniciar");
        }
        let mut count = 0;
        // SAFETY: puntero de salida a una variable local.
        if unsafe { (cuda.device_count)(&mut count) } != 0 {
            return;
        }
        for index in 0..count {
            let mut device: CuDevice = 0;
            // SAFETY: índice dentro de cuDeviceGetCount y puntero de salida local.
            if unsafe { (cuda.device_get)(&mut device, index) } != 0 {
                continue;
            }
            let text = |f: unsafe extern "C" fn(*mut c_char, c_int, CuDevice) -> CuResult| -> Option<String> {
                let mut buf = [0 as c_char; 128];
                // SAFETY: búfer de 128 bytes; CUDA escribe como mucho `len` bytes terminados en nulo.
                (unsafe { f(buf.as_mut_ptr(), buf.len() as c_int, device) } == 0)
                    // SAFETY: CUDA deja la cadena terminada en nulo dentro del búfer.
                    .then(|| unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned())
            };
            let Some(bus) = text(cuda.device_pci_bus_id) else { continue };
            let Some(gpu) = gpus.iter_mut().find(|g| g.pci.eq_ignore_ascii_case(&bus)) else { continue };
            if let Some(name) = text(cuda.device_name) {
                gpu.name = name;
            }
            match encoders(cuda, nvenc, device) {
                Ok(found) => gpu.encoders.extend(found),
                Err(e) => gpu.notes.push(e),
            }
        }
    }

    /// Abre una sesión de NVENC en `device` y pregunta qué códecs codifica.
    fn encoders(cuda: &Cuda, nvenc: &Nvenc, device: CuDevice) -> Result<Vec<Encoder>, String> {
        let mut context: CuContext = std::ptr::null_mut();
        // SAFETY: dispositivo válido de cuDeviceGet y puntero de salida local.
        if unsafe { (cuda.ctx_create)(&mut context, 0, device) } != 0 || context.is_null() {
            return Err("no se pudo crear un contexto CUDA".into());
        }
        let result = with_context(nvenc, context);
        // SAFETY: contexto creado arriba; se destruye una vez, después de cerrar la sesión.
        unsafe { (cuda.ctx_destroy)(context) };
        result
    }

    fn with_context(nvenc: &Nvenc, context: CuContext) -> Result<Vec<Encoder>, String> {
        // SAFETY: estructura de punteros y enteros; todo a cero es un valor válido (punteros nulos, `None`).
        let mut list: Box<FunctionList> = unsafe { Box::new(std::mem::zeroed()) };
        list.version = struct_version(2);
        // SAFETY: `list` tiene el formato y la versión de NV_ENCODE_API_FUNCTION_LIST (con sitio de sobra).
        if unsafe { (nvenc.create_instance)(&mut *list) } != 0 {
            return Err("NVENC no se pudo cargar".into());
        }
        let (Some(open), Some(count_guids), Some(get_guids), Some(get_caps), Some(destroy)) = (
            list.open_encode_session_ex,
            list.get_encode_guid_count,
            list.get_encode_guids,
            list.get_encode_caps,
            list.destroy_encoder,
        ) else {
            return Err("NVENC no da las funciones de consulta".into());
        };

        // SAFETY: estructura de enteros y punteros; a cero es válida.
        let mut params: Box<OpenSessionParams> = unsafe { Box::new(std::mem::zeroed()) };
        params.version = struct_version(1);
        params.device_type = DEVICE_TYPE_CUDA;
        params.device = context;
        params.api_version = API_VERSION;
        let mut encoder: *mut c_void = std::ptr::null_mut();
        // SAFETY: parámetros con la versión correcta y el contexto CUDA vivo; puntero de salida local.
        let status = unsafe { open(&mut *params, &mut encoder) };
        if status != 0 || encoder.is_null() {
            // 10: NV_ENC_ERR_OUT_OF_MEMORY, también cuando se agotan las sesiones de la GPU.
            return Err(format!("NVENC no abrió una sesión (error {status}): ¿otras apps están usando todas las sesiones?"));
        }
        let result = query(encoder, count_guids, get_guids, get_caps);
        // SAFETY: sesión abierta arriba; se cierra una vez.
        unsafe { destroy(encoder) };
        result
    }

    fn query(encoder: *mut c_void, count_guids: GetGuidCount, get_guids: GetGuids, get_caps: GetCaps) -> Result<Vec<Encoder>, String> {
        let mut count: u32 = 0;
        // SAFETY: sesión abierta y puntero de salida local.
        if unsafe { count_guids(encoder, &mut count) } != 0 {
            return Err("NVENC no lista sus códecs".into());
        }
        let count = count.min(32);
        let mut guids = vec![Guid { data1: 0, data2: 0, data3: 0, data4: [0; 8] }; count as usize];
        let mut filled: u32 = 0;
        // SAFETY: `guids` tiene sitio para `count` GUID.
        if unsafe { get_guids(encoder, guids.as_mut_ptr(), count, &mut filled) } != 0 {
            return Err("NVENC no lista sus códecs".into());
        }
        guids.truncate(filled.min(count) as usize);
        let cap = |guid: Guid, which: c_int| -> Option<i32> {
            let mut param = CapsParam { version: struct_version(1), caps_to_query: which, reserved: [0; 62] };
            let mut value: c_int = 0;
            // SAFETY: sesión abierta, GUID de un códec que la sesión acaba de dar y punteros locales.
            (unsafe { get_caps(encoder, guid, &mut param, &mut value) } == 0).then_some(value)
        };
        let mut found = Vec::new();
        for (guid, codec) in [(H264, Codec::H264), (HEVC, Codec::Hevc), (AV1, Codec::Av1)] {
            if !guids.contains(&guid) {
                continue;
            }
            let size = |which| cap(guid, which).filter(|v| (64..=65536).contains(v)).map(|v| v as u32);
            let max_size = size(CAPS_WIDTH_MAX).zip(size(CAPS_HEIGHT_MAX));
            let ten_bit = cap(guid, CAPS_SUPPORT_10BIT_ENCODE).map(|v| v != 0);
            found.push(Encoder { api: super::Api::Nvenc, codec, ten_bit, max_size });
        }
        Ok(found)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn names_from_the_va_vendor_string() {
        let mesa = "Mesa Gallium driver 26.2.4 for AMD Radeon 780M Graphics (radeonsi, phoenix, ACO, DRM 3.64)";
        assert_eq!(va::name_from_vendor(mesa).as_deref(), Some("AMD Radeon 780M Graphics"));
        assert_eq!(va::name_from_vendor("Intel iHD driver for Intel(R) Gen Graphics - 24.4.0"), Some("Intel(R) Gen Graphics - 24.4.0".into()));
        assert_eq!(va::name_from_vendor("Splitted-Desktop Systems VDPAU backend"), None);
    }

    #[test]
    fn names_from_the_pci_database() {
        let db = "# comentario\n10de  NVIDIA Corporation\n\t28e0  AD107M [GeForce RTX 4060 Max-Q / Mobile]\n\t\t1043 1234  subsistema\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t15bf  Phoenix1\n";
        assert_eq!(pci_name_in(db, 0x10de, 0x28e0).as_deref(), Some("NVIDIA Corporation AD107M [GeForce RTX 4060 Max-Q / Mobile]"));
        assert_eq!(pci_name_in(db, 0x1002, 0x15bf).as_deref(), Some("Advanced Micro Devices, Inc. [AMD/ATI] Phoenix1"));
        assert_eq!(pci_name_in(db, 0x1002, 0x0001).as_deref(), Some("Advanced Micro Devices, Inc. [AMD/ATI]"));
        assert_eq!(pci_name_in(db, 0x1234, 0x0001), None);
    }

    fn gpu(vendor: Vendor, encoders: Vec<Encoder>) -> Gpu {
        Gpu {
            name: format!("{vendor:?}"),
            vendor,
            device_id: 0,
            dedicated_memory: 0,
            shared_memory: 0,
            driver_version: String::new(),
            pci: String::new(),
            driver: String::new(),
            render_node: PathBuf::new(),
            primary: false,
            encoders,
            decoders: Vec::new(),
            notes: Vec::new(),
        }
    }

    #[test]
    fn prefers_nvenc_then_the_dedicated_gpu() {
        let enc = |api, codec| Encoder { api, codec, ten_bit: None, max_size: None };
        let report = Report {
            gpus: vec![
                gpu(Vendor::Amd, vec![enc(Api::VaApi, Codec::H264), enc(Api::VaApi, Codec::Av1)]),
                gpu(Vendor::Nvidia, vec![enc(Api::Nvenc, Codec::H264)]),
            ],
            nvidia_driver: None,
            x264: true,
        };
        let (best, encoder) = report.best_encoder(Codec::H264).unwrap();
        assert_eq!((best.vendor, encoder.api), (Vendor::Nvidia, Api::Nvenc));
        assert_eq!(report.best_encoder(Codec::Av1).unwrap().0.vendor, Vendor::Amd);
        assert!(report.best_encoder(Codec::Hevc).is_none());
    }

    /// Detecta en este equipo y lo imprime (`cargo test -p midulive-platform -- --ignored --nocapture`).
    #[test]
    #[ignore = "depende del hardware del equipo"]
    fn probe_this_machine() {
        let report = probe();
        for line in report.summary() {
            println!("{line}");
        }
        for gpu in &report.gpus {
            println!("{gpu:#?}");
        }
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::windows_gpus;

    #[test]
    fn driver_versions_read_like_device_manager() {
        assert_eq!(windows_gpus::version_text(0x0020_0000_000F_17E6), "32.0.15.6118");
        // Y las GPUs de verdad la traen (Twitch la pide).
        let gpus = windows_gpus::list();
        assert!(!gpus.is_empty());
        for gpu in gpus {
            println!("{}: {}", gpu.name, gpu.driver_version);
            assert_eq!(gpu.driver_version.split('.').count(), 4, "{}: {:?}", gpu.name, gpu.driver_version);
        }
    }
}
