//! Información y ajustes del proceso en Windows: CPU, memoria y datos del sistema.
//! La misma API que en Linux (que imita los `sysctl` de macOS que usa la app).

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessTimes, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, TerminateProcess,
};

/// Ejecuta `work` en un hilo propio llamado `name`, con captura de pánicos.
pub fn spawn_detached(name: &str, work: impl FnOnce() + Send + 'static) {
    let clean: String = name.chars().filter(|&c| c != '\0').collect();
    let spawned = std::thread::Builder::new().name(clean).spawn(move || {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
    });
    if let Err(e) = spawned {
        log::error!("No se pudo crear el hilo {name}: {e}");
    }
}

/// Segundos de CPU (usuario + sistema) que lleva consumidos el proceso.
pub fn cpu_time_secs() -> f64 {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: el pseudo-handle del proceso actual y cuatro FILETIME que el sistema rellena.
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return 0.0;
    }
    // Unidades de 100 ns.
    let secs = |t: FILETIME| ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) as f64 / 1e7;
    secs(kernel) + secs(user)
}

/// Clase de calidad de servicio de un hilo (en macOS, la QoS del sistema).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadQos {
    UserInteractive,
    UserInitiated,
    Utility,
}

/// Prioridad del hilo actual según su clase: las tareas de fondo, por debajo de la normal.
pub fn set_thread_qos(qos: ThreadQos) -> bool {
    match qos {
        ThreadQos::UserInteractive | ThreadQos::UserInitiated => true,
        // SAFETY: el pseudo-handle del hilo actual.
        ThreadQos::Utility => unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) != 0 },
    }
}

/// Memoria residente del proceso (el *working set*), en bytes.
pub fn phys_footprint() -> Option<u64> {
    // SAFETY: estructura de enteros; se inicializa a cero y el sistema la rellena.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    counters.cb = size;
    // SAFETY: el pseudo-handle del proceso actual y una estructura del tamaño indicado.
    (unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) } != 0).then_some(counters.WorkingSetSize as u64)
}

/// Equivalente de los `sysctl` de macOS que consulta la app.
pub fn sysctl_string(name: &str) -> Option<String> {
    match name {
        // Sin «Windows» delante: la app ya pone el nombre del sistema.
        "kern.osproductversion" => Some(os_version().0.trim_start_matches("Windows").trim().to_string()).filter(|v| !v.is_empty()),
        "machdep.cpu.brand_string" => std::env::var("PROCESSOR_IDENTIFIER").ok(),
        _ => None,
    }
}

/// Equivalente de los `sysctl` numéricos de macOS que consulta la app.
pub fn sysctl_u64(name: &str) -> Option<u64> {
    match name {
        "hw.memsize" => memory().map(|m| m.ullTotalPhys),
        // Junto a `hw.pagesize` da la memoria libre; aquí la página es de 1 KiB.
        "vm.page_free_count" => memory().map(|m| m.ullAvailPhys / 1024),
        "hw.pagesize" => Some(1024),
        "hw.logicalcpu" | "hw.physicalcpu" => std::thread::available_parallelism().ok().map(|n| n.get() as u64),
        _ => None,
    }
}

fn memory() -> Option<MEMORYSTATUSEX> {
    // SAFETY: estructura de enteros; se inicializa a cero y el sistema la rellena.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: estructura con su tamaño en `dwLength`, como pide la función.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status)
}

/// Mientras dura, el sistema no debería suspenderse. Todavía no hace nada en Windows.
pub struct Activity;

impl Activity {
    pub fn begin(_keep_display: bool, _reason: &str) -> Self {
        Self
    }
}

/// Versión del sistema para informes («Windows 11 24H2 (build 26100)») y su nombre corto.
pub fn os_version() -> (String, &'static str) {
    let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let build: Option<u32> = registry_string(key, "CurrentBuild").and_then(|b| b.parse().ok());
    // `ProductName` dice «Windows 10» también en Windows 11: lo que cuenta es la build.
    let name = match build {
        Some(b) if b >= 22000 => "Windows 11",
        Some(_) => "Windows 10",
        None => "Windows",
    };
    let mut text = name.to_string();
    if let Some(release) = registry_string(key, "DisplayVersion") {
        text = format!("{text} {release}");
    }
    if let Some(build) = build {
        text = format!("{text} (build {build})");
    }
    (text, "windows")
}

/// Un valor de texto de `HKEY_LOCAL_MACHINE\{key}`.
fn registry_string(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (key, value) = (wide(key), wide(value));
    let mut buf = [0u16; 256];
    let mut size = size_of_val(&buf) as u32;
    // SAFETY: clave y valor en UTF-16 terminados en nulo; el búfer y su tamaño en bytes.
    let status = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size)
    };
    if status != 0 {
        return None;
    }
    let len = (size as usize / 2).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..len])).filter(|s| !s.is_empty())
}

/// Termina el proceso ya, sin los destructores de salida de las DLL (como
/// `_exit` en Linux: los drivers de la GPU se desmontan en ellos).
pub fn exit_now(code: i32) -> ! {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    // SAFETY: termina el proceso actual; no vuelve.
    unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
    std::process::abort()
}

/// Ejecuta `hook` al terminar el proceso con `exit`.
pub fn at_exit(hook: fn()) {
    use std::sync::Mutex;
    static HOOKS: Mutex<Vec<fn()>> = Mutex::new(Vec::new());
    extern "C" fn run() {
        let hooks = HOOKS.lock().map(|mut h| std::mem::take(&mut *h)).unwrap_or_default();
        for hook in hooks.into_iter().rev() {
            hook();
        }
    }
    let Ok(mut hooks) = HOOKS.lock() else { return };
    let first = hooks.is_empty();
    hooks.push(hook);
    if first {
        // SAFETY: `run` es una función `extern "C"` sin argumentos, como pide `atexit`.
        let _ = unsafe { libc::atexit(run) };
    }
}

/// Espacio libre para este usuario en el disco de `dir`, en bytes.
pub fn free_disk_space(dir: &std::path::Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    // SAFETY: ruta en UTF-16 terminada en nulo; los dos totales que no se piden van nulos.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

/// Lanza `command` dentro de un «job» que se cierra con la app: si la app
/// muere, Windows cierra también el programa (y lo que este haya lanzado).
pub fn spawn_tied_to_app(mut command: std::process::Command) -> std::io::Result<std::process::Child> {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    // El «job» vive lo que la app (se guarda como número: los HANDLE no son `Sync`).
    static JOB: OnceLock<usize> = OnceLock::new();
    let job = *JOB.get_or_init(|| {
        // SAFETY: sin nombre ni atributos; `info` vive durante la llamada y su
        // tamaño es el que se pasa.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return 0;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            job as usize
        }
    });
    let child = command.spawn()?;
    if job != 0 {
        // SAFETY: los dos HANDLE son válidos: el del «job» no se cierra nunca
        // y el del proceso lo guarda `child`.
        unsafe {
            AssignProcessToJobObject(job as _, child.as_raw_handle() as _);
        }
    }
    Ok(child)
}

/// Si sigue en marcha el proceso `pid`.
pub fn is_running(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: sólo consulta; el HANDLE se cierra antes de salir.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(process, &mut code) != 0;
        CloseHandle(process);
        ok && code == STILL_ACTIVE as u32
    }
}
