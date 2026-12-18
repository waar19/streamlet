//! Información y ajustes del proceso en Linux: CPU, memoria y datos del sistema.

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
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `usage` es una estructura rusage que getrusage rellena.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return 0.0;
    }
    // SAFETY: estructura de enteros: inicializada a cero y rellenada por el sistema.
    let usage = unsafe { usage.assume_init() };
    let secs = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6;
    secs(usage.ru_utime) + secs(usage.ru_stime)
}

/// Clase de calidad de servicio de un hilo (en macOS, la QoS del sistema).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadQos {
    UserInteractive,
    UserInitiated,
    Utility,
}

/// Prioridad del hilo actual según su clase. Un proceso sin privilegios sólo
/// puede bajarla: los hilos con plazo de cada frame (composición, mezcla de
/// audio) la piden más alta al portal Realtime, que se la pide a rtkit (lo
/// mismo que hace PipeWire). Así un juego que llena la CPU no les quita el
/// turno. Si no hay portal, se quedan con la normal.
pub fn set_thread_qos(qos: ThreadQos) -> bool {
    let nice = match qos {
        ThreadQos::UserInteractive => {
            request_high_priority(current_tid());
            return true;
        }
        ThreadQos::UserInitiated => return true,
        ThreadQos::Utility => 5,
    };
    // SAFETY: con `who` 0 sólo cambia la prioridad del hilo que llama.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, nice) == 0 }
}

/// La prioridad que se pide para los hilos con plazo (como el servidor de audio).
const HIGH_PRIORITY_NICE: i32 = -11;

fn current_tid() -> u64 {
    // SAFETY: `gettid` no tiene requisitos.
    unsafe { libc::gettid() as u64 }
}

/// Nice que se pide, dentro del mínimo que permite rtkit.
fn high_priority_nice(min_nice: i32) -> i32 {
    HIGH_PRIORITY_NICE.max(min_nice).min(0)
}

/// Turno para hablar con el portal: dos peticiones a la vez (composición y
/// audio arrancan juntos) dejaban una colgada para siempre al abrir la
/// conexión con él.
fn portal_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Pide en otro hilo (D-Bus puede tardar) subir la prioridad del hilo `tid`.
fn request_high_priority(tid: u64) {
    let pid = std::process::id();
    let spawned = std::thread::Builder::new().name("midulive-priority".into()).spawn(move || {
        let _turn = portal_turn();
        let result: Result<i32, ashpd::Error> = pollster::block_on(async move {
            let portal = ashpd::desktop::realtime::Realtime::new().await?;
            let min = portal.min_nice_level().await.map(|n| -(n as i64) as i32).unwrap_or(HIGH_PRIORITY_NICE);
            let nice = high_priority_nice(min);
            portal.max_thread_high_priority_with_pid(pid, tid, nice).await?;
            Ok(nice)
        });
        match result {
            Ok(nice) => log::info!("Prioridad alta para el hilo {tid} (nice {nice})"),
            Err(e) => log::info!("Sin prioridad alta para el hilo {tid}: {e}"),
        }
    });
    if let Err(e) = spawned {
        log::warn!("No se pudo pedir la prioridad alta: {e}");
    }
}

/// Memoria residente del proceso, en bytes.
pub fn phys_footprint() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// Equivalente de los `sysctl` de macOS que consulta la app.
pub fn sysctl_string(name: &str) -> Option<String> {
    match name {
        "kern.osproductversion" => os_release("PRETTY_NAME"),
        "machdep.cpu.brand_string" => cpu_info("model name"),
        _ => None,
    }
}

/// Equivalente de los `sysctl` numéricos de macOS que consulta la app.
/// Núcleos físicos: pares (procesador, núcleo) distintos de `/proc/cpuinfo`.
fn physical_cores() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    let mut cores = std::collections::HashSet::new();
    let mut package = "0";
    for line in info.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        match key.trim() {
            "physical id" => package = value.trim(),
            "core id" => _ = cores.insert((package.to_string(), value.trim().to_string())),
            _ => {}
        }
    }
    (!cores.is_empty()).then_some(cores.len() as u64)
}

pub fn sysctl_u64(name: &str) -> Option<u64> {
    match name {
        "hw.memsize" => mem_info("MemTotal:").map(|kb| kb * 1024),
        // Junto a `hw.pagesize` da la memoria libre; aquí la página es de 1 KiB.
        "vm.page_free_count" => mem_info("MemAvailable:"),
        "hw.pagesize" => Some(1024),
        "hw.logicalcpu" => std::thread::available_parallelism().ok().map(|n| n.get() as u64),
        "hw.physicalcpu" => physical_cores().or_else(|| sysctl_u64("hw.logicalcpu")),
        _ => None,
    }
}

fn os_release(key: &str) -> Option<String> {
    let text = std::fs::read_to_string("/etc/os-release").ok()?;
    let value = text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='))?;
    Some(value.trim_matches('"').to_string())
}

fn cpu_info(key: &str) -> Option<String> {
    let text = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    let line = text.lines().find(|l| l.starts_with(key))?;
    Some(line.split_once(':')?.1.trim().to_string())
}

fn mem_info(key: &str) -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    text.lines().find_map(|l| l.strip_prefix(key))?.split_whitespace().next()?.parse().ok()
}

/// Mientras dura, el sistema no debería suspenderse. Todavía no hace nada en Linux
/// (pendiente: inhibir el reposo con el portal Inhibit de xdg-desktop-portal).
/// Mientras dura, el escritorio no suspende el equipo ni (con `keep_display`)
/// apaga la pantalla por inactividad: apagada, la captura se queda en negro.
/// Va por el portal Inhibit, que lo entiende GNOME, KDE y los demás.
pub struct Activity {
    stop: Option<futures_channel::oneshot::Sender<()>>,
}

impl Activity {
    pub fn begin(keep_display: bool, reason: &str) -> Self {
        use ashpd::desktop::inhibit::{InhibitFlags, InhibitOptions, InhibitProxy};
        let (stop, stopped) = futures_channel::oneshot::channel::<()>();
        let reason = reason.to_string();
        let spawned = std::thread::Builder::new().name("midulive-inhibit".into()).spawn(move || {
            let mut flags = ashpd::enumflags2::BitFlags::from(InhibitFlags::Suspend);
            if keep_display {
                flags |= InhibitFlags::Idle;
            }
            let opened = {
                let _turn = portal_turn();
                pollster::block_on(async {
                    let proxy = InhibitProxy::new().await?;
                    proxy.inhibit(None, flags, InhibitOptions::default().set_reason(reason.as_str())).await
                })
            };
            let result = opened.and_then(|request| {
                log::info!("Reposo bloqueado mientras se emite o graba (pantalla: {keep_display})");
                // Hasta que se suelte la actividad (o se caiga el emisor).
                pollster::block_on(async move {
                    let _ = stopped.await;
                    request.close().await
                })
            });
            if let Err(e) = result {
                log::info!("No se pudo bloquear el reposo: {e}");
            }
        });
        if let Err(e) = spawned {
            log::warn!("No se pudo bloquear el reposo: {e}");
        }
        Self { stop: Some(stop) }
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

#[cfg(test)]
mod priority_tests {
    use super::high_priority_nice;

    /// Se pide -11 salvo que rtkit permita menos; nunca por encima de 0.
    #[test]
    fn the_requested_nice_respects_rtkit() {
        assert_eq!(high_priority_nice(-15), -11);
        assert_eq!(high_priority_nice(-5), -5);
        assert_eq!(high_priority_nice(3), 0);
    }
}

/// Versión del sistema para informes («Ubuntu 26.04 LTS») y su nombre corto.
pub fn os_version() -> (String, &'static str) {
    (os_release("PRETTY_NAME").unwrap_or_else(|| "Linux".into()), "linux")
}

/// Termina el proceso ya, sin los destructores de salida de las librerías.
///
/// Los controladores de la GPU (NVIDIA, Mesa) se desmontan en esos
/// destructores; si un hilo de la app aún suelta texturas o compone en ese
/// momento, el proceso se cae al cerrar. La app deja antes escrito lo que
/// importa (registro, grabaciones).
pub fn exit_now(code: i32) -> ! {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    // SAFETY: `_exit` sólo termina el proceso; no toca memoria de Rust.
    unsafe { libc::_exit(code) }
}

/// Ejecuta `hook` al terminar el proceso con `exit` (antes que los destructores
/// de las librerías cargadas hasta ese momento: van en orden inverso).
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

/// Lanza `command` de forma que el programa muera si muere la app, para no
/// dejar huérfanos. En Linux usa `PR_SET_PDEATHSIG`, que va ligado al *hilo*
/// que lanza el proceso, no a la app: por eso todos se lanzan desde un hilo que
/// vive lo mismo que la app. En otros sistemas sólo lo lanza.
pub fn spawn_tied_to_app(command: std::process::Command) -> std::io::Result<std::process::Child> {
    #[cfg(target_os = "linux")]
    {
        use std::process::{Child, Command};
        use std::sync::mpsc::{Sender, channel};
        use std::sync::{Mutex, OnceLock};
        type Request = (Command, Sender<std::io::Result<Child>>);
        static LAUNCHER: OnceLock<Mutex<Sender<Request>>> = OnceLock::new();
        let launcher = LAUNCHER.get_or_init(|| {
            let (tx, rx) = channel::<Request>();
            std::thread::Builder::new()
                .name("midulive-launcher".into())
                .spawn(move || {
                    use std::os::unix::process::CommandExt;
                    for (mut command, reply) in rx {
                        // SAFETY: el cierre sólo llama a `prctl`, que es seguro
                        // tras `fork` (no reserva memoria ni toma cerrojos).
                        unsafe {
                            command.pre_exec(|| {
                                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                                Ok(())
                            });
                        }
                        let _ = reply.send(command.spawn());
                    }
                })
                .expect("hilo que lanza programas");
            Mutex::new(tx)
        });
        let (reply, result) = channel();
        let sent = launcher.lock().map(|tx| tx.send((command, reply)).is_ok()).unwrap_or(false);
        if !sent {
            return Err(std::io::Error::other("no se pudo lanzar el programa"));
        }
        result.recv().unwrap_or_else(|_| Err(std::io::Error::other("no se pudo lanzar el programa")))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut command = command;
        command.spawn()
    }
}

/// Si sigue en marcha el proceso `pid`.
pub fn is_running(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}
