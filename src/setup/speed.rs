//! Prueba de la conexión con los servidores públicos de Cloudflare
//! (`speed.cloudflare.com`): ping, bajada, subida y unos 40 s de subida a
//! ritmo de directo midiendo a la vez la latencia al servidor de la
//! plataforma. Sólo se envían bytes de relleno.

use super::recommend::{Link, Speed, Stability};
use crate::i18n::tr;
use crate::twitch::http;
use anyhow::{Result, anyhow, bail};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const HOST: &str = "speed.cloudflare.com";

/// Avance de la prueba (Mbps provisionales mientras mide).
#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    Ping,
    Download(f64),
    Upload(f64),
    /// Subida a ritmo de directo: segundos hechos, de cuántos, y Mbps del último.
    Stability { secs: u32, total: u32, mbps: f64 },
    Done(Speed),
    Failed(String),
}

/// Con qué servidor medir la latencia en directo (el de la plataforma).
pub type ProbeTarget = Option<(String, u16)>;

/// Cómo llega el equipo al router.
fn local_link() -> Link {
    #[cfg(not(target_os = "macos"))]
    {
        use platform::net::LinkKind;
        match platform::net::link_kind() {
            LinkKind::Wired => Link::Wired,
            LinkKind::Wireless => Link::Wireless,
            LinkKind::Mobile => Link::Mobile,
            LinkKind::Unknown => Link::Unknown,
        }
    }
    #[cfg(target_os = "macos")]
    Link::Unknown
}

/// Megabits por segundo de `bytes` en `secs`.
fn mbps(bytes: u64, secs: f64) -> f64 {
    if secs <= 0.0 { 0.0 } else { bytes as f64 * 8.0 / secs / 1_000_000.0 }
}

/// Bytes de la subida de verdad para que dure unos 6 s, entre 1 y 40 MB.
fn upload_size(probe_mbps: f64) -> usize {
    let bytes = probe_mbps.max(0.0) * 1_000_000.0 / 8.0 * 6.0;
    (bytes as usize).clamp(1_000_000, 40_000_000)
}

/// Mediana y variación (media de las diferencias entre muestras seguidas), en ms.
fn ping_stats(samples_ms: &[f64]) -> (f64, f64) {
    if samples_ms.is_empty() {
        return (0.0, 0.0);
    }
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    let median = if sorted.len().is_multiple_of(2) { (sorted[mid - 1] + sorted[mid]) / 2.0 } else { sorted[mid] };
    let jitter = if samples_ms.len() < 2 {
        0.0
    } else {
        samples_ms.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / (samples_ms.len() - 1) as f64
    };
    (median, jitter)
}

/// Lo que se espera a que el servidor confirme la subida: lo que tardaría a
/// 0,2 Mbps (para que una subida muy lenta termine), entre 10 s y 2 min.
fn upload_wait(bytes: usize) -> Duration {
    Duration::from_secs((bytes as u64 * 8 / 200_000).clamp(10, 120))
}

/// Un error de red legible: un tiempo agotado no es «os error 11».
fn readable(error: std::io::Error, context: &str) -> anyhow::Error {
    match error.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => anyhow!(tr(
            "El servidor de la prueba tardó demasiado en responder: tu conexión puede ser muy lenta o inestable.",
            "The test server took too long to answer: your connection may be very slow or unstable.",
        )),
        _ => anyhow!("{context}: {error}"),
    }
}

/// Bytes de la bajada: hasta 25 MB o 8 s.
const DOWNLOAD_BYTES: u64 = 25_000_000;
const DOWNLOAD_TIME: Duration = Duration::from_secs(8);
const PROBE_BYTES: usize = 1_000_000;
const CHUNK: usize = 64 * 1024;
/// Cada cuánto se informa del avance.
const TICK: Duration = Duration::from_millis(400);

/// Hace la prueba completa en este hilo e informa por `tx`. Se para con `stop`.
/// `probe` es el servidor de la plataforma para la latencia (si no, Cloudflare).
pub fn run(tx: async_channel::Sender<Progress>, stop: Arc<AtomicBool>, probe: ProbeTarget) {
    let going = || !stop.load(Ordering::Relaxed);
    let result = (|| -> Result<Option<Speed>> {
        let link = local_link();
        let _ = tx.send_blocking(Progress::Ping);
        let (ping_ms, jitter_ms) = ping(8)?;
        if !going() {
            return Ok(None);
        }
        let (down_mbps, asn) = download(DOWNLOAD_BYTES, DOWNLOAD_TIME, &|m| tx.send_blocking(Progress::Download(m)).is_ok() && going())?;
        if !going() {
            return Ok(None);
        }
        let probe_mbps = upload(PROBE_BYTES, &|m| tx.send_blocking(Progress::Upload(m)).is_ok() && going())?;
        if !going() {
            return Ok(None);
        }
        let up_mbps = upload(upload_size(probe_mbps), &|m| tx.send_blocking(Progress::Upload(m)).is_ok() && going())?;
        if !going() {
            return Ok(None);
        }
        let total = STABILITY_TIME.as_secs() as u32;
        let report = |secs, mbps| tx.send_blocking(Progress::Stability { secs, total, mbps }).is_ok() && going();
        let stability = stability(pace_for(up_mbps), probe, &report);
        Ok(going().then_some(Speed { down_mbps, up_mbps, ping_ms, jitter_ms, link, asn, stability: Some(stability) }))
    })();
    match result {
        Ok(Some(speed)) => {
            log::info!(
                "Prueba de velocidad: ping {:.0} ms (±{:.0}), bajada {:.1} Mbps, subida {:.1} Mbps, enlace {:?}, satélite {:?}",
                speed.ping_ms,
                speed.jitter_ms,
                speed.down_mbps,
                speed.up_mbps,
                speed.link,
                speed.satellite(),
            );
            if let Some(st) = &speed.stability {
                log::info!(
                    "Estabilidad a {:.1} Mbps: mediana {:.1}, peor {:.1}, {} bajones, parón más largo {} s, latencia {:?} → {:?} ms ({}), pérdidas {:.0} %",
                    st.pace_mbps,
                    st.median_mbps(),
                    st.worst_mbps(),
                    st.dips(),
                    st.longest_stall_secs(),
                    st.idle_rtt_ms.map(|v| v.round()),
                    st.loaded_rtt_ms.map(|v| v.round()),
                    st.probe_host,
                    st.lost_pct,
                );
            }
            let _ = tx.send_blocking(Progress::Done(speed));
        }
        Ok(None) => {}
        Err(e) => {
            log::warn!("Prueba de velocidad: {e:#}");
            let _ = tx.send_blocking(Progress::Failed(format!("{e:#}")));
        }
    }
}

fn unreachable_error() -> anyhow::Error {
    anyhow!(tr(
        "No se pudo conectar con el servidor de la prueba (speed.cloudflare.com). ¿Hay conexión a internet?",
        "Couldn't reach the test server (speed.cloudflare.com). Are you online?",
    ))
}

/// La primera dirección que responde (con IPv6 roto, la de IPv4).
fn first_reachable(addrs: &[SocketAddr], answers: impl Fn(&SocketAddr) -> bool) -> Option<SocketAddr> {
    addrs.iter().find(|addr| answers(addr)).copied()
}

/// Las direcciones de `host` y la primera que acepta una conexión.
fn reachable(host: &str, port: u16, timeout: Duration) -> Option<SocketAddr> {
    let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs().ok()?.collect();
    first_reachable(&addrs, |addr| TcpStream::connect_timeout(addr, timeout).is_ok())
}

/// Tiempo de abrir `count` conexiones TCP (una ida y vuelta cada una).
fn ping(count: usize) -> Result<(f64, f64)> {
    let addr = reachable(HOST, 443, Duration::from_secs(3)).ok_or_else(unreachable_error)?;
    let mut samples = Vec::with_capacity(count);
    for _ in 0..count {
        let start = Instant::now();
        if TcpStream::connect_timeout(&addr, Duration::from_secs(3)).is_ok() {
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
        }
    }
    if samples.is_empty() {
        return Err(unreachable_error());
    }
    Ok(ping_stats(&samples))
}

fn connect() -> Result<rustls::StreamOwned<rustls::ClientConnection, TcpStream>> {
    http::tls_connect(HOST, 443, Duration::from_secs(10)).map_err(|_| unreachable_error())
}

/// Lee la respuesta hasta el final de las cabeceras: código, cabeceras y lo
/// que ya llegó del cuerpo.
fn read_head(stream: &mut impl Read) -> Result<(u16, String, Vec<u8>)> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            return Ok((status, head, buf[end + 4..].to_vec()));
        }
        let n = stream.read(&mut chunk).map_err(|e| readable(e, tr("La prueba se cortó", "The test was cut off")))?;
        if n == 0 || buf.len() > 64 * 1024 {
            bail!("{}", tr("El servidor de la prueba respondió algo inesperado", "The test server answered something unexpected"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// El valor de una cabecera (sin distinguir mayúsculas en el nombre).
fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// Lo que trae el cuerpo: `Content-Length` si lo dice, nunca más de lo pedido.
fn body_bytes(head: &str, max_bytes: u64) -> u64 {
    header(head, "content-length").and_then(|v| v.parse::<u64>().ok()).map_or(max_bytes, |n| n.min(max_bytes))
}

/// Descarga hasta `max_bytes` o durante `max_time`. `report` recibe los Mbps
/// provisionales; si devuelve `false`, se para. Devuelve también la red del
/// proveedor (ASN) que Cloudflare dice en la respuesta.
fn download(max_bytes: u64, max_time: Duration, report: &dyn Fn(f64) -> bool) -> Result<(f64, Option<u32>)> {
    let mut stream = connect()?;
    let mut head = http::request_head("GET", HOST, &format!("/__down?bytes={max_bytes}"), &[]);
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).map_err(|_| unreachable_error())?;
    let (status, head, rest) = read_head(&mut stream)?;
    if status != 200 {
        bail!("{}", trf!("El servidor de la prueba respondió {status}", "The test server answered {status}"));
    }
    let asn = header(&head, "asn").or_else(|| header(&head, "cf-meta-asn")).and_then(|v| v.parse().ok());
    let expected = body_bytes(&head, max_bytes);
    let start = Instant::now();
    let mut total = rest.len() as u64;
    let mut last = start;
    let mut chunk = vec![0u8; CHUNK];
    while total < expected && start.elapsed() < max_time {
        let n = stream.read(&mut chunk).map_err(|e| readable(e, tr("La bajada se cortó", "The download was cut off")))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if last.elapsed() >= TICK {
            last = Instant::now();
            if !report(mbps(total, start.elapsed().as_secs_f64())) {
                break;
            }
        }
    }
    Ok((mbps(total, start.elapsed().as_secs_f64()), asn))
}

/// Mbps de la subida en curso: lo escrito menos lo que sigue en la cola del
/// sistema (si se sabe), que aún no ha salido y al empezar la inflaría.
fn live_upload_mbps(written: u64, queued: Option<u64>, secs: f64) -> f64 {
    mbps(written.saturating_sub(queued.unwrap_or(0)), secs)
}

/// Sube `bytes` de relleno y mide hasta que el servidor responde (así no
/// cuenta lo que se queda en el búfer del sistema).
fn upload(bytes: usize, report: &dyn Fn(f64) -> bool) -> Result<f64> {
    let mut stream = connect()?;
    let length = bytes.to_string();
    let mut head = http::request_head(
        "POST",
        HOST,
        "/__up",
        &[("Content-Type", "application/octet-stream"), ("Content-Length", length.as_str())],
    );
    head.push_str("Connection: close\r\n\r\n");
    // El saludo TLS (dos idas y vueltas) no es subida: se termina antes de medir.
    while stream.conn.is_handshaking() {
        stream.conn.complete_io(&mut stream.sock).map_err(|_| unreachable_error())?;
    }
    // Sin un búfer de varios MB, la cifra en vivo no sale alta al empezar.
    platform::net::limit_unsent(&stream.sock);
    let start = Instant::now();
    stream.write_all(head.as_bytes()).map_err(|_| unreachable_error())?;
    let chunk = vec![0u8; CHUNK];
    let mut sent = 0;
    let mut last = start;
    while sent < bytes {
        let n = CHUNK.min(bytes - sent);
        stream.write_all(&chunk[..n]).map_err(|e| readable(e, tr("La subida se cortó", "The upload was cut off")))?;
        sent += n;
        if last.elapsed() >= TICK {
            last = Instant::now();
            let live = live_upload_mbps(sent as u64, platform::net::queued_bytes(&stream.sock), start.elapsed().as_secs_f64());
            if !report(live) {
                return Ok(live);
            }
        }
    }
    stream.flush().map_err(|e| readable(e, tr("La subida se cortó", "The upload was cut off")))?;
    // Lo que queda en el búfer del sistema tiene que salir antes de la respuesta.
    stream.sock.set_read_timeout(Some(upload_wait(bytes))).ok();
    let (status, _, _) = read_head(&mut stream)?;
    if !(200..300).contains(&status) {
        bail!("{}", trf!("El servidor de la prueba respondió {status}", "The test server answered {status}"));
    }
    Ok(mbps(bytes as u64, start.elapsed().as_secs_f64()))
}

/// Lo que dura la subida a ritmo de directo.
const STABILITY_TIME: Duration = Duration::from_secs(40);
/// El ritmo más alto que se prueba: dos destinos a 1080p60 caben.
const MAX_PACE_MBPS: f64 = 12.0;
/// Cada subida como mucho (Cloudflare corta las muy grandes).
const STABILITY_POST_BYTES: u64 = 10_000_000;
/// Lo que puede quedar pendiente: si la red se para más, eso se pierde
/// (como las imágenes de un directo), no se recupera de golpe después.
const MAX_BEHIND: Duration = Duration::from_millis(500);
/// Cada cuánto se mide la latencia al servidor.
const PROBE_EVERY: Duration = Duration::from_secs(1);

/// El ritmo de la prueba: lo que usaría un directo exigente con esta subida.
fn pace_for(up_mbps: f64) -> f64 {
    (up_mbps * 0.8).clamp(0.5, MAX_PACE_MBPS)
}

/// Mediana de lo que respondió (ms).
fn median(samples: &[f64]) -> Option<f64> {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted.get(sorted.len() / 2).copied()
}

/// Tiempo de abrir conexiones a `addr` hasta que `stop`, una por `PROBE_EVERY`.
fn probe_latency(addr: SocketAddr, stop: &AtomicBool) -> Vec<Option<f64>> {
    let mut out = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        let start = Instant::now();
        out.push(TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok().map(|_| start.elapsed().as_secs_f64() * 1000.0));
        let wait = PROBE_EVERY.saturating_sub(start.elapsed());
        let until = Instant::now() + wait;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    out
}

/// Sube a `pace_mbps` durante `STABILITY_TIME` y cuenta lo que sale cada
/// segundo, midiendo a la vez la latencia a `probe`. No falla: lo que no se
/// pudo enviar cuenta como un segundo parado.
fn stability(pace_mbps: f64, probe: ProbeTarget, report: &dyn Fn(u32, f64) -> bool) -> Stability {
    let (host, port) = probe.unwrap_or_else(|| (HOST.to_string(), 443));
    let addr = reachable(&host, port, Duration::from_secs(2));
    // Latencia sin carga, al mismo servidor, para comparar.
    let idle: Vec<f64> = addr
        .iter()
        .flat_map(|addr| (0..3).filter_map(|_| {
            let start = Instant::now();
            TcpStream::connect_timeout(addr, Duration::from_secs(2)).ok().map(|_| start.elapsed().as_secs_f64() * 1000.0)
        }))
        .collect();
    let stop = Arc::new(AtomicBool::new(false));
    let prober = addr.map(|addr| {
        let stop = stop.clone();
        std::thread::spawn(move || probe_latency(addr, &stop))
    });
    let per_second = paced_upload(pace_mbps, report);
    stop.store(true, Ordering::Relaxed);
    let loaded = prober.and_then(|p| p.join().ok()).unwrap_or_default();
    let answered: Vec<f64> = loaded.iter().flatten().copied().collect();
    Stability {
        pace_mbps,
        per_second_mbps: per_second,
        idle_rtt_ms: median(&idle),
        loaded_rtt_ms: median(&answered),
        lost_pct: if loaded.is_empty() { 0.0 } else { (loaded.len() - answered.len()) as f64 * 100.0 / loaded.len() as f64 },
        probe_host: host,
    }
}

/// La subida a ritmo fijo. El tiempo de abrir cada conexión (hasta 1 s) y de
/// esperar la respuesta no cuenta: un directo usa una sola conexión.
fn paced_upload(pace_mbps: f64, report: &dyn Fn(u32, f64) -> bool) -> Vec<f64> {
    let pace = pace_mbps * 1_000_000.0 / 8.0;
    let total = STABILITY_TIME.as_secs() as usize;
    let mut bins = vec![0u64; total];
    let start = Instant::now();
    let mut skipped = Duration::ZERO;
    let active = |skipped: Duration| start.elapsed().saturating_sub(skipped);
    let mut paced: u64 = 0;
    let mut reported = 0usize;
    let chunk = vec![0u8; 16 * 1024];
    'conn: while active(skipped) < STABILITY_TIME {
        let opening = Instant::now();
        let stream = connect();
        skipped += opening.elapsed().min(Duration::from_secs(1));
        let Ok(mut stream) = stream else { continue };
        #[cfg(not(target_os = "macos"))]
        platform::net::limit_unsent(&stream.sock);
        // Un parón de 5 s corta esta subida y se abre otra (contando el parón).
        stream.sock.set_write_timeout(Some(Duration::from_secs(5))).ok();
        let left = STABILITY_TIME.saturating_sub(active(skipped)).as_secs_f64();
        let bytes = ((left * pace) as u64).clamp(64 * 1024, STABILITY_POST_BYTES);
        let length = bytes.to_string();
        let mut head = http::request_head("POST", HOST, "/__up", &[("Content-Type", "application/octet-stream"), ("Content-Length", length.as_str())]);
        head.push_str("Connection: close\r\n\r\n");
        if stream.write_all(head.as_bytes()).is_err() {
            continue;
        }
        let mut sent = 0u64;
        while sent < bytes {
            let now = active(skipped);
            if now >= STABILITY_TIME {
                break 'conn;
            }
            let due = Duration::from_secs_f64(paced as f64 / pace);
            if due > now {
                std::thread::sleep((due - now).min(Duration::from_millis(20)));
                continue;
            }
            if now - due > MAX_BEHIND {
                paced = ((now - MAX_BEHIND).as_secs_f64() * pace) as u64;
            }
            let n = chunk.len().min((bytes - sent) as usize);
            if stream.write_all(&chunk[..n]).is_err() {
                continue 'conn;
            }
            sent += n as u64;
            paced += n as u64;
            let second = (active(skipped).as_secs() as usize).min(total - 1);
            bins[second] += n as u64;
            while reported < second {
                if !report(reported as u32 + 1, mbps(bins[reported], 1.0)) {
                    break 'conn;
                }
                reported += 1;
            }
        }
        let waiting = Instant::now();
        stream.sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let _ = stream.flush().ok().map(|_| read_head(&mut stream));
        skipped += waiting.elapsed();
    }
    bins.iter().map(|b| mbps(*b, 1.0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_provider_network_is_read_from_the_response() {
        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nasn: 14593\r\ncolo: BOG";
        assert_eq!(header(head, "ASN"), Some("14593"));
        assert_eq!(header(head, "colo"), Some("BOG"));
        assert_eq!(header(head, "city"), None);
    }

    /// Con IPv6 roto, la primera dirección no responde: se prueba la siguiente
    /// en vez de decir que no hay conexión.
    #[test]
    fn the_ping_uses_the_first_address_that_answers() {
        let v6: SocketAddr = "[2606:4700::1]:443".parse().unwrap();
        let v4: SocketAddr = "104.16.0.1:443".parse().unwrap();
        assert_eq!(first_reachable(&[v6, v4], |a| a.is_ipv4()), Some(v4));
        assert_eq!(first_reachable(&[v6, v4], |_| true), Some(v6), "si responde, la primera");
        assert_eq!(first_reachable(&[v6], |_| false), None);
    }

    /// La bajada termina con lo que dice `Content-Length`, sin esperar al cierre.
    #[test]
    fn the_download_ends_at_its_content_length() {
        assert_eq!(body_bytes("HTTP/1.1 200 OK\r\nContent-Length: 1000", 5000), 1000, "el servidor manda menos");
        assert_eq!(body_bytes("HTTP/1.1 200 OK\r\ncontent-length: 9000", 5000), 5000, "nunca más de lo pedido");
        assert_eq!(body_bytes("HTTP/1.1 200 OK", 5000), 5000, "sin cabecera, lo pedido");
    }

    #[test]
    fn the_stability_pace_is_a_demanding_stream() {
        assert_eq!(pace_for(10.0), 8.0);
        assert_eq!(pace_for(0.2), 0.5);
        assert_eq!(pace_for(900.0), MAX_PACE_MBPS);
    }

    #[test]
    #[ignore = "red: ~40 s de subida contra Cloudflare"]
    fn stability_against_cloudflare() {
        let st = stability(2.0, None, &|secs, mbps| {
            eprintln!("{secs} s: {mbps:.1} Mbps");
            true
        });
        eprintln!("{st:?}");
        assert_eq!(st.per_second_mbps.len(), 40);
        assert!(st.median_mbps() > 1.0, "{st:?}");
    }

    #[test]
    fn slow_uplinks_get_time_to_drain_the_upload() {
        use std::time::Duration;
        assert_eq!(upload_wait(100_000), Duration::from_secs(10));
        assert_eq!(upload_wait(1_000_000), Duration::from_secs(40), "1 MB a 0,2 Mbps");
        assert_eq!(upload_wait(40_000_000), Duration::from_secs(120), "con tope");
    }

    #[test]
    fn timeouts_read_as_a_slow_server_not_an_os_error() {
        let e = readable(std::io::Error::from(std::io::ErrorKind::WouldBlock), "La subida se cortó").to_string();
        assert!(e.contains("tardó demasiado") && !e.contains("os error"), "{e}");
        let e = readable(std::io::Error::from(std::io::ErrorKind::ConnectionReset), "La subida se cortó").to_string();
        assert!(e.starts_with("La subida se cortó"), "{e}");
    }

    #[test]
    fn megabits_per_second() {
        assert_eq!(mbps(1_250_000, 1.0), 10.0);
        assert_eq!(mbps(2_500_000, 2.0), 10.0);
        assert_eq!(mbps(1000, 0.0), 0.0, "sin tiempo, sin pánico");
    }

    #[test]
    fn upload_size_targets_six_seconds_within_limits() {
        assert_eq!(upload_size(10.0), 7_500_000);
        assert_eq!(upload_size(0.1), 1_000_000);
        assert_eq!(upload_size(0.0), 1_000_000);
        assert_eq!(upload_size(1000.0), 40_000_000);
    }

    #[test]
    fn ping_stats_take_median_and_jitter() {
        assert_eq!(ping_stats(&[20.0, 30.0, 10.0]), (20.0, 15.0));
        assert_eq!(ping_stats(&[12.0]), (12.0, 0.0));
        assert_eq!(ping_stats(&[]), (0.0, 0.0));
        assert_eq!(ping_stats(&[10.0, 20.0, 30.0, 40.0]), (25.0, 10.0));
    }

    #[test]
    #[ignore = "red: unos pocos MB contra Cloudflare"]
    fn speed_test_against_cloudflare() {
        let (ping, jitter) = ping(4).unwrap();
        let (down, asn) = download(2_000_000, std::time::Duration::from_secs(8), &|_| true).unwrap();
        eprintln!("red del proveedor: {asn:?}");
        let up = upload(1_000_000, &|_| true).unwrap();
        eprintln!("ping {ping:.0} ms (±{jitter:.0}), bajada {down:.1} Mbps, subida {up:.1} Mbps");
        assert!(ping > 0.0 && down > 0.0 && up > 0.0);
    }

    #[test]
    fn the_live_upload_figure_leaves_out_what_is_still_queued() {
        // 1 MB escrito en 1 s, pero 750 KB siguen en la cola del sistema.
        assert!((live_upload_mbps(1_000_000, Some(750_000), 1.0) - 2.0).abs() < 1e-9);
        // Sin saber la cola, lo escrito.
        assert!((live_upload_mbps(1_000_000, None, 1.0) - 8.0).abs() < 1e-9);
        assert_eq!(live_upload_mbps(1_000, Some(5_000), 1.0), 0.0);
    }
}
