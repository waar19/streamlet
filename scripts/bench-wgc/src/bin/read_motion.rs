//! Lee el contador visible de la ventana de motion después de grabarla en MP4.
#[cfg(not(windows))]
fn main() {}

#[cfg(any(windows, test))]
#[path = "../counter.rs"]
mod counter;

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use gstreamer::{self as gst, prelude::*};
    gst::init()?;
    let mut args = std::env::args().skip(1);
    let file = args
        .next()
        .ok_or("Uso: read_motion archivo.mp4 [--ram-frame=N]")?;
    let ram_frame = args
        .next()
        .map(|arg| {
            arg.strip_prefix("--ram-frame=")
                .and_then(|v| v.parse::<usize>().ok())
                .ok_or("indica con --ram-frame=N el primer cuadro de RAM, desde cero")
        })
        .transpose()?;
    if args.next().is_some() {
        return Err("demasiados argumentos".into());
    }
    let pipeline = gst::parse::launch(
        "filesrc name=file ! qtdemux name=demux demux.video_0 ! h264parse ! avdec_h264 \
         ! videoconvert ! video/x-raw,format=GRAY8 ! appsink name=frames max-buffers=2 sync=false",
    )?
    .downcast::<gst::Pipeline>()
    .map_err(|_| "pipeline inválido")?;
    pipeline
        .by_name("file")
        .ok_or("filesrc")?
        .set_property("location", file);
    let sink = pipeline
        .by_name("frames")
        .and_then(|e| e.downcast::<gstreamer_app::AppSink>().ok())
        .ok_or("appsink")?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        pipeline.set_state(gst::State::Playing)?;
        let mut stamps = vec![];
        let mut invalid_rows = 0;
        while let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_seconds(5)) {
            let caps = sample
                .caps()
                .and_then(|c| c.structure(0))
                .ok_or("sin caps")?;
            let w = caps.get::<i32>("width")? as usize;
            let h = caps.get::<i32>("height")? as usize;
            let b = sample.buffer().ok_or("sin imagen")?;
            let pixels = b.map_readable()?;
            let start = h / 2 * w.next_multiple_of(4);
            let pts = b.pts().ok_or("sin tiempo")?.nseconds();
            let row = pixels.get(start..start + w).ok_or("fila incompleta")?;
            let value = counter::counter(row);
            if value.is_none() && invalid_rows < 12 {
                eprintln!(
                    "contador ilegible cuadro={} pts_ms={} máximo_fila={}",
                    stamps.len(),
                    pts / 1_000_000,
                    row.iter().max().ok_or("fila vacía")?
                );
                invalid_rows += 1;
            }
            stamps.push((pts, value));
        }
        if !sink.is_eos() || stamps.len() < 2 {
            return Err("decodificación incompleta".into());
        }
        if stamps.windows(2).any(|p| p[1].0 <= p[0].0) {
            return Err("los PTS del archivo no avanzan".into());
        }
        // El total sigue incluyendo el salto de una ruta a la otra. Separar
        // ambos tramos evita atribuir a la captura directa las repeticiones
        // del compositor mientras se reabre la fuente por RAM.
        if let Some(i) = ram_frame {
            if i < 2 || i > stamps.len() - 2 {
                return Err("el corte debe dejar dos imágenes por tramo".into());
            }
            report("GPU ", &stamps[..i]);
            report("RAM ", &stamps[i..]);
        }
        if !report("", &stamps) {
            return Err("contador inválido".into());
        }
        Ok(())
    })();
    let _ = pipeline.set_state(gst::State::Null);
    result
}

#[cfg(windows)]
fn report(label: &str, stamps: &[(u64, Option<u16>)]) -> bool {
    let elapsed = (stamps.last().unwrap().0 - stamps[0].0) as f64 / 1e9;
    // Contar transiciones en (t, t + 1 s]. Excluir la fracción final.
    let mut per_second = vec![0u32; elapsed.floor() as usize];
    let invalid = stamps.iter().filter(|p| p.1.is_none()).count();
    let (mut advances, mut repeated, mut missing, mut backwards) = (0, 0, 0u64, 0);
    for p in stamps.windows(2) {
        if let (Some(prev), Some(next)) = (p[0].1, p[1].1) {
            match next.wrapping_sub(prev) & 4095 {
                0 => repeated += 1,
                2048.. => backwards += 1,
                delta => {
                    advances += 1;
                    let second = (p[1].0 - stamps[0].0 - 1) / 1_000_000_000;
                    if let Some(count) = per_second.get_mut(second as usize) {
                        *count += 1;
                    }
                    missing += u64::from(delta - 1);
                }
            }
        }
    }
    println!(
        "{label}cuadros={} segundos={elapsed:.3} cambios_s={:.2} repetidos={repeated} omitidos={missing} retrocesos={backwards} ilegibles={invalid}",
        stamps.len(),
        advances as f64 / elapsed
    );
    if let Some(worst) = per_second.iter().min() {
        println!(
            "segundos_completos={} minimo_cambios={} segundos_con_60_o_mas={}",
            per_second.len(),
            worst,
            per_second.iter().filter(|&&n| n >= 60).count()
        );
    }
    invalid + backwards == 0
}
