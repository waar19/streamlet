//! Banco local de NVENC con una referencia 1080p60 previamente grabada.
//! Sólo vídeo, sin publicar ni guardar la recodificación.
#[cfg(not(windows))]
fn main() {
    eprintln!("Se necesita D3D11");
}

#[cfg(windows)]
fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    bench::run()
}

#[cfg(windows)]
mod bench {
    use gstreamer::{self as gst, prelude::*};
    use gstreamer_app::AppSink;
    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
    const Y: usize = 1920 * 1080;
    const N: u64 = 1800;

    fn sample(s: &AppSink, p: &gst::Pipeline) -> Result<gst::Sample> {
        if let Some(frame) = s.try_pull_sample(gst::ClockTime::from_seconds(6)) {
            return Ok(frame);
        }
        if let Some(msg) = p.bus().unwrap().pop_filtered(&[gst::MessageType::Error]) {
            if let gst::MessageView::Error(e) = msg.view() {
                return Err(format!("{} {:?}", e.error(), e.debug()).into());
            }
        }
        Err("timeout or short input".into())
    }

    fn check(path: &str, preset: &str, multi: &str, adapter: i32) -> Result<(u64, u64)> {
        let desc=format!("filesrc name=file ! qtdemux name=d d.video_0 ! h264parse ! avdec_h264 ! videoconvert ! video/x-raw,format=NV12,width=1920,height=1080 ! tee name=t
 t. ! queue max-size-bytes=0 max-size-buffers=64 ! appsink name=reference max-buffers=4 sync=false
 t. ! queue ! d3d11upload adapter={adapter} ! video/x-raw(memory:D3D11Memory),format=NV12 ! nvd3d11h264enc preset={preset} multi-pass={multi} tune=low-latency rc-mode=cbr bitrate=6000 gop-size=120 zerolatency=true bframes=0 ! identity name=meter ! h264parse ! avdec_h264 ! videoconvert ! video/x-raw,format=NV12,width=1920,height=1080 ! appsink name=decoded max-buffers=3 sync=false");
        let p = gst::parse::launch(&desc)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "pipeline")?;
        p.by_name("file").unwrap().set_property("location", path);
        let get = |name| p.by_name(name).unwrap().downcast::<AppSink>().unwrap();
        let (reference, decoded) = (get("reference"), get("decoded"));
        let bytes = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let count = bytes.clone();
        let n = std::sync::atomic::AtomicU64::new(0);
        p.by_name("meter")
            .unwrap()
            .static_pad("src")
            .unwrap()
            .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if n.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < N {
                    if let Some(b) = info.buffer() {
                        count.fetch_add(b.size() as u64, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                gst::PadProbeReturn::Ok
            })
            .unwrap();
        let result = (|| -> Result<(u64, u64)> {
            p.set_state(gst::State::Playing)?;
            let (mut first, mut shift, mut last, mut error, mut sum) = (0, 0, 0, 0u64, 0u64);
            let mut blocks = vec![];
            let mut partial = 0;
            for i in 0..N {
                let a = sample(&reference, &p)?;
                let b = sample(&decoded, &p)?;
                let (a, b) = (a.buffer().unwrap(), b.buffer().unwrap());
                let (x, y) = (a.pts().unwrap().nseconds(), b.pts().unwrap().nseconds());
                if i == 0 {
                    first = x;
                    shift = y as i128 - x as i128;
                }
                if (y as i128 - x as i128 - shift).abs() > 1000 {
                    return Err(format!("PTS mismatch {i}: {x} {y} {shift}").into());
                }
                last = x;
                let (a, b) = (a.map_readable()?, b.map_readable()?);
                assert_eq!((a.len(), b.len()), (Y * 3 / 2, Y * 3 / 2));
                let mut se = 0u64;
                for (&v, &w) in a[..Y].iter().zip(&b[..Y]) {
                    let delta = v as i32 - w as i32;
                    se += (delta * delta) as u64;
                    sum += v as u64;
                }
                error += se;
                partial += se;
                if (i + 1) % 600 == 0 {
                    blocks.push(10.0 * (65025.0 * Y as f64 * 600.0 / partial as f64).log10());
                    partial = 0
                }
            }
            let sec = (last - first) as f64 / 1e9 + 1.0 / 60.0;
            let kbps = bytes.load(std::sync::atomic::Ordering::Relaxed) as f64 * 0.008 / sec;
            println!(
                "{preset}/{multi} n={N} seconds={sec:.3} kbps={kbps:.2} PSNR-Y={:.4} dB chunks={blocks:.3?} sum={sum}",
                10.0 * (65025.0 * Y as f64 * N as f64 / error as f64).log10()
            );
            Ok((sum, last - first))
        })();
        let _ = p.set_state(gst::State::Null);
        result
    }
    fn epoch_ms() -> Result<u128> {
        Ok(std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis())
    }

    // La misma decodificación y subida a D3D11 se mantienen en el control.
    // Limitar por PTS antes de NVENC evita medir la velocidad de una transcodificación
    // sin límite en lugar del coste por segundo a 60 FPS.
    fn power(path: &str, adapter: i32, preset: &str, multi: &str) -> Result<()> {
        let encoder = if preset == "control" {
            String::new()
        } else {
            format!(
                "nvd3d11h264enc preset={preset} multi-pass={multi} tune=low-latency rc-mode=cbr bitrate=6000 gop-size=120 zerolatency=true bframes=0 !"
            )
        };
        let desc = format!(
            "filesrc name=file ! qtdemux name=d d.video_0 ! h264parse ! avdec_h264 ! videoconvert ! video/x-raw,format=NV12,width=1920,height=1080 ! d3d11upload adapter={adapter} ! video/x-raw(memory:D3D11Memory),format=NV12 ! identity sync=true ! {encoder} appsink name=out max-buffers=3 sync=false async=false"
        );
        let p = gst::parse::launch(&desc)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "pipeline")?;
        p.by_name("file").unwrap().set_property("location", path);
        let sink = p.by_name("out").unwrap().downcast::<AppSink>().unwrap();
        let result = (|| -> Result<()> {
            p.set_state(gst::State::Playing)?;
            let first = sample(&sink, &p)?;
            let mut prev = first.buffer().and_then(|b| b.pts()).ok_or("sin PTS")?;
            let start = epoch_ms()?;
            let timer = std::time::Instant::now();
            let mut n = 1;
            let mut last = 0.;
            let mut max_gap = 0f64;
            for _ in 1..1080 {
                let next = sample(&sink, &p)?;
                let pts = next.buffer().and_then(|b| b.pts()).ok_or("sin PTS")?;
                if pts <= prev {
                    return Err("PTS no creciente".into());
                }
                prev = pts;
                let elapsed = timer.elapsed().as_secs_f64();
                max_gap = max_gap.max(elapsed - last);
                last = elapsed;
                n += 1;
            }
            let fps = (n - 1) as f64 / last;
            println!(
                "{preset},{multi},{start},{},{n},{fps:.3},{:.2}",
                epoch_ms()?,
                max_gap * 1000.
            );
            if !(59.5..=60.5).contains(&fps) {
                return Err("la fuente no mantuvo 60 fps".into());
            }
            Ok(())
        })();
        let _ = p.set_state(gst::State::Null);
        result
    }

    pub fn run() -> Result<()> {
        gst::init()?;
        let mut args = std::env::args().skip(1);
        let file = args
            .next()
            .ok_or("Uso: nvenc_probe vídeo.mp4 adaptador quality|power")?;
        let adapter = args
            .next()
            .ok_or("Falta el índice D3D11 de NVIDIA")?
            .parse::<i32>()?;
        if adapter < 0 {
            return Err("Índice inválido".into());
        }
        match args.next().as_deref() {
            Some("power") => {
                println!("preset,multi,start_ms,end_ms,frames,fps,max_gap_ms");
                let profiles = [
                    ("p4", "default"),
                    ("p3", "disabled"),
                    ("p2", "disabled"),
                    ("p4", "disabled"),
                ];
                power(&file, adapter, "control", "none")?;
                for (preset, multi) in profiles {
                    power(&file, adapter, preset, multi)?;
                }
                power(&file, adapter, "control", "none")?;
                for (preset, multi) in profiles.into_iter().rev() {
                    power(&file, adapter, preset, multi)?;
                }
                power(&file, adapter, "control", "none")?;
            }
            Some("quality") => {
                let baseline = check(&file, "p4", "default", adapter)?;
                for preset in ["p4", "p3", "p2"] {
                    if check(&file, preset, "disabled", adapter)? != baseline {
                        return Err("Fuentes distintas".into());
                    }
                }
            }
            _ => return Err("Modo de prueba desconocido".into()),
        }
        Ok(())
    }
}
