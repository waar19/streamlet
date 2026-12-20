//! Cuenta las unidades AVC sin guardarlas.
use crate::wgc::{Bridge, Capture};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type OutputSample = (Instant, Option<gst::ClockTime>);

pub struct Encoder {
    pipeline: gst::Pipeline,
    source: gst_app::AppSrc,
    pub bridge: Bridge,
    output: Arc<Mutex<Vec<OutputSample>>>,
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Encoder {
    pub fn new(capture: &Capture) -> Result<Self> {
        gst::init()?;
        let pipeline = gst::parse::launch(
            "appsrc name=frames is-live=true format=time max-buffers=4 max-bytes=0 \
             ! d3d11convert ! video/x-raw(memory:D3D11Memory),format=NV12,width=1920,height=1080 \
             ! nvd3d11h264enc bitrate=6000 gop-size=120 bframes=0 zerolatency=true \
             ! video/x-h264,stream-format=avc,alignment=au \
             ! appsink name=encoded sync=false async=false enable-last-sample=false",
        )?
        .downcast::<gst::Pipeline>()
        .map_err(|_| "falta pipeline")?;

        let source = pipeline
            .by_name("frames")
            .and_then(|e| e.downcast::<gst_app::AppSrc>().ok())
            .ok_or("falta appsrc")?;

        let bridge = capture.attach(&pipeline, source.clone(), 60)?;
        let sink = pipeline
            .by_name("encoded")
            .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
            .ok_or("falta appsink")?;
        let output = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::clone(&output);
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    received
                        .lock()
                        .unwrap()
                        .push((Instant::now(), buffer.pts()));
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        let encoder = Self {
            pipeline,
            source,
            output,
            bridge,
        };
        encoder.pipeline.set_state(gst::State::Playing)?;
        Ok(encoder)
    }
    pub fn finish(&self, sent: usize) -> Result<()> {
        self.source.end_of_stream()?;
        let msg = self
            .pipeline
            .bus()
            .unwrap()
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(5),
                &[gst::MessageType::Error, gst::MessageType::Eos],
            )
            .ok_or("NVENC no finalizó a tiempo")?;
        if let gst::MessageView::Error(e) = msg.view() {
            return Err(format!("{} {:?}", e.error(), e.debug()).into());
        }
        let out = self.output.lock().unwrap();
        if out.len() < 47 {
            return Err("salida insuficiente".into());
        }
        let active = &out[45..];
        let elapsed = (active.last().unwrap().0 - active[0].0).as_secs_f64();
        let invalid = out.iter().filter(|(_, pts)| pts.is_none()).count()
            + out
                .windows(2)
                .filter(|p| p[1].1.is_some() && p[1].1 <= p[0].1)
                .count();
        let mut gaps: Vec<_> = active
            .windows(2)
            .map(|p| (p[1].0 - p[0].0).as_secs_f64() * 1000.0)
            .collect();
        gaps.sort_unstable_by(f64::total_cmp);
        let p99 = gaps[(99 * gaps.len()).div_ceil(100) - 1];
        let stalls = gaps.iter().filter(|&&gap| gap > 50.0).count();
        println!(
            "enviados={sent} codificados={} pts_invalidos={invalid} nvenc_fps={:.2} salida_p99_ms={p99:.2} salida_mayor_50ms={stalls}",
            out.len(),
            (active.len() - 1) as f64 / elapsed
        );
        if invalid != 0 || out.len() != sent {
            return Err("faltan cuadros o tiempos de NVENC".into());
        }
        Ok(())
    }
}
