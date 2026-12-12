//! Clips y shorts: el último minuto del directo, guardado al pulsar.
//!
//! Cada lienzo en directo guarda en un `ClipBuffer` los paquetes ya
//! codificados de su vídeo y el AAC de la mezcla de la grabación (sin lo que
//! sólo va al directo). Al pulsar se toma una copia (`Clip`), barata porque
//! los datos son `Bytes` compartidos, y se escribe a MP4 aparte.
//!
//! Un clip también se puede empezar y parar (`start_take`/`finish_take`):
//! mientras dura, el búfer guarda todo desde que empezó (hasta `TAKE_SECONDS`).

use super::flv::{MediaPacket, PacketKind, StreamInfo};
use super::output::Headers;
use crate::config::Canvas;
use std::collections::VecDeque;

/// Lo que dura un clip: desde el keyframe anterior a este tiempo antes del final.
pub const CLIP_SECONDS: u32 = 60;
const CLIP_MS: u32 = CLIP_SECONDS * 1000;
/// Lo más que dura un clip empezado a mano: al llegar, se para solo.
pub const TAKE_SECONDS: u32 = 180;
const TAKE_MS: u32 = TAKE_SECONDS * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipKind {
    /// Del lienzo horizontal.
    Clip,
    /// Del lienzo vertical.
    Short,
}

impl ClipKind {
    pub fn canvas(self) -> Canvas {
        match self {
            ClipKind::Clip => Canvas::Main,
            ClipKind::Short => Canvas::Vertical,
        }
    }

    /// Cómo se llama en el nombre del archivo.
    pub fn label(self) -> &'static str {
        match self {
            ClipKind::Clip => "clip",
            ClipKind::Short => "short",
        }
    }
}

/// Copia del último minuto, lista para escribir.
pub struct Clip {
    pub info: StreamInfo,
    pub headers: Headers,
    /// Empieza en un keyframe.
    pub video: Vec<MediaPacket>,
    /// Desde el primer vídeo.
    pub audio: Vec<MediaPacket>,
}

/// Memoria máxima de un búfer: 256 MB. A 6 Mbps cabe de sobra el minuto y
/// medio; a 40 Mbps (4K) el clip sale algo más corto en lugar de llenar la RAM.
const MAX_BYTES: usize = 256 << 20;

pub struct ClipBuffer {
    info: StreamInfo,
    headers: Headers,
    video: VecDeque<MediaPacket>,
    audio: VecDeque<MediaPacket>,
    /// Más allá de esto sin un keyframe nuevo, el búfer se vacía (un
    /// codificador que no manda keyframes no debe llenar la memoria).
    max_ms: u32,
    /// Bytes de vídeo y audio guardados, y su tope.
    bytes: usize,
    max_bytes: usize,
    /// Keyframe en el que empezó el clip a mano en curso.
    take: Option<u32>,
}

impl ClipBuffer {
    pub fn new(info: StreamInfo, keyframe_sec: u32) -> Self {
        Self {
            info,
            headers: Headers::default(),
            video: VecDeque::new(),
            audio: VecDeque::new(),
            max_ms: 2 * (CLIP_MS.max(TAKE_MS) + keyframe_sec.max(1) * 1000),
            bytes: 0,
            max_bytes: MAX_BYTES,
            take: None,
        }
    }

    #[cfg(test)]
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Memoria que ocupan los paquetes guardados.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    fn clear(&mut self) {
        self.video.clear();
        self.audio.clear();
        self.bytes = 0;
        self.take = None;
    }

    /// Empieza un clip a mano en el último keyframe. `false` si aún no hay vídeo.
    pub fn start_take(&mut self) -> bool {
        self.take = self.video.iter().rev().find(|p| p.keyframe).map(|p| p.ts_ms);
        self.take.is_some()
    }

    pub fn taking(&self) -> bool {
        self.take.is_some()
    }

    /// Termina el clip a mano: todo desde su keyframe hasta ahora.
    pub fn finish_take(&mut self) -> Option<Clip> {
        let from = self.take.take()?;
        if self.headers.video.is_empty() {
            return None;
        }
        // Si el tope de memoria ya quitó el principio, desde lo más viejo.
        let start = self.video.iter().position(|p| p.keyframe && p.ts_ms >= from).unwrap_or(0);
        let first = self.video.get(start)?.ts_ms;
        let clip = Clip {
            info: self.info,
            headers: self.headers.clone(),
            video: self.video.range(start..).cloned().collect(),
            audio: self.audio.iter().filter(|a| a.ts_ms >= first).cloned().collect(),
        };
        self.trim();
        Some(clip)
    }

    /// Vídeo de la pista 0 del lienzo. Una cabecera distinta (otro tamaño u
    /// otro codificador) vacía el búfer: no se mezclan dos vídeos en un MP4.
    pub fn push_video(&mut self, pkt: &MediaPacket) {
        if pkt.kind != PacketKind::Video || pkt.track != 0 {
            return;
        }
        if pkt.header {
            if self.headers.video.first().is_none_or(|h| h.data != pkt.data) {
                self.headers.video = vec![pkt.clone()];
                self.clear();
            }
            return;
        }
        if self.video.is_empty() && !pkt.keyframe {
            return;
        }
        self.bytes += pkt.data.len();
        self.video.push_back(pkt.clone());
        self.trim();
    }

    /// AAC de la mezcla de la grabación.
    pub fn push_audio(&mut self, pkt: &MediaPacket) {
        if pkt.kind != PacketKind::Audio || pkt.header {
            return;
        }
        if self.video.front().is_some_and(|v| pkt.ts_ms >= v.ts_ms) {
            self.bytes += pkt.data.len();
            self.audio.push_back(pkt.clone());
        }
    }

    pub fn ready(&self) -> bool {
        !self.video.is_empty() && !self.headers.video.is_empty()
    }

    /// El paquete más viejo que se guarda.
    pub fn oldest_ms(&self) -> Option<u32> {
        self.video.front().map(|p| p.ts_ms)
    }

    /// Quita GOP enteros del principio mientras el siguiente keyframe quede a
    /// un minuto o más del final: así siempre se puede empezar un minuto atrás.
    fn trim(&mut self) {
        let Some(last) = self.video.back().map(|p| p.ts_ms) else { return };
        if self.video.front().is_some_and(|p| last.wrapping_sub(p.ts_ms) > self.max_ms) {
            self.clear();
            return;
        }
        // Un GOP entero fuera si sobra tiempo o memoria (nunca el último). Lo
        // de un clip a mano sólo sale por memoria.
        while let Some(next) = self.video.iter().skip(1).position(|p| p.keyframe).map(|i| i + 1) {
            let over_memory = self.bytes > self.max_bytes;
            let old = last.wrapping_sub(self.video[next].ts_ms) >= CLIP_MS
                && self.take.is_none_or(|from| self.video[next].ts_ms <= from);
            if !old && !over_memory {
                break;
            }
            let freed: usize = self.video.drain(..next).map(|p| p.data.len()).sum();
            self.bytes -= freed;
            let start = self.video.front().map_or(last, |p| p.ts_ms);
            while self.audio.front().is_some_and(|a| a.ts_ms < start) {
                self.bytes -= self.audio.pop_front().map_or(0, |a| a.data.len());
            }
        }
    }

    /// El último minuto (desde el keyframe más reciente que quede a un minuto
    /// o más del final; si el directo es más corto, desde el principio).
    pub fn snapshot(&self) -> Option<Clip> {
        // Sin la cabecera del vídeo, el MP4 no se podría reproducir.
        if self.headers.video.is_empty() {
            return None;
        }
        let last = self.video.back()?.ts_ms;
        let target = last.saturating_sub(CLIP_MS);
        let start = self.video.iter().rposition(|p| p.keyframe && p.ts_ms <= target).unwrap_or(0);
        let from = self.video[start].ts_ms;
        Some(Clip {
            info: self.info,
            headers: self.headers.clone(),
            video: self.video.range(start..).cloned().collect(),
            audio: self.audio.iter().filter(|a| a.ts_ms >= from).cloned().collect(),
        })
    }
}

/// Nombre del archivo: «<título> – short 21-05.mp4» o, sin título, «Short 2026-12-11 21-05-09.mp4».
pub fn clip_file_name(title: Option<&str>, kind: ClipKind, now: chrono::NaiveDateTime) -> String {
    let title: String = title
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        // Empezando por punto sería un archivo oculto.
        .trim_start_matches(['.', ' '])
        .chars()
        .take(80)
        .collect::<String>();
    // Los nombres caben en 255 bytes: con letras de varios bytes, 80 caracteres no bastan.
    let mut end = title.len().min(200);
    while !title.is_char_boundary(end) {
        end -= 1;
    }
    let title = title[..end].trim().to_string();
    if title.is_empty() {
        let label = kind.label();
        let mut first = label.chars();
        let label: String = first.next().map(|c| c.to_uppercase().chain(first).collect()).unwrap_or_default();
        format!("{label} {}.mp4", now.format("%Y-%m-%d %H-%M-%S"))
    } else {
        format!("{title} – {} {}.mp4", kind.label(), now.format("%H-%M"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::flv;

    fn info() -> StreamInfo {
        StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 1000, audio_kbps: 128, hevc: false }
    }

    fn header(byte: u8) -> MediaPacket {
        flv::video_sequence_header_track(&[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 0, 1, byte], false, 0)
    }

    /// Mete `ms` milisegundos desde `from`: vídeo cada 33 ms (keyframe cada 2 s) y audio cada 21 ms.
    fn feed(buffer: &mut ClipBuffer, from: u32, ms: u32) {
        let (mut v, mut a) = (from.div_ceil(33) * 33, from.div_ceil(21) * 21);
        while v < from + ms || a < from + ms {
            if v <= a {
                buffer.push_video(&flv::video_frame(&[1, 2, 3], v % 2000 < 33, v, 0, false));
                v += 33;
            } else {
                buffer.push_audio(&flv::audio_frame(&[9; 9], a));
                a += 21;
            }
        }
    }

    fn buffer_after(secs: u32) -> ClipBuffer {
        let mut buffer = ClipBuffer::new(info(), 2);
        buffer.push_video(&header(0));
        feed(&mut buffer, 0, secs * 1000);
        buffer
    }

    #[test]
    fn clip_starts_at_keyframe_a_minute_back() {
        let clip = buffer_after(90).snapshot().unwrap();
        let (first, last) = (clip.video[0].ts_ms, clip.video.last().unwrap().ts_ms);
        assert!(clip.video[0].keyframe);
        assert!((60_000..=62_000).contains(&(last - first)), "{}", last - first);
        assert!(clip.audio[0].ts_ms >= first && clip.audio[0].ts_ms < first + 30);
        assert_eq!(clip.headers.video.len(), 1, "lleva la cabecera del vídeo");
    }

    #[test]
    fn short_stream_keeps_everything_from_first_keyframe() {
        let clip = buffer_after(20).snapshot().unwrap();
        assert_eq!(clip.video[0].ts_ms, 0);
        assert!(clip.video.last().unwrap().ts_ms >= 19_900);
    }

    #[test]
    fn buffer_stays_bounded() {
        let buffer = buffer_after(600);
        let clip = buffer.snapshot().unwrap();
        assert!(buffer.oldest_ms().unwrap() >= 600_000 - 64_000, "{:?}", buffer.oldest_ms());
        assert!(clip.video.len() < 62 * 31, "{}", clip.video.len());
    }

    #[test]
    fn a_heavy_stream_stays_under_the_memory_cap() {
        // 3 bytes por fotograma y audio de 9: con un tope de 20 KB caben
        // unos 6 s; sin tope se guardarían más de 60.
        let mut buffer = ClipBuffer::new(info(), 2).with_max_bytes(20_000);
        buffer.push_video(&header(0));
        feed(&mut buffer, 0, 90_000);
        assert!(buffer.bytes() <= 20_000, "{} bytes", buffer.bytes());
        let clip = buffer.snapshot().unwrap();
        assert!(clip.video[0].keyframe, "sigue empezando en un keyframe");
        assert!(clip.video.last().unwrap().ts_ms >= 89_900, "con lo último");
        assert!(clip.audio.first().is_some_and(|a| a.ts_ms >= clip.video[0].ts_ms));
    }

    #[test]
    fn the_cap_never_empties_a_single_gop() {
        // Un solo GOP más grande que el tope: se queda (es lo único que hay).
        let mut buffer = ClipBuffer::new(info(), 30).with_max_bytes(10);
        buffer.push_video(&header(0));
        for ts in [0u32, 33, 66] {
            buffer.push_video(&flv::video_frame(&[1, 2, 3, 4, 5, 6], ts == 0, ts, 0, false));
        }
        assert!(buffer.ready());
    }

    #[test]
    fn a_take_keeps_everything_from_its_start() {
        let mut buffer = buffer_after(10);
        assert!(buffer.start_take());
        assert!(buffer.taking());
        feed(&mut buffer, 10_000, 120_000);
        let clip = buffer.finish_take().unwrap();
        let (first, last) = (clip.video[0].ts_ms, clip.video.last().unwrap().ts_ms);
        assert!(clip.video[0].keyframe);
        assert!((8_000..=10_000).contains(&first), "empieza en el keyframe de cuando se pulsó: {first}");
        assert!(last >= 129_900, "{last}");
        assert!(clip.audio[0].ts_ms >= first);
        assert!(!buffer.taking());
    }

    #[test]
    fn the_last_minute_still_works_during_a_take() {
        let mut buffer = buffer_after(10);
        buffer.start_take();
        feed(&mut buffer, 10_000, 120_000);
        let clip = buffer.snapshot().unwrap();
        let (first, last) = (clip.video[0].ts_ms, clip.video.last().unwrap().ts_ms);
        assert!((60_000..=62_000).contains(&(last - first)), "{}", last - first);
    }

    #[test]
    fn after_a_take_the_buffer_goes_back_to_a_minute() {
        let mut buffer = buffer_after(10);
        buffer.start_take();
        feed(&mut buffer, 10_000, 120_000);
        buffer.finish_take().unwrap();
        feed(&mut buffer, 130_000, 5_000);
        assert!(buffer.oldest_ms().unwrap() >= 135_000 - 64_000, "{:?}", buffer.oldest_ms());
    }

    #[test]
    fn a_new_video_header_cancels_the_take() {
        let mut buffer = buffer_after(10);
        buffer.start_take();
        buffer.push_video(&header(1));
        assert!(!buffer.taking());
        assert!(buffer.finish_take().is_none());
    }

    #[test]
    fn no_take_before_there_is_video() {
        let mut buffer = ClipBuffer::new(info(), 2);
        assert!(!buffer.start_take());
        assert!(buffer.finish_take().is_none());
    }

    #[test]
    fn no_keyframe_no_clip() {
        let mut buffer = ClipBuffer::new(info(), 2);
        buffer.push_video(&header(0));
        for i in 1..30u32 {
            buffer.push_video(&flv::video_frame(&[1], false, i * 33, 0, false));
        }
        assert!(!buffer.ready());
        assert!(buffer.snapshot().is_none());
    }

    #[test]
    fn new_video_header_restarts_buffer() {
        let mut buffer = buffer_after(10);
        buffer.push_video(&header(0));
        assert!(buffer.ready(), "la misma cabecera no vacía nada");
        buffer.push_video(&header(7));
        assert!(!buffer.ready(), "cabecera nueva: hasta el siguiente keyframe no hay clip");
        feed(&mut buffer, 10_000, 5000);
        let clip = buffer.snapshot().unwrap();
        assert!(clip.video[0].keyframe && clip.video[0].ts_ms > 10_000, "{}", clip.video[0].ts_ms);
        assert!(clip.audio[0].ts_ms >= clip.video[0].ts_ms);
        assert_eq!(clip.headers.video[0].data, header(7).data);
    }

    #[test]
    fn no_header_no_clip() {
        let mut buffer = ClipBuffer::new(info(), 2);
        feed(&mut buffer, 0, 3000);
        assert!(!buffer.ready());
        assert!(buffer.snapshot().is_none());
    }

    #[test]
    fn ignores_other_video_tracks() {
        let mut buffer = ClipBuffer::new(info(), 2);
        buffer.push_video(&header(0));
        buffer.push_video(&flv::video_frame_track(1, true, 0, 0, false, 1, |d| {
            d.push(1);
            true
        }).unwrap());
        assert!(!buffer.ready());
    }

    #[test]
    fn clip_name_uses_stream_title() {
        let at = chrono::NaiveDate::from_ymd_opt(2026, 12, 11).unwrap().and_hms_opt(21, 5, 9).unwrap();
        assert_eq!(clip_file_name(Some("Jugando Elden Ring"), ClipKind::Short, at), "Jugando Elden Ring – short 21-05.mp4");
        assert_eq!(clip_file_name(Some("a/b: c?*"), ClipKind::Clip, at), "ab c – clip 21-05.mp4");
        assert_eq!(clip_file_name(None, ClipKind::Short, at), "Short 2026-12-11 21-05-09.mp4");
        assert_eq!(clip_file_name(Some("  /?  "), ClipKind::Clip, at), "Clip 2026-12-11 21-05-09.mp4");
        assert_eq!(clip_file_name(Some(&"x".repeat(200)), ClipKind::Clip, at), format!("{} – clip 21-05.mp4", "x".repeat(80)));
    }

    #[test]
    fn clip_name_fits_the_file_system() {
        let at = chrono::NaiveDate::from_ymd_opt(2026, 12, 11).unwrap().and_hms_opt(21, 5, 9).unwrap();
        // 255 bytes por nombre, con sitio para « (99)».
        let name = clip_file_name(Some(&"漢".repeat(200)), ClipKind::Short, at);
        assert!(name.len() <= 240, "{} bytes", name.len());
        assert!(name.ends_with(" – short 21-05.mp4"));
        // Un título que empieza por punto daría un archivo oculto.
        assert_eq!(clip_file_name(Some("...y volvemos"), ClipKind::Clip, at), "y volvemos – clip 21-05.mp4");
    }
}
