//! Receptor intermedio local para el banco RTMP de Windows.
//!
//! Compilar: rustc -O scripts/bench-windows-proxy.rs -o target/bench-windows-proxy.exe
//! Recibe una conexión en 127.0.0.1:1935 y la reenvía a un servidor RTMP
//! local en 127.0.0.1:1936. Sólo limita la dirección emisor -> receptor;
//! no abre ninguna conexión a Internet ni registra el contenido del flujo.
//! Perfil: 6 Mbps durante 30 s, 2 Mbps durante 30 s, 6 Mbps después.
//!
//! Es un techo de lectura reproducible, no un emulador de Starlink: no modela
//! RTT, pérdidas, colas del router ni comportamiento del servidor de Twitch.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn utc_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis()
}

fn rate(elapsed: Duration) -> (u32, &'static str) {
    if elapsed < Duration::from_secs(30) {
        (6_000_000, "6 Mbps")
    } else if elapsed < Duration::from_secs(60) {
        (2_000_000, "2 Mbps")
    } else {
        (6_000_000, "6 Mbps")
    }
}

fn main() -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:1935")?;
    eprintln!("proxy listo en 127.0.0.1:1935; receptor local 127.0.0.1:1936");
    let (mut client, _) = listener.accept()?;
    let mut server = TcpStream::connect("127.0.0.1:1936")?;
    let mut upstream_reply = server.try_clone()?;
    let mut client_reply = client.try_clone()?;
    std::thread::spawn(move || {
        let _ = io::copy(&mut upstream_reply, &mut client_reply);
        let _ = client_reply.shutdown(Shutdown::Write);
    });

    let start = Instant::now();
    let mut last = start;
    let mut tokens = 16_384.0_f64;
    let mut previous_label = "";
    let mut total = 0_u64;
    let mut buf = [0_u8; 4096];
    loop {
        let now = Instant::now();
        let (bits_per_sec, label) = rate(now.duration_since(start));
        if label != previous_label {
            eprintln!("utc_ms={} t={:.1}s techo={label}", utc_ms(), now.duration_since(start).as_secs_f32());
            previous_label = label;
        }
        tokens = (tokens + now.duration_since(last).as_secs_f64() * f64::from(bits_per_sec) / 8.0).min(16_384.0);
        last = now;
        if tokens < 1.0 {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let take = (tokens as usize).min(buf.len());
        let n = client.read(&mut buf[..take])?;
        if n == 0 {
            break;
        }
        server.write_all(&buf[..n])?;
        tokens -= n as f64;
        total += n as u64;
    }
    server.shutdown(Shutdown::Write)?;
    eprintln!("fin: {} bytes reenviados en {:.1} s", total, start.elapsed().as_secs_f32());
    Ok(())
}
