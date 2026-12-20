//! Mide la entrega nativa de WGC sin guardar imágenes.
#[cfg(windows)]
mod counter;
#[cfg(windows)]
mod encode;
#[cfg(windows)]
mod inspect;
#[cfg(windows)]
#[path = "../../../crates/platform/src/windows/wgc.rs"]
mod wgc;

#[derive(Default)]
struct Timeline {
    first: Option<i64>,
    last: Option<i64>,
}

impl Timeline {
    fn pts(&mut self, time: i64) -> Option<u64> {
        if self.last.is_some_and(|last| time <= last) {
            return None;
        }
        let pts = time
            .abs_diff(*self.first.get_or_insert(time))
            .checked_mul(100)?;
        self.last = Some(time);
        Some(pts)
    }
}
#[cfg(not(windows))]
fn main() {
    eprintln!("Se necesita Windows Graphics Capture");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::Duration;
    let mut args = std::env::args().skip(1);
    let hwnd = args
        .next()
        .ok_or("Uso: bench-wgc HWND [adaptador] [buffers]")?
        .parse::<usize>()?;
    let adapter = args.next().as_deref().unwrap_or("1").parse::<u32>()?;
    let buffers = args.next().as_deref().unwrap_or("2").parse::<i32>()?;
    let interval_ms = args
        .next()
        .filter(|s| s != "default")
        .map(|v| v.parse::<u32>())
        .transpose()?;
    let mode = args.next();
    let encode = mode.as_deref() == Some("--nvenc");
    let inspect = mode.as_deref() == Some("--counter");
    if hwnd == 0
        || !(1..=4).contains(&buffers)
        || (mode.is_some() && !encode && !inspect)
        || args.next().is_some()
    {
        return Err(
            "Uso: bench-wgc HWND [adaptador] [buffers de 1 a 4] [default|intervalo_ms] [--nvenc|--counter]"
                .into(),
        );
    }

    // Conservar todas las entregas, incluidas marcas repetidas o en retroceso.
    let capture = wgc::Capture::new(hwnd, adapter, buffers, None, |stamp, _| {
        Some(stamp.cast_unsigned())
    })?;
    if let Some(ms) = interval_ms {
        capture.set_interval(i64::from(ms) * 10_000)?;
    }
    if inspect {
        return inspect::measure(&capture, adapter);
    }
    let interval = capture.interval();
    let mut encoder = encode.then(|| encode::Encoder::new(&capture)).transpose()?;
    capture.start()?;
    let mut timeline = Timeline::default();
    let mut sent = 0;
    // Las texturas en vuelo están limitadas por el pool de Windows (1 a 4).
    let intervals = if encode { 600 } else { 300 };
    let mut stamps = Vec::with_capacity(46 + intervals);
    while stamps.len() < 46 + intervals {
        let (origin, ns, stamp, frame) = capture
            .receive(Duration::from_secs(3))?
            .ok_or("sin cuadros de WGC")?;
        let instant = origin + Duration::from_nanos(ns);
        let time = stamp.cast_signed();
        if let (Some(enc), Some(pts)) = (&mut encoder, timeline.pts(time)) {
            enc.bridge.push(frame, pts)?;
            sent += 1;
        }
        stamps.push((instant, time));
    }
    if let Some(enc) = encoder {
        enc.finish(sent)?;
    }
    if capture.take_overflow() != 0 {
        return Err("la cola de WGC se desbordó".into());
    }
    let active = &stamps[45..];
    let mut dt: Vec<_> = active
        .windows(2)
        .map(|pair| (pair[1].0 - pair[0].0).as_secs_f64() * 1000.0)
        .collect();
    let repeat = active.windows(2).filter(|p| p[1].1 == p[0].1).count();
    let reverse = active.windows(2).filter(|p| p[1].1 < p[0].1).count();
    let elapsed = (active[intervals].0 - active[0].0).as_secs_f64();
    dt.sort_unstable_by(f64::total_cmp);
    println!(
        "adaptador={adapter} buffers={buffers} intervalo_100ns={interval:?} entregas_s={:.2} avance_s={:.2} iguales={repeat} retrocesos={reverse} p50_ms={:.2} p99_ms={:.2} max_ms={:.2}",
        dt.len() as f64 / elapsed,
        (dt.len() - repeat - reverse) as f64 / elapsed,
        dt[intervals / 2 - 1],
        dt[99 * intervals / 100 - 1],
        dt[intervals - 1],
    );
    Ok(())
}

#[test]
fn preserves_real_gaps_and_skips_repeats_and_regressions() {
    let mut timeline = Timeline::default();
    let pts = [80, 80, 70, 79, 80, 200, 350]
        .into_iter()
        .filter_map(|t| timeline.pts(t))
        .collect::<Vec<_>>();
    assert_eq!(pts, [0, 12000, 27000]);
}
