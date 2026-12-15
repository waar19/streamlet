//! La red y la energía del equipo: ajustes del socket de la emisión, cómo
//! sale a internet (cable, wifi, datos móviles) y si va con batería.

use std::net::TcpStream;
#[cfg(target_os = "linux")]
use std::path::Path;

/// Por dónde sale el equipo a internet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    Wired,
    Wireless,
    /// Datos móviles (un módem 4G/5G o el teléfono por USB).
    Mobile,
    /// No se sabe (VPN, una interfaz virtual…).
    Unknown,
}

/// La interfaz de la ruta por defecto en `/proc/net/route` (la de menor métrica).
#[cfg(target_os = "linux")]
fn default_interface(routes: &str) -> Option<String> {
    routes
        .lines()
        .skip(1)
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let (iface, dest, flags, metric) = (cols.first()?, cols.get(1)?, cols.get(3)?, cols.get(6)?);
            let up = u32::from_str_radix(flags, 16).ok()? & 1 != 0;
            (*dest == "00000000" && up).then(|| (metric.parse::<u32>().unwrap_or(u32::MAX), iface.to_string()))
        })
        .min()
        .map(|(_, iface)| iface)
}

/// Qué es la interfaz `iface` según `/sys/class/net`.
#[cfg(target_os = "linux")]
fn interface_kind(sys_net: &Path, iface: &str) -> LinkKind {
    let dir = sys_net.join(iface);
    let devtype = std::fs::read_to_string(dir.join("uevent"))
        .ok()
        .and_then(|u| u.lines().find_map(|l| l.strip_prefix("DEVTYPE=").map(str::to_string)));
    if dir.join("wireless").exists() || dir.join("phy80211").exists() || devtype.as_deref() == Some("wlan") {
        LinkKind::Wireless
    } else if matches!(devtype.as_deref(), Some("wwan")) || iface.starts_with("wwan") || iface.starts_with("rmnet") {
        LinkKind::Mobile
    } else if devtype.is_none() && dir.join("device").exists() {
        // Una tarjeta física sin otro tipo: Ethernet (también un adaptador USB).
        LinkKind::Wired
    } else {
        LinkKind::Unknown
    }
}

/// Cómo sale el equipo a internet ahora mismo.
#[cfg(target_os = "linux")]
pub fn link_kind() -> LinkKind {
    std::fs::read_to_string("/proc/net/route")
        .ok()
        .and_then(|routes| default_interface(&routes))
        .map_or(LinkKind::Unknown, |iface| interface_kind(Path::new("/sys/class/net"), &iface))
}

#[cfg(windows)]
pub fn link_kind() -> LinkKind {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestInterface, GetIfEntry2, MIB_IF_ROW2};
    // La interfaz por la que saldría un paquete a internet (1.1.1.1).
    let target = u32::from_ne_bytes([1, 1, 1, 1]);
    let mut index = 0u32;
    // SAFETY: `index` vive durante la llamada; la dirección va por valor.
    if unsafe { GetBestInterface(target, &raw mut index) } != 0 {
        return LinkKind::Unknown;
    }
    // SAFETY: MIB_IF_ROW2 es una estructura C sin invariantes: todo ceros vale.
    let mut row: MIB_IF_ROW2 = unsafe { std::mem::zeroed() };
    row.InterfaceIndex = index;
    // SAFETY: `row` vive durante la llamada y lleva el índice que pide la API.
    if unsafe { GetIfEntry2(&raw mut row) } != 0 {
        return LinkKind::Unknown;
    }
    windows_if_kind(row.Type)
}

/// El tipo de interfaz de Windows (`IF_TYPE_*`).
#[cfg(any(windows, test))]
fn windows_if_kind(if_type: u32) -> LinkKind {
    match if_type {
        6 => LinkKind::Wired,
        71 => LinkKind::Wireless,
        243 | 244 => LinkKind::Mobile,
        _ => LinkKind::Unknown,
    }
}

/// La energía del equipo: si tiene batería (un portátil) y si va con ella.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Power {
    pub has_battery: bool,
    pub on_battery: bool,
}

/// Lee `/sys/class/power_supply`: baterías del sistema (no las de un ratón)
/// y si algún cargador está enchufado.
#[cfg(target_os = "linux")]
fn power_from(dir: &Path) -> Power {
    let read = |path: std::path::PathBuf| std::fs::read_to_string(path).map(|s| s.trim().to_string()).unwrap_or_default();
    let mut power = Power::default();
    let mut plugged = false;
    let Ok(entries) = std::fs::read_dir(dir) else { return power };
    for entry in entries.flatten() {
        let path = entry.path();
        match read(path.join("type")).as_str() {
            "Battery" if read(path.join("scope")) != "Device" => {
                power.has_battery = true;
                if read(path.join("status")) == "Discharging" {
                    power.on_battery = true;
                }
            }
            "Mains" | "USB" if read(path.join("online")) == "1" => plugged = true,
            _ => {}
        }
    }
    power.on_battery &= !plugged;
    power
}

#[cfg(target_os = "linux")]
pub fn power() -> Power {
    power_from(Path::new("/sys/class/power_supply"))
}

#[cfg(windows)]
pub fn power() -> Power {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    // SAFETY: estructura C sin invariantes; todo ceros vale.
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: `status` vive durante la llamada.
    if unsafe { GetSystemPowerStatus(&raw mut status) } == 0 {
        return Power::default();
    }
    // 128: sin batería; 255: no se sabe.
    let has_battery = status.BatteryFlag != 128 && status.BatteryFlag != 255;
    Power { has_battery, on_battery: has_battery && status.ACLineStatus == 0 }
}

/// El control de congestión TCP del sistema («cubic», «bbr»…).
#[cfg(target_os = "linux")]
pub fn congestion_control() -> Option<String> {
    let text = std::fs::read_to_string("/proc/sys/net/ipv4/tcp_congestion_control").ok()?;
    Some(text.trim().to_string()).filter(|s| !s.is_empty())
}

/// ¿Puede una app elegir BBR para sus sockets sin privilegios? (Entonces la
/// emisión ya lo usa aunque el sistema tenga otro por defecto.)
#[cfg(target_os = "linux")]
pub fn bbr_allowed() -> bool {
    std::fs::read_to_string("/proc/sys/net/ipv4/tcp_allowed_congestion_control").is_ok_and(|s| s.split_whitespace().any(|c| c == "bbr"))
}

/// ¿Tiene el sistema BBR, cargado o como módulo del núcleo?
#[cfg(target_os = "linux")]
pub fn bbr_installed() -> bool {
    let loaded = std::fs::read_to_string("/proc/sys/net/ipv4/tcp_available_congestion_control")
        .is_ok_and(|s| s.split_whitespace().any(|c| c == "bbr"));
    loaded
        || std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|release| {
            let dir = std::path::Path::new("/lib/modules").join(release.trim()).join("kernel/net/ipv4");
            std::fs::read_dir(dir).is_ok_and(|entries| {
                entries.flatten().any(|e| e.file_name().to_string_lossy().starts_with("tcp_bbr.ko"))
            })
        })
}

/// Bytes sin enviar que el núcleo guarda como mucho en un socket de emisión.
/// Linux deja crecer el búfer hasta varios MB (segundos de vídeo a poco que
/// baje la subida): la app no veía el atasco hasta que ya era tarde. Con este
/// límite la cola propia se llena enseguida y el bitrate baja a tiempo.
pub const UNSENT_LIMIT: u32 = 256 * 1024;

/// Aplica [`UNSENT_LIMIT`]. En Windows no hace falta: su búfer se ajusta al
/// retardo de la conexión y no acumula segundos.
#[cfg(target_os = "linux")]
pub fn limit_unsent(sock: &TcpStream) -> bool {
    use std::os::fd::AsRawFd;
    let value: libc::c_int = UNSENT_LIMIT as libc::c_int;
    // SAFETY: el descriptor es de un socket abierto que `sock` mantiene vivo
    // durante la llamada, y el valor es un `c_int` del tamaño indicado.
    let result = unsafe {
        libc::setsockopt(
            sock.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_NOTSENT_LOWAT,
            (&raw const value).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    result == 0
}

#[cfg(not(target_os = "linux"))]
pub fn limit_unsent(_sock: &TcpStream) -> bool {
    true
}

/// Bytes escritos en el socket que el otro lado aún no ha confirmado (sin
/// enviar o en camino). `None` si el sistema no lo dice.
#[cfg(target_os = "linux")]
pub fn queued_bytes(sock: &TcpStream) -> Option<u64> {
    use std::os::fd::AsRawFd;
    let mut value: libc::c_int = 0;
    // SAFETY: el descriptor es de un socket abierto que `sock` mantiene vivo
    // y `value` es el `c_int` que espera `TIOCOUTQ` (`SIOCOUTQ`).
    let result = unsafe { libc::ioctl(sock.as_raw_fd(), libc::TIOCOUTQ, &raw mut value) };
    (result == 0 && value >= 0).then_some(value as u64)
}

#[cfg(not(target_os = "linux"))]
pub fn queued_bytes(_sock: &TcpStream) -> Option<u64> {
    None
}

/// Elige BBR para este socket si el sistema deja (está en
/// `tcp_allowed_congestion_control`, sin privilegios). BBR mide el ancho de
/// banda y el retardo en vez de tomar cada pérdida por un atasco. En el banco
/// de red (`scripts/bench-network.sh`: 150 ms y 1,5 % de pérdidas, 6 Mbps)
/// sostuvo lo mismo que cubic, porque lo que limitaba era el gobernador de
/// bitrate; no cuesta nada y no empeora. Devuelve el que queda en uso.
#[cfg(target_os = "linux")]
pub fn prefer_bbr(sock: &TcpStream) -> Option<String> {
    use std::os::fd::AsRawFd;
    let name = b"bbr";
    // SAFETY: el descriptor es de un socket abierto que `sock` mantiene vivo
    // y el nombre es un búfer de la longitud indicada (sin nulo: lo admite).
    let _ = unsafe {
        libc::setsockopt(sock.as_raw_fd(), libc::IPPROTO_TCP, libc::TCP_CONGESTION, name.as_ptr().cast(), name.len() as libc::socklen_t)
    };
    socket_congestion_control(sock)
}

/// En Windows el algoritmo se elige antes de conectar ([`connect_stream`]):
/// aquí sólo se mira cuál quedó.
#[cfg(windows)]
pub fn prefer_bbr(sock: &TcpStream) -> Option<String> {
    socket_congestion_control(sock)
}

/// Los algoritmos que entiende `TCP_CONGESTION_ALGORITHM`, en el orden de
/// Windows (no está documentado: 5 es el de fábrica, CUBIC, y 6 el último que
/// admite, BBR2).
#[cfg(windows)]
const ALGORITHMS: [&str; 7] = ["default", "newreno", "ctcp", "dctcp", "ledbat", "cubic", "bbr2"];
#[cfg(windows)]
const BBR2: u32 = 6;

/// Conecta el socket de la emisión. En Windows pide BBR2 antes de conectar
/// (después ya no deja, y no hace falta ser administrador): CUBIC toma cada
/// pérdida por un atasco, y con una ruta larga que pierde paquetes (Starlink)
/// la subida se desploma. Sólo en este socket, y nunca con el propio equipo:
/// en Windows 11 BBR2 atasca las conexiones locales. `MIDULIVE_TCP=cubic` deja
/// el del sistema, para comparar.
#[cfg(windows)]
pub fn connect_stream(addr: &std::net::SocketAddr, timeout: std::time::Duration) -> std::io::Result<TcpStream> {
    let sock = stream_socket(addr, std::env::var_os("MIDULIVE_TCP").is_none_or(|v| v != "cubic"))?;
    sock.connect_timeout(&(*addr).into(), timeout)?;
    Ok(sock.into())
}

#[cfg(target_os = "linux")]
pub fn connect_stream(addr: &std::net::SocketAddr, timeout: std::time::Duration) -> std::io::Result<TcpStream> {
    TcpStream::connect_timeout(addr, timeout)
}

/// El socket de la emisión, sin conectar. Si Windows no admite BBR2 se queda
/// con el suyo.
#[cfg(windows)]
fn stream_socket(addr: &std::net::SocketAddr, bbr: bool) -> std::io::Result<socket2::Socket> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, TCP_CONGESTION_ALGORITHM, setsockopt};
    let sock = socket2::Socket::new(socket2::Domain::for_address(*addr), socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
    if bbr && !addr.ip().to_canonical().is_loopback() {
        let value = BBR2;
        // SAFETY: el socket está abierto mientras vive `sock` y el valor es un
        // `u32` del tamaño indicado.
        let result = unsafe {
            setsockopt(
                sock.as_raw_socket() as usize,
                IPPROTO_TCP,
                TCP_CONGESTION_ALGORITHM,
                (&raw const value).cast(),
                size_of::<u32>() as i32,
            )
        };
        if result != 0 {
            log::info!("Windows no admite BBR2 en la emisión: {}", std::io::Error::last_os_error());
        }
    }
    Ok(sock)
}

/// El control de congestión del socket («cubic», «bbr2»…).
#[cfg(windows)]
pub fn socket_congestion_control(sock: &impl std::os::windows::io::AsRawSocket) -> Option<String> {
    use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, TCP_CONGESTION_ALGORITHM, getsockopt};
    let mut value = 0u32;
    let mut len = size_of::<u32>() as i32;
    // SAFETY: `value` y `len` viven durante la llamada y `len` es su tamaño.
    let result = unsafe {
        getsockopt(sock.as_raw_socket() as usize, IPPROTO_TCP, TCP_CONGESTION_ALGORITHM, (&raw mut value).cast(), &raw mut len)
    };
    (result == 0).then(|| ALGORITHMS.get(value as usize).map_or_else(|| value.to_string(), |name| (*name).into()))
}

/// Los datos TCP del socket, con el tiempo que pasó frenado por cada motivo.
#[cfg(windows)]
fn tcp_info(sock: &TcpStream) -> Option<windows_sys::Win32::Networking::WinSock::TCP_INFO_v1> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{SIO_TCP_INFO, TCP_INFO_v1, WSAIoctl};
    let version = 1u32;
    let mut info = TCP_INFO_v1::default();
    let mut returned = 0u32;
    // SAFETY: entrada y salida viven durante la llamada, con los tamaños
    // indicados, y sin `OVERLAPPED` la llamada es síncrona.
    let result = unsafe {
        WSAIoctl(
            sock.as_raw_socket() as usize,
            SIO_TCP_INFO,
            (&raw const version).cast(),
            size_of::<u32>() as u32,
            (&raw mut info).cast(),
            size_of::<TCP_INFO_v1>() as u32,
            &raw mut returned,
            std::ptr::null_mut(),
            None,
        )
    };
    (result == 0).then_some(info)
}

/// Una línea por segundo para diagnosticar (`MIDULIVE_TCP_TRACE=1`). Los
/// tiempos de freno son acumulados: ventana del servidor, red y la propia app.
#[cfg(windows)]
pub fn stream_trace(sock: &TcpStream) -> Option<String> {
    let i = tcp_info(sock)?;
    Some(format!(
        "out={} retrans={} rtt={} vuelo={} cwnd={} ventana={} to={} freno: servidor={} red={} app={}",
        i.BytesOut, i.BytesRetrans, i.RttUs / 1000, i.BytesInFlight, i.Cwnd, i.SndWnd, i.TimeoutEpisodes,
        i.SndLimTimeRwin, i.SndLimTimeCwnd, i.SndLimTimeSnd,
    ))
}

#[cfg(target_os = "linux")]
pub fn stream_trace(_sock: &TcpStream) -> Option<String> {
    None
}

/// Cómo le fue al socket de la emisión: con qué control de congestión, cuánto
/// hubo que reenviar y a qué distancia está el servidor. Para el registro.
#[cfg(windows)]
pub fn stream_health(sock: &TcpStream) -> Option<String> {
    let info = tcp_info(sock).filter(|i| i.BytesOut > 0)?;
    Some(format!(
        "{}, {:.1} MB, reenviado {:.2} %, RTT {} ms (mínimo {}), {} esperas agotadas",
        socket_congestion_control(sock).unwrap_or_else(|| "?".into()),
        info.BytesOut as f64 / 1e6,
        100.0 * f64::from(info.BytesRetrans) / info.BytesOut as f64,
        info.RttUs / 1000,
        info.MinRttUs / 1000,
        info.TimeoutEpisodes,
    ))
}

#[cfg(target_os = "linux")]
pub fn stream_health(_sock: &TcpStream) -> Option<String> {
    None
}

/// El control de congestión del socket («cubic», «bbr»…).
#[cfg(target_os = "linux")]
pub fn socket_congestion_control(sock: &TcpStream) -> Option<String> {
    use std::os::fd::AsRawFd;
    let mut buf = [0u8; 16];
    let mut len = buf.len() as libc::socklen_t;
    // SAFETY: `buf` y `len` viven durante la llamada y `len` es su tamaño.
    let result = unsafe { libc::getsockopt(sock.as_raw_fd(), libc::IPPROTO_TCP, libc::TCP_CONGESTION, buf.as_mut_ptr().cast(), &raw mut len) };
    if result != 0 {
        return None;
    }
    let text = &buf[..(len as usize).min(buf.len())];
    let end = text.iter().position(|b| *b == 0).unwrap_or(text.len());
    Some(String::from_utf8_lossy(&text[..end]).into_owned()).filter(|s| !s.is_empty())
}

/// El límite que tiene ahora el socket (para las pruebas).
#[cfg(target_os = "linux")]
pub fn unsent_limit(sock: &TcpStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut value: libc::c_int = 0;
    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `value` y `len` viven durante la llamada y `len` es su tamaño.
    let result = unsafe {
        libc::getsockopt(
            sock.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_NOTSENT_LOWAT,
            (&raw mut value).cast(),
            &raw mut len,
        )
    };
    (result == 0).then_some(value as u32)
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn the_stream_socket_asks_for_bbr2() {
        for addr in ["192.0.2.1:443", "[2001:db8::1]:443"] {
            let addr = addr.parse().unwrap();
            assert_eq!(socket_congestion_control(&stream_socket(&addr, true).unwrap()).as_deref(), Some("bbr2"), "{addr}");
            assert_ne!(socket_congestion_control(&stream_socket(&addr, false).unwrap()).as_deref(), Some("bbr2"), "{addr}");
        }
    }

    /// Con el propio equipo, el del sistema; y la conexión funciona.
    #[test]
    fn local_streams_keep_the_system_algorithm() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut sock = connect_stream(&listener.local_addr().unwrap(), std::time::Duration::from_secs(5)).unwrap();
        assert_ne!(socket_congestion_control(&sock).as_deref(), Some("bbr2"));
        let (mut peer, _) = listener.accept().unwrap();
        sock.write_all(b"hola").unwrap();
        let mut got = [0; 4];
        peer.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"hola");
        let health = stream_health(&sock).expect("Windows da los datos del socket");
        assert!(health.contains("reenviado"), "{health}");
    }
}

#[cfg(test)]
mod kind_tests {
    use super::*;

    #[test]
    fn windows_interface_types() {
        assert_eq!(windows_if_kind(6), LinkKind::Wired);
        assert_eq!(windows_if_kind(71), LinkKind::Wireless);
        assert_eq!(windows_if_kind(243), LinkKind::Mobile);
        assert_eq!(windows_if_kind(131), LinkKind::Unknown, "un túnel (VPN)");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    const ROUTES: &str = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
        wlo1\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
        enp2s0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
        docker0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n";

    /// Con BBR permitido, la emisión lo usa; si no, se queda el del sistema.
    #[test]
    fn the_stream_socket_prefers_bbr_when_allowed() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let sock = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let before = socket_congestion_control(&sock).expect("todo socket TCP tiene uno");
        let allowed = std::fs::read_to_string("/proc/sys/net/ipv4/tcp_allowed_congestion_control").unwrap_or_default();
        let after = prefer_bbr(&sock).unwrap();
        if allowed.split_whitespace().any(|c| c == "bbr") {
            assert_eq!(after, "bbr");
        } else {
            assert_eq!(after, before, "sin permiso, no cambia");
        }
    }

    #[test]
    fn the_default_route_with_the_lowest_metric_wins() {
        assert_eq!(default_interface(ROUTES).as_deref(), Some("enp2s0"));
        assert_eq!(default_interface("Iface\tDestination\n"), None, "sin ruta por defecto");
    }

    #[test]
    fn interfaces_are_told_apart() {
        let dir = std::env::temp_dir().join(format!("streamlet-net-{}", std::process::id()));
        let make = |name: &str, files: &[(&str, &str)]| {
            let path = dir.join(name);
            std::fs::create_dir_all(&path).unwrap();
            for (file, content) in files {
                std::fs::write(path.join(file), content).unwrap();
            }
        };
        make("enp2s0", &[("device", ""), ("uevent", "INTERFACE=enp2s0\n")]);
        make("wlo1", &[("device", ""), ("uevent", "DEVTYPE=wlan\n")]);
        make("wwan0", &[("device", ""), ("uevent", "DEVTYPE=wwan\n")]);
        make("tun0", &[("uevent", "INTERFACE=tun0\n")]);
        make("docker0", &[("uevent", "DEVTYPE=bridge\n")]);
        assert_eq!(interface_kind(&dir, "enp2s0"), LinkKind::Wired);
        assert_eq!(interface_kind(&dir, "wlo1"), LinkKind::Wireless);
        assert_eq!(interface_kind(&dir, "wwan0"), LinkKind::Mobile);
        assert_eq!(interface_kind(&dir, "tun0"), LinkKind::Unknown, "una VPN no dice qué hay debajo");
        assert_eq!(interface_kind(&dir, "docker0"), LinkKind::Unknown);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_laptop_on_its_charger_is_not_on_battery() {
        let dir = std::env::temp_dir().join(format!("streamlet-power-{}", std::process::id()));
        let make = |name: &str, files: &[(&str, &str)]| {
            let path = dir.join(name);
            std::fs::create_dir_all(&path).unwrap();
            for (file, content) in files {
                std::fs::write(path.join(file), content).unwrap();
            }
        };
        make("hidpp_battery_0", &[("type", "Battery\n"), ("scope", "Device\n"), ("status", "Discharging\n")]);
        assert_eq!(power_from(&dir), Power::default(), "la batería de un ratón no cuenta");
        make("BAT1", &[("type", "Battery\n"), ("status", "Discharging\n")]);
        make("ACAD", &[("type", "Mains\n"), ("online", "0\n")]);
        assert_eq!(power_from(&dir), Power { has_battery: true, on_battery: true });
        make("ACAD", &[("type", "Mains\n"), ("online", "1\n")]);
        assert_eq!(power_from(&dir), Power { has_battery: true, on_battery: false });
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn queued_bytes_are_what_the_other_side_has_not_acknowledged() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut sock = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_peer, _) = listener.accept().unwrap();
        assert_eq!(queued_bytes(&sock), Some(0));
        // El otro lado no lee: lo escrito se queda en cola en algún sitio.
        sock.set_nonblocking(true).unwrap();
        let chunk = vec![0u8; 64 * 1024];
        let mut written = 0;
        while let Ok(n) = sock.write(&chunk) {
            written += n;
            if written > 64 * 1024 * 1024 {
                break;
            }
        }
        let queued = queued_bytes(&sock).unwrap();
        assert!(queued > 0 && queued as usize <= written, "{queued} de {written}");
    }

    #[test]
    fn a_stream_socket_keeps_little_unsent_data() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let sock = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        assert_ne!(unsent_limit(&sock), Some(UNSENT_LIMIT));
        assert!(limit_unsent(&sock));
        assert_eq!(unsent_limit(&sock), Some(UNSENT_LIMIT));
    }
}
