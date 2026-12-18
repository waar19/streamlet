//! Codificador AAC-LC en Linux con el `avenc_aac` de GStreamer (el AAC nativo
//! de FFmpeg, en gstreamer1.0-libav).
//!
//! Mismo contrato que el de macOS: cada `encode` recibe un bloque PCM y
//! devuelve como mucho un paquete AAC crudo (sin ADTS). Los bloques se empujan
//! por un pad propio en el hilo que llama, así que el codificador corre en ese
//! mismo hilo y lo que sale ya está listo al volver.

use super::gst_util;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Frames que el AAC de FFmpeg retiene al empezar (su `initial_padding`).
const ENCODER_DELAY: u32 = 1024;

pub struct AacEncoder {
    chain: Chain,
    sample_rate: u32,
    output_rate: u32,
    channels: u32,
    frames_per_packet: u32,
    bitrate_bps: u32,
    /// Paquete devuelto por el último `encode`.
    current: Vec<u8>,
}

/// El pipeline de una «sesión» del codificador (se rehace en `reset`).
struct Chain {
    pipeline: gst::Pipeline,
    src: gst::Pad,
    packets: Arc<Mutex<VecDeque<Vec<u8>>>>,
    /// Frames empujados (marca de tiempo del siguiente bloque).
    frames: u64,
}

impl Drop for Chain {
    fn drop(&mut self) {
        let _ = self.src.set_active(false);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Chain {
    /// En otro hilo: puede llamarse desde el de audio, que está en MMCSS (ver
    /// `gst_util::on_plain_thread`).
    fn new(sample_rate: u32, output_rate: u32, channels: u32, bitrate_bps: u32) -> Result<Self, String> {
        gst_util::on_plain_thread(|| Self::build(sample_rate, output_rate, channels, bitrate_bps))
    }

    fn build(sample_rate: u32, output_rate: u32, channels: u32, bitrate_bps: u32) -> Result<Self, String> {
        gst_util::init()?;
        let make = |name: &str| gst::ElementFactory::make(name).build().map_err(|_| format!("falta el elemento {name} de GStreamer"));
        let encoder = gst::ElementFactory::make("avenc_aac")
            .property("bitrate", bitrate_bps as i32)
            .build()
            .map_err(|_| "falta el codificador avenc_aac: instala gstreamer1.0-libav".to_string())?;
        let rate = gst::ElementFactory::make("capsfilter")
            .property("caps", gst::Caps::builder("audio/x-raw").field("rate", output_rate as i32).build())
            .build()
            .map_err(|e| e.to_string())?;
        let raw = gst::Caps::builder("audio/mpeg").field("mpegversion", 4i32).field("stream-format", "raw").build();
        let packets: Arc<Mutex<VecDeque<Vec<u8>>>> = Arc::default();
        let out = packets.clone();
        let sink = gst_app::AppSink::builder().caps(&raw).sync(false).build();
        sink.set_property("async", false);
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if let Some(map) = sample.buffer().and_then(|b| b.map_readable().ok())
                        && let Ok(mut q) = out.lock()
                    {
                        q.push_back(map.to_vec());
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let chain = [make("audioconvert")?, make("audioresample")?, rate, encoder, sink.upcast()];
        let pipeline = gst::Pipeline::new();
        pipeline.add_many(&chain).map_err(|e| e.to_string())?;
        gst::Element::link_many(&chain).map_err(|e| format!("no se pudo montar el codificador AAC: {e}"))?;
        pipeline.set_state(gst::State::Playing).map_err(|_| "el codificador AAC no arrancó".to_string())?;

        // Pad propio: los bloques entran por aquí en el hilo de `encode`.
        let src = gst::Pad::builder(gst::PadDirection::Src).name("pcm").build();
        let input = chain[0].static_pad("sink").ok_or("audioconvert sin pad de entrada")?;
        src.set_active(true).map_err(|e| e.to_string())?;
        src.link(&input).map_err(|e| format!("no se pudo conectar el codificador AAC: {e:?}"))?;
        let caps = gst::Caps::builder("audio/x-raw")
            .field("format", "F32LE")
            .field("rate", sample_rate as i32)
            .field("channels", channels as i32)
            .field("layout", "interleaved")
            .build();
        let ok = src.push_event(gst::event::StreamStart::new("midulive-aac"))
            && src.push_event(gst::event::Caps::new(&caps))
            && src.push_event(gst::event::Segment::new(&gst::FormattedSegment::<gst::ClockTime>::new()));
        if !ok {
            return Err("el codificador AAC rechazó el formato".into());
        }
        Ok(Self { pipeline, src, packets, frames: 0 })
    }
}

impl AacEncoder {
    /// `frames_per_packet` es el tamaño de bloque de `encode` (1024 en AAC-LC).
    /// Si `output_rate` no es `sample_rate`, se convierte la frecuencia.
    /// Los errores son negativos (como los `OSStatus` de macOS) y se registran.
    pub fn new(sample_rate: u32, output_rate: u32, channels: u32, frames_per_packet: u32, bitrate_bps: u32) -> Result<Self, i32> {
        let chain = Chain::new(sample_rate, output_rate, channels, bitrate_bps).map_err(|e| {
            log::warn!("Codificador AAC: {e}");
            -1
        })?;
        Ok(Self { chain, sample_rate, output_rate, channels, frames_per_packet, bitrate_bps, current: Vec::new() })
    }

    /// Frames de retardo del codificador.
    pub fn leading_frames(&self) -> u32 {
        ENCODER_DELAY
    }

    /// Codifica exactamente un bloque (`frames_per_packet` frames intercalados).
    /// Devuelve el paquete AAC crudo, o `None` si el codificador aún lo retiene.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Option<&[u8]>, i32> {
        let frames = (pcm.len() / self.channels.max(1) as usize) as u64;
        let mut buffer = gst::Buffer::from_mut_slice(pcm.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>());
        {
            let rate = u64::from(self.sample_rate);
            let b = buffer.get_mut().ok_or(-2)?;
            b.set_pts(gst::ClockTime::from_nseconds(self.chain.frames * 1_000_000_000 / rate));
            b.set_duration(gst::ClockTime::from_nseconds(frames * 1_000_000_000 / rate));
        }
        self.chain.frames += frames;
        if let Err(e) = self.chain.src.push(buffer) {
            log::warn!("Codificador AAC: {e:?}");
            return Err(-3);
        }
        let packet = self.chain.packets.lock().map_err(|_| -4)?.pop_front();
        Ok(packet.map(|p| {
            self.current = p;
            self.current.as_slice()
        }))
    }

    /// Descarta lo que retiene el codificador (tras una discontinuidad).
    pub fn reset(&mut self) {
        match Chain::new(self.sample_rate, self.output_rate, self.channels, self.bitrate_bps) {
            Ok(chain) => self.chain = chain,
            Err(e) => log::warn!("Codificador AAC: no se pudo reiniciar: {e}"),
        }
        let _ = self.frames_per_packet;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un tono de 1 kHz: sale un paquete por bloque tras el retardo, a 48 y a 44,1 kHz.
    #[test]
    fn encodes_a_tone() {
        for rate in [48_000u32, 44_100] {
            let mut enc = AacEncoder::new(48_000, rate, 2, 1024, 160_000).expect("hace falta gstreamer1.0-libav");
            let mut packets = 0;
            let mut bytes = 0;
            let mut t = 0f32;
            for _ in 0..100 {
                let mut block = Vec::with_capacity(2048);
                for _ in 0..1024 {
                    let s = (t * std::f32::consts::TAU * 1000.0 / 48_000.0).sin() * 0.5;
                    block.extend([s, s]);
                    t += 1.0;
                }
                if let Some(p) = enc.encode(&block).unwrap() {
                    assert!(p.len() > 8 && p[0] != 0xFF, "paquete crudo, sin ADTS");
                    packets += 1;
                    bytes += p.len();
                }
            }
            let expected = 100 * 1024 * rate as usize / 48_000 / 1024;
            println!("{rate} Hz: {packets} paquetes, {} kbps", bytes * 8 * rate as usize / 1024 / packets / 1000);
            assert!(packets + 3 >= expected && packets <= expected, "{packets} paquetes (≈{expected})");
            enc.reset();
            assert!(enc.encode(&vec![0.0; 2048]).is_ok());
        }
    }
}
