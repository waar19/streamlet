//! Grabación en Matroska (MKV). Cada grupo de imágenes (cluster) se escribe
//! entero en cuanto se cierra, con el tamaño del segmento «desconocido» hasta
//! el final: si la app se cierra de golpe o se va la luz, el archivo se abre
//! con todo lo grabado hasta unos segundos antes, sin índices intermedios.
//! Al terminar se rellenan la duración, el índice para saltar (Cues) y el
//! tamaño del segmento.

use super::{Container, Durable, video_header_len};
use crate::engine::flv::{AAC_LC_48K_STEREO_ASC, MediaPacket, PacketKind, StreamInfo};
use std::io::{Seek, SeekFrom, Write};

// Identificadores de los elementos (con sus bits de longitud, como van escritos).
const EBML: u32 = 0x1A45_DFA3;
const EBML_VERSION: u32 = 0x4286;
const EBML_READ_VERSION: u32 = 0x42F7;
const EBML_MAX_ID_LENGTH: u32 = 0x42F2;
const EBML_MAX_SIZE_LENGTH: u32 = 0x42F3;
const DOC_TYPE: u32 = 0x4282;
const DOC_TYPE_VERSION: u32 = 0x4287;
const DOC_TYPE_READ_VERSION: u32 = 0x4285;
pub(super) const SEGMENT: u32 = 0x1853_8067;
pub(super) const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
pub(super) const VOID: u32 = 0xEC;
pub(super) const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const MUXING_APP: u32 = 0x4D80;
const WRITING_APP: u32 = 0x5741;
pub(super) const DURATION: u32 = 0x4489;
pub(super) const TRACKS: u32 = 0x1654_AE6B;
pub(super) const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_UID: u32 = 0x73C5;
const TRACK_TYPE: u32 = 0x83;
const FLAG_DEFAULT: u32 = 0x88;
const FLAG_LACING: u32 = 0x9C;
const LANGUAGE: u32 = 0x22_B59C;
pub(super) const CODEC_ID: u32 = 0x86;
const CODEC_PRIVATE: u32 = 0x63A2;
pub(super) const NAME: u32 = 0x536E;
const DEFAULT_DURATION: u32 = 0x23_E383;
const VIDEO: u32 = 0xE0;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
const AUDIO: u32 = 0xE1;
const SAMPLING_FREQUENCY: u32 = 0xB5;
const CHANNELS: u32 = 0x9F;
pub(super) const CLUSTER: u32 = 0x1F43_B675;
pub(super) const TIMESTAMP: u32 = 0xE7;
pub(super) const SIMPLE_BLOCK: u32 = 0xA3;
pub(super) const CUES: u32 = 0x1C53_BB6B;
const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
const CUE_TRACK_POSITIONS: u32 = 0xB7;
const CUE_TRACK: u32 = 0xF7;
const CUE_CLUSTER_POSITION: u32 = 0xF1;

/// Tamaño «desconocido» (8 bytes): el segmento se lee hasta el final del archivo.
const UNKNOWN_SIZE: [u8; 8] = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
/// Hueco al principio para el índice de elementos (SeekHead), que se escribe al final.
const SEEK_HEAD_ROOM: usize = 96;
/// Un cluster se cierra en cada keyframe y, como mucho, cada 5 s: es lo que
/// se perdería con un corte de luz.
const CLUSTER_MAX_MS: u64 = 5_000;
/// Como en el MP4: cada cuánto se asegura lo escrito en el disco.
const SYNC_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

const VIDEO_TRACK: u64 = 1;

fn put_id(out: &mut Vec<u8>, id: u32) {
    let bytes = id.to_be_bytes();
    let skip = bytes.iter().take_while(|b| **b == 0).count();
    out.extend_from_slice(&bytes[skip..]);
}

/// Tamaño en el formato de EBML, con los menos bytes posibles.
fn put_size(out: &mut Vec<u8>, size: u64) {
    let len = (1..=8u32).find(|len| size < (1u64 << (7 * len)) - 1).unwrap_or(8);
    let marked = size | (1u64 << (7 * len));
    out.extend_from_slice(&marked.to_be_bytes()[8 - len as usize..]);
}

fn element(out: &mut Vec<u8>, id: u32, body: &[u8]) {
    put_id(out, id);
    put_size(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn uint(out: &mut Vec<u8>, id: u32, value: u64) {
    let bytes = value.to_be_bytes();
    let skip = bytes.iter().take_while(|b| **b == 0).count().min(7);
    element(out, id, &bytes[skip..]);
}

fn float(out: &mut Vec<u8>, id: u32, value: f64) {
    element(out, id, &value.to_be_bytes());
}

fn master(out: &mut Vec<u8>, id: u32, fill: impl FnOnce(&mut Vec<u8>)) {
    let mut body = Vec::new();
    fill(&mut body);
    element(out, id, &body);
}

/// Un hueco (`Void`) que ocupa exactamente `len` bytes (al menos 2).
fn void(out: &mut Vec<u8>, len: usize) {
    put_id(out, VOID);
    // Con 8 bytes de tamaño basta cualquier hueco y la cuenta es fija.
    let body = len.saturating_sub(1 + 8);
    out.push(0x01);
    out.extend_from_slice(&(body as u64).to_be_bytes()[1..]);
    out.resize(out.len() + body, 0);
}

pub(super) struct MkvWriter<W: Write + Seek> {
    w: W,
    pos: u64,
    info: StreamInfo,
    audio_names: Vec<String>,
    video_config: Vec<u8>,
    hevc: bool,
    /// Ya se escribieron la cabecera, la información y las pistas.
    started: bool,
    /// Dónde empiezan los datos del segmento (las posiciones se cuentan desde aquí).
    segment_data: u64,
    segment_size_at: u64,
    seek_head_at: u64,
    duration_at: u64,
    info_at: u64,
    tracks_at: u64,
    /// El cluster en curso: su tiempo y sus bloques (se escribe entero al cerrarse).
    cluster: Option<(u64, Vec<u8>)>,
    /// Keyframes de vídeo: tiempo y posición de su cluster (para saltar).
    cues: Vec<(u64, u64)>,
    /// El final de lo grabado (ms), para la duración.
    end_ms: u64,
    since_sync: std::time::Instant,
}

impl<W: Write + Seek + Durable> MkvWriter<W> {
    pub(super) fn new(w: W, info: &StreamInfo, audio_names: &[String]) -> Self {
        Self {
            w,
            pos: 0,
            info: *info,
            audio_names: audio_names.to_vec(),
            video_config: Vec::new(),
            hevc: info.hevc,
            started: false,
            segment_data: 0,
            segment_size_at: 0,
            seek_head_at: 0,
            duration_at: 0,
            info_at: 0,
            tracks_at: 0,
            cluster: None,
            cues: Vec::new(),
            end_ms: 0,
            since_sync: std::time::Instant::now(),
        }
    }

    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.w.write_all(bytes)?;
        self.pos += bytes.len() as u64;
        Ok(())
    }

    /// Cabecera, información y pistas: con la configuración del vídeo ya sabida.
    fn start(&mut self) -> std::io::Result<()> {
        self.started = true;
        let mut out = Vec::with_capacity(1024);
        master(&mut out, EBML, |b| {
            uint(b, EBML_VERSION, 1);
            uint(b, EBML_READ_VERSION, 1);
            uint(b, EBML_MAX_ID_LENGTH, 4);
            uint(b, EBML_MAX_SIZE_LENGTH, 8);
            element(b, DOC_TYPE, b"matroska");
            uint(b, DOC_TYPE_VERSION, 4);
            uint(b, DOC_TYPE_READ_VERSION, 2);
        });
        put_id(&mut out, SEGMENT);
        self.segment_size_at = out.len() as u64;
        out.extend_from_slice(&UNKNOWN_SIZE);
        self.segment_data = out.len() as u64;
        self.seek_head_at = out.len() as u64;
        void(&mut out, SEEK_HEAD_ROOM);

        self.info_at = out.len() as u64 - self.segment_data;
        let app = crate::APP_NAME;
        let mut info = Vec::new();
        uint(&mut info, TIMESTAMP_SCALE, 1_000_000);
        element(&mut info, MUXING_APP, app.as_bytes());
        element(&mut info, WRITING_APP, app.as_bytes());
        let duration_in_info = info.len() + 3;
        float(&mut info, DURATION, 0.0);
        put_id(&mut out, INFO);
        put_size(&mut out, info.len() as u64);
        self.duration_at = out.len() as u64 + duration_in_info as u64;
        out.extend_from_slice(&info);

        self.tracks_at = out.len() as u64 - self.segment_data;
        let (info, names, config, hevc) = (&self.info, &self.audio_names, &self.video_config, self.hevc);
        master(&mut out, TRACKS, |b| {
            master(b, TRACK_ENTRY, |t| {
                uint(t, TRACK_NUMBER, VIDEO_TRACK);
                uint(t, TRACK_UID, VIDEO_TRACK);
                uint(t, TRACK_TYPE, 1);
                uint(t, FLAG_LACING, 0);
                element(t, LANGUAGE, b"und");
                element(t, CODEC_ID, if hevc { b"V_MPEGH/ISO/HEVC" } else { b"V_MPEG4/ISO/AVC" });
                if !config.is_empty() {
                    element(t, CODEC_PRIVATE, config);
                }
                uint(t, DEFAULT_DURATION, 1_000_000_000 / u64::from(info.fps.max(1)));
                master(t, VIDEO, |v| {
                    uint(v, PIXEL_WIDTH, u64::from(info.width));
                    uint(v, PIXEL_HEIGHT, u64::from(info.height));
                });
            });
            for (ix, name) in names.iter().enumerate() {
                let number = VIDEO_TRACK + 1 + ix as u64;
                master(b, TRACK_ENTRY, |t| {
                    uint(t, TRACK_NUMBER, number);
                    uint(t, TRACK_UID, number);
                    uint(t, TRACK_TYPE, 2);
                    uint(t, FLAG_DEFAULT, u64::from(ix == 0));
                    uint(t, FLAG_LACING, 0);
                    element(t, LANGUAGE, b"und");
                    element(t, NAME, name.as_bytes());
                    element(t, CODEC_ID, b"A_AAC");
                    element(t, CODEC_PRIVATE, &AAC_LC_48K_STEREO_ASC);
                    uint(t, DEFAULT_DURATION, 1024 * 1_000_000_000 / 48_000);
                    master(t, AUDIO, |a| {
                        float(a, SAMPLING_FREQUENCY, 48_000.0);
                        uint(a, CHANNELS, 2);
                    });
                });
            }
        });
        self.write(&out)
    }

    /// Escribe el cluster en curso (si tiene algo).
    fn close_cluster(&mut self) -> std::io::Result<()> {
        let Some((ts, blocks)) = self.cluster.take() else { return Ok(()) };
        let mut body = Vec::with_capacity(blocks.len() + 16);
        uint(&mut body, TIMESTAMP, ts);
        body.extend_from_slice(&blocks);
        let mut out = Vec::with_capacity(body.len() + 12);
        element(&mut out, CLUSTER, &body);
        self.write(&out)?;
        // Que llegue al sistema: si la app se cierra, el cluster no se pierde.
        self.w.flush()
    }

    fn block(&mut self, track: u64, ts: u64, keyframe: bool, data: &[u8]) -> std::io::Result<()> {
        let starts_cluster = match &self.cluster {
            None => true,
            Some((start, _)) => {
                let since = ts as i64 - *start as i64;
                (track == VIDEO_TRACK && keyframe) || !(-32_768..=CLUSTER_MAX_MS as i64).contains(&since)
            }
        };
        if starts_cluster {
            self.close_cluster()?;
            if track == VIDEO_TRACK && keyframe {
                self.cues.push((ts, self.pos - self.segment_data));
            }
            self.cluster = Some((ts, Vec::with_capacity(1 << 16)));
        }
        let Some((start, blocks)) = self.cluster.as_mut() else { return Ok(()) };
        let mut body = Vec::with_capacity(data.len() + 4);
        put_size(&mut body, track);
        body.extend_from_slice(&((ts as i64 - *start as i64) as i16).to_be_bytes());
        body.push(if keyframe { 0x80 } else { 0x00 });
        body.extend_from_slice(data);
        element(blocks, SIMPLE_BLOCK, &body);
        Ok(())
    }
}

impl<W: Write + Seek + Send + Durable> Container for MkvWriter<W> {
    fn packet(&mut self, ts_ms: u32, pkt: &MediaPacket) -> std::io::Result<()> {
        let at = match pkt.kind {
            PacketKind::Video if pkt.header => {
                let config = pkt.data.get(5..).unwrap_or_default();
                if !self.started && !config.is_empty() {
                    self.video_config = config.to_vec();
                    self.hevc = video_header_len(pkt) == 8;
                } else if self.started && config != self.video_config.as_slice() {
                    // Matroska no cambia la configuración del códec a mitad.
                    log::warn!("Grabación MKV: el vídeo cambió de configuración; se mantiene la primera");
                }
                return Ok(());
            }
            PacketKind::Video => video_header_len(pkt),
            PacketKind::Audio if !pkt.header && usize::from(pkt.track) < self.audio_names.len() => 2,
            _ => return Ok(()),
        };
        let Some(data) = pkt.data.get(at..).filter(|d| !d.is_empty()) else { return Ok(()) };
        if !self.started {
            self.start()?;
        }
        let ts = u64::from(ts_ms);
        if pkt.kind == PacketKind::Video {
            // Matroska guarda el tiempo de presentación: decodificación + desfase.
            let cts = match pkt.data.get(at - 3..at) {
                Some(&[b0, b1, b2]) => i32::from_be_bytes([if b0 & 0x80 != 0 { 0xFF } else { 0 }, b0, b1, b2]),
                _ => 0,
            };
            let pts = (ts as i64 + i64::from(cts)).max(0) as u64;
            self.end_ms = self.end_ms.max(pts + 1000 / u64::from(self.info.fps.max(1)));
            self.block(VIDEO_TRACK, pts, pkt.keyframe, data)
        } else {
            self.end_ms = self.end_ms.max(ts + 1024 * 1000 / 48_000);
            self.block(VIDEO_TRACK + 1 + u64::from(pkt.track), ts, true, data)
        }
    }

    fn bytes_written(&self) -> u64 {
        self.pos + self.cluster.as_ref().map_or(0, |(_, b)| b.len() as u64)
    }

    fn finish(&mut self) -> std::io::Result<()> {
        if !self.started {
            // Nada grabado: un archivo con cabecera y pistas, que se abre igual.
            self.start()?;
        }
        self.close_cluster()?;
        let cues_at = self.pos - self.segment_data;
        if !self.cues.is_empty() {
            let mut out = Vec::new();
            let cues = std::mem::take(&mut self.cues);
            master(&mut out, CUES, |b| {
                for (time, cluster) in &cues {
                    master(b, CUE_POINT, |p| {
                        uint(p, CUE_TIME, *time);
                        master(p, CUE_TRACK_POSITIONS, |t| {
                            uint(t, CUE_TRACK, VIDEO_TRACK);
                            uint(t, CUE_CLUSTER_POSITION, *cluster);
                        });
                    });
                }
            });
            self.write(&out)?;
            self.cues = cues;
        }
        let end = self.pos;
        // El índice de elementos, en el hueco reservado al principio.
        let mut seek_head = Vec::new();
        let mut targets = vec![(INFO, self.info_at), (TRACKS, self.tracks_at)];
        if !self.cues.is_empty() {
            targets.push((CUES, cues_at));
        }
        master(&mut seek_head, SEEK_HEAD, |b| {
            for (id, at) in targets {
                master(b, SEEK, |s| {
                    let mut raw = Vec::new();
                    put_id(&mut raw, id);
                    element(s, SEEK_ID, &raw);
                    uint(s, SEEK_POSITION, at);
                });
            }
        });
        let room = SEEK_HEAD_ROOM - seek_head.len();
        void(&mut seek_head, room);
        self.w.seek(SeekFrom::Start(self.seek_head_at))?;
        self.w.write_all(&seek_head)?;
        self.w.seek(SeekFrom::Start(self.duration_at))?;
        self.w.write_all(&(self.end_ms as f64).to_be_bytes())?;
        self.w.seek(SeekFrom::Start(self.segment_size_at))?;
        let size = end - self.segment_data;
        let mut sized = (size | (1u64 << 56)).to_be_bytes();
        sized[0] = 0x01;
        self.w.write_all(&sized)?;
        self.w.seek(SeekFrom::Start(end))?;
        self.w.sync()
    }

    fn checkpoint_due(&self, since_last: std::time::Duration) -> bool {
        self.started && since_last >= SYNC_EVERY
    }

    fn checkpoint(&mut self) -> std::io::Result<()> {
        self.since_sync = std::time::Instant::now();
        self.w.sync()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::flv;

    /// Un elemento leído: id, posición de su cuerpo y su tamaño (`None` si es desconocido).
    #[derive(Debug)]
    struct El {
        id: u32,
        body: usize,
        size: Option<usize>,
    }

    fn read_vint(data: &[u8], at: usize, keep_marker: bool) -> (u64, usize) {
        let first = data[at];
        let len = first.leading_zeros() as usize + 1;
        let mut value = u64::from(if keep_marker { first } else { first & 0xFFu8.checked_shr(len as u32).unwrap_or(0) });
        for b in &data[at + 1..at + len] {
            value = (value << 8) | u64::from(*b);
        }
        (value, len)
    }

    fn read_el(data: &[u8], at: usize) -> El {
        let (id, id_len) = read_vint(data, at, true);
        let (size, size_len) = read_vint(data, at + id_len, false);
        let unknown = size == (1u64 << (7 * size_len)) - 1;
        El { id: id as u32, body: at + id_len + size_len, size: (!unknown).then_some(size as usize) }
    }

    /// Los hijos de un elemento (hasta `end`).
    fn children(data: &[u8], mut at: usize, end: usize) -> Vec<El> {
        let mut out = Vec::new();
        while at < end.min(data.len()) {
            let el = read_el(data, at);
            let size = el.size.unwrap_or(end.min(data.len()) - el.body);
            at = el.body + size;
            out.push(el);
        }
        out
    }

    fn find(els: &[El], id: u32) -> Vec<&El> {
        els.iter().filter(|e| e.id == id).collect()
    }

    fn info() -> StreamInfo {
        StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 1000, audio_kbps: 128, hevc: false }
    }

    fn record(mkv: &mut MkvWriter<std::io::Cursor<Vec<u8>>>, seconds: u32, audio_tracks: u8) {
        mkv.packet(0, &flv::video_sequence_header_track(&[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 0, 1, 0], false, 0)).unwrap();
        for i in 0..seconds * 30 {
            let ts = i * 1000 / 30;
            mkv.packet(ts, &flv::video_frame(&[0, 0, 0, 1, 9], i % 60 == 0, ts, 0, false)).unwrap();
            for track in 0..audio_tracks {
                let mut pkt = flv::audio_frame(&[track + 1; 9], ts);
                pkt.track = track;
                mkv.packet(ts, &pkt).unwrap();
            }
        }
    }

    #[test]
    fn a_finished_mkv_has_its_tracks_blocks_duration_and_index() {
        let names = ["Mezcla", "Micrófono"].map(String::from);
        let mut mkv = MkvWriter::new(std::io::Cursor::new(Vec::new()), &info(), &names);
        record(&mut mkv, 6, 2);
        mkv.finish().unwrap();
        let data = mkv.w.into_inner();

        let top = children(&data, 0, data.len());
        assert_eq!((top[0].id, top[1].id), (EBML, SEGMENT));
        let segment = &top[1];
        assert_eq!(segment.body + segment.size.expect("tamaño escrito al terminar"), data.len());
        let parts = children(&data, segment.body, data.len());
        let ids: Vec<u32> = parts.iter().map(|e| e.id).collect();
        assert_eq!(ids[..3], [SEEK_HEAD, VOID, INFO], "el índice de elementos va en el hueco reservado");
        assert_eq!(ids.last(), Some(&CUES));

        let tracks = find(&parts, TRACKS)[0];
        let entries = children(&data, tracks.body, tracks.body + tracks.size.unwrap());
        assert_eq!(entries.len(), 3, "vídeo y dos audios");
        let text = |entry: &El, id| {
            let els = children(&data, entry.body, entry.body + entry.size.unwrap());
            find(&els, id).first().map(|e| String::from_utf8_lossy(&data[e.body..e.body + e.size.unwrap()]).into_owned())
        };
        assert_eq!(text(&entries[0], CODEC_ID).as_deref(), Some("V_MPEG4/ISO/AVC"));
        assert_eq!(text(&entries[1], CODEC_ID).as_deref(), Some("A_AAC"));
        assert_eq!(text(&entries[2], NAME).as_deref(), Some("Micrófono"));

        let info = find(&parts, INFO)[0];
        let fields = children(&data, info.body, info.body + info.size.unwrap());
        let duration = find(&fields, DURATION)[0];
        let ms = f64::from_be_bytes(data[duration.body..duration.body + 8].try_into().unwrap());
        assert!((5_990.0..=6_040.0).contains(&ms), "6 s grabados: {ms}");

        let clusters = find(&parts, CLUSTER);
        assert_eq!(clusters.len(), 3, "uno por keyframe (cada 2 s)");
        let blocks: usize = clusters.iter().map(|c| find(&children(&data, c.body, c.body + c.size.unwrap()), SIMPLE_BLOCK).len()).sum();
        assert_eq!(blocks, 6 * 30 * 3, "cada imagen y cada trozo de audio de las dos pistas");
    }

    /// Si la app se cierra sin terminar, el segmento queda «desconocido» y lo
    /// que ya se escribió se lee hasta el final del archivo.
    #[test]
    fn an_unfinished_mkv_still_reads_up_to_its_last_cluster() {
        let mut mkv = MkvWriter::new(std::io::Cursor::new(Vec::new()), &info(), &["Mezcla".to_string()]);
        record(&mut mkv, 5, 1);
        let written = mkv.bytes_written();
        let data = mkv.w.into_inner();
        assert!(data.len() as u64 <= written);
        let top = children(&data, 0, data.len());
        assert_eq!(top[1].size, None, "tamaño desconocido hasta terminar");
        let parts = children(&data, top[1].body, data.len());
        let clusters = find(&parts, CLUSTER);
        assert_eq!(clusters.len(), 2, "los dos primeros grupos de 2 s ya están en el archivo");
        let last = clusters.last().unwrap();
        assert_eq!(last.body + last.size.unwrap(), data.len(), "acaba justo en un cluster entero");
    }

    #[test]
    fn sizes_use_the_fewest_bytes() {
        let mut out = Vec::new();
        put_size(&mut out, 5);
        put_size(&mut out, 200);
        put_size(&mut out, 126);
        put_size(&mut out, 127);
        assert_eq!(out, [0x85, 0x40, 0xC8, 0xFE, 0x40, 0x7F]);
        let mut v = Vec::new();
        void(&mut v, 40);
        assert_eq!((v.len(), v[0]), (40, 0xEC));
    }
}
