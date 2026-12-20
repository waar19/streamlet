//! Diagnóstico exclusivo del patrón de motion. Lee todas las entregas,
//! incluso si Windows repite la marca de tiempo. No interviene NVENC.
use crate::{counter::counter, wgc::Capture};
use gstreamer::{self as gst, prelude::*};
use std::time::Duration;

pub fn measure(capture: &Capture, adapter: u32) -> Result<(), Box<dyn std::error::Error>> {
    gst::init()?;
    let pipeline = gst::parse::launch(
        "appsrc name=source is-live=true format=time max-bytes=0 ! d3d11convert \
         ! video/x-raw(memory:D3D11Memory),format=BGRA,width=640,height=360 ! d3d11download \
         ! videoconvert ! video/x-raw,format=GRAY8 \
         ! appsink name=out sync=false async=false enable-last-sample=false max-buffers=1",
    )?
    .downcast::<gst::Pipeline>()
    .map_err(|_| "pipeline inválido")?;
    let src = pipeline
        .by_name("source")
        .and_then(|e| e.downcast().ok())
        .ok_or("appsrc")?;
    let sink = pipeline
        .by_name("out")
        .and_then(|e| e.downcast::<gstreamer_app::AppSink>().ok())
        .ok_or("appsink")?;
    let mut bridge = capture.attach(&pipeline, src, 120)?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        pipeline.set_state(gst::State::Playing)?;
        capture.start()?;
        let mut stamps = Vec::with_capacity(526);
        for i in 0..526 {
            let (origin, ns, stamp, frame) = capture
                .receive(Duration::from_secs(3))?
                .ok_or("sin cuadros")?;
            let arrival = origin + Duration::from_nanos(ns);
            let time = stamp.cast_signed();
            // PTS sólo para identificar la muestra. El reloj de medición es el de llegada.
            let pts = i * 1_000_000_000 / 120;
            bridge.push(frame, pts)?;
            let sample = sink
                .try_pull_sample(gst::ClockTime::from_seconds(2))
                .ok_or("sin imagen")?;
            let caps = sample
                .caps()
                .and_then(|c| c.structure(0))
                .ok_or("sin caps")?;
            let w = caps.get::<i32>("width")? as usize;
            let h = caps.get::<i32>("height")? as usize;
            let b = sample.buffer().ok_or("sin buffer")?;
            if b.pts() != Some(gst::ClockTime::from_nseconds(pts)) {
                return Err("muestra desordenada".into());
            }
            let pixels = b.map_readable()?;
            let start = h / 2 * w.next_multiple_of(4);
            let row = pixels.get(start..start + w).ok_or("fila incompleta")?;
            let value = counter(row).ok_or_else(|| format!("contador ilegible en cuadro {i}"))?;
            stamps.push((arrival, time, value));
        }
        if capture.take_overflow() != 0 {
            return Err("desbordamiento de WGC".into());
        }
        let active = &stamps[45..];
        let elapsed = (active.last().unwrap().0 - active[0].0).as_secs_f64();
        let (mut same, mut lost, mut false_changes) = (0, 0, 0);
        for p in active.windows(2) {
            let delta = p[1].2.wrapping_sub(p[0].2) & 4095;
            if p[1].1 < p[0].1 || delta >= 2048 {
                return Err("retroceso del reloj o del contador".into());
            }
            if p[1].1 == p[0].1 {
                same += 1;
                lost += usize::from(delta != 0);
            } else {
                false_changes += usize::from(delta == 0);
            }
        }
        let n = active.len() - 1;
        println!(
            "adaptador={adapter} entregas_s={:.2} avance_s={:.2} cambios_s={:.2} tiempos_iguales={same} cambio_sin_avance={lost} avance_sin_cambio={false_changes}",
            n as f64 / elapsed,
            (n - same) as f64 / elapsed,
            (n - same + lost - false_changes) as f64 / elapsed
        );
        Ok(())
    })();
    let _ = pipeline.set_state(gst::State::Null);
    result
}
