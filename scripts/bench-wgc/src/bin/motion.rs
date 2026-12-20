//! Ventana local controlada para comparar capturadores. Sin audio ni red.
#[cfg(not(windows))]
fn main() {
    eprintln!("Se necesita D3D11");
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use gstreamer::{self as gst, prelude::*};
    use std::time::{Duration, Instant};

    let mut args = std::env::args_os().skip(1);
    let seconds = args.next().ok_or("Uso: motion segundos [archivo.mp4]")?;
    let seconds = seconds
        .to_str()
        .ok_or("duración inválida")?
        .parse::<u64>()?;
    let mut file = args.next();
    let fps = match file
        .as_deref()
        .and_then(|arg| arg.to_str())
        .and_then(|arg| arg.strip_prefix("--fps="))
    {
        None => 60u64,
        Some(value) => {
            let rate = value.parse::<u64>()?;
            if !(24..=240).contains(&rate) {
                return Err("El patrón admite de 24 a 240 FPS".into());
            }
            file = None;
            rate
        }
    };
    if !(1..=900).contains(&seconds) || args.next().is_some() {
        return Err("Usa de 1 a 900 segundos y, opcionalmente, un MP4 local H.264".into());
    }
    gst::init()?;
    let pattern;
    let desc = if file.is_some() {
        "filesrc name=clip ! qtdemux name=demux demux.video_0 ! queue ! h264parse ! d3d11h264dec ! d3d11videosink sync=true"
    } else {
        pattern = format!(
            "appsrc name=pattern format=time caps=video/x-raw,format=GRAY8,width=640,height=360,framerate={fps}/1 ! videoconvert ! video/x-raw,format=BGRA ! d3d11videosink sync=true"
        );
        &pattern
    };
    let pipeline = gst::parse::launch(desc)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "pipeline inválido")?;
    if let Some(path) = file {
        let path = std::path::Path::new(&path);
        if !path.is_file() {
            return Err("no existe el MP4".into());
        }
        pipeline
            .by_name("clip")
            .ok_or("falta filesrc")?
            .set_property("location", path.to_str().ok_or("ruta inválida")?);
    } else {
        let source = pipeline
            .by_name("pattern")
            .and_then(|e| e.downcast::<gstreamer_app::AppSrc>().ok())
            .ok_or("falta appsrc")?;
        let mut index = 0u64;
        source.set_callbacks(
            gstreamer_app::AppSrcCallbacks::builder()
                .need_data(move |src, _| {
                    let mut image = vec![28u8; 640 * 360];
                    // Código Gray de 12 bits. Sólo cambia una celda por cuadro.
                    let value = index & 4095;
                    let bits = (1 << 15) | ((value ^ (value >> 1)) << 2) | 1;
                    for cell in 0..16 {
                        if bits & (1 << cell) != 0 {
                            for y in 154..206 {
                                let start = y * 640 + 64 + cell * 32;
                                image[start..start + 32].fill(208);
                            }
                        }
                    }
                    let x = ((index * 240 / fps) as usize % 1200).abs_diff(600);
                    for y in 70..110 {
                        image[y * 640 + x..y * 640 + x + 40].fill(170);
                    }
                    let mut frame = gst::Buffer::from_mut_slice(image);
                    let b = frame.get_mut().unwrap();
                    b.set_pts(gst::ClockTime::from_nseconds(index * 1_000_000_000 / fps));
                    b.set_duration(gst::ClockTime::from_nseconds(1_000_000_000 / fps));
                    index += 1;
                    let _ = src.push_buffer(frame);
                })
                .build(),
        );
    }
    let bus = pipeline.bus().ok_or("sin bus")?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        pipeline.set_state(gst::State::Playing)?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(seconds) {
            if let Some(message) = bus.timed_pop_filtered(
                gst::ClockTime::from_mseconds(100),
                &[gst::MessageType::Error, gst::MessageType::Eos],
            ) {
                match message.view() {
                    gst::MessageView::Error(e) => return Err(e.error().into()),
                    gst::MessageView::Eos(_) => pipeline.seek_simple(
                        gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
                        gst::ClockTime::ZERO,
                    )?,
                    _ => {}
                }
            }
        }
        Ok(())
    })();
    let _ = pipeline.set_state(gst::State::Null);
    result
}
