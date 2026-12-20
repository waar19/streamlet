//! Grabación local en MP4 nativo, con codificador dedicado de alta calidad
//! o reutilizando el flujo codificado del directo.

use super::flv::{AAC_LC_48K_STEREO_ASC, MediaPacket, PacketKind, StreamInfo};
use super::output::{Headers, OutputWorkers};
use crate::i18n::tr;
use anyhow::{Context, Result, bail};
use crossbeam_channel::{Sender, bounded};
use parking_lot::Mutex;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Huecos reservados para cabeceras y audio cuando el disco va lento: el vídeo
/// que no es keyframe se descarta antes de llenar del todo el canal.
const RECORD_QUEUE_CAPACITY: usize = 4096;
const RECORD_VIDEO_HEADROOM: usize = 32;
/// Además, como mucho esta memoria en espera: con un bitrate alto, 4096
/// paquetes podrían ser cerca de 1 GB si el disco se atasca.
const RECORD_QUEUE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Default)]
struct RecorderDelivery {
    /// Último cuadro que entró en la cola, en el reloj de la sesión.
    last_video_ms: Option<u32>,
    frame_ms: u32,
    audio_tracks: usize,
    pending_headers: std::collections::VecDeque<MediaPacket>,
    /// Se perdió vídeo con la cola llena (disco atascado): los frames que
    /// dependen de él se descartan hasta el siguiente keyframe.
    awaiting_keyframe: bool,
    last_keyframe_req: Option<std::time::Instant>,
}

impl RecorderDelivery {
    fn flush_headers(&mut self, tx: &Sender<MediaPacket>) -> std::result::Result<(), crossbeam_channel::TrySendError<MediaPacket>> {
        while let Some(header) = self.pending_headers.front() {
            tx.try_send(header.clone())?;
            self.pending_headers.pop_front();
        }
        Ok(())
    }
}

pub struct Recorder {
    tx: Sender<MediaPacket>,
    pub path: PathBuf,
    pub bytes: Arc<AtomicU64>,
    pub error: Arc<Mutex<Option<String>>>,
    pub dropped: AtomicU64,
    delivery: Arc<Mutex<RecorderDelivery>>,
    /// Bytes en la cola, aún sin escribir.
    queued: Arc<AtomicU64>,
    byte_cap: u64,
}

/// Tras desconectar el vídeo sólo se aceptan los bloques AAC completos
/// anteriores al corte. Cada pista puede llegar a ese punto en otro bloque.
pub(super) struct AudioTail {
    recorder: Recorder,
    end_ms: u32,
    finished: Vec<bool>,
    done: Sender<()>,
}

impl AudioTail {
    pub(super) fn push(&mut self, track: u8, pkt: &MediaPacket) {
        let Some(finished) = self.finished.get_mut(usize::from(track)) else { return };
        if *finished || pkt.header {
            return;
        }
        // Los PTS están truncados a ms. El intervalo de un AAC a 48 kHz
        // es de 21,33 ms. La resta con signo admite el reinicio de u32.
        let remaining_ms = self.end_ms.wrapping_sub(pkt.ts_ms) as i32;
        let samples = i64::from(remaining_ms) * i64::from(super::audio::SAMPLE_RATE) / 1000;
        let block = super::audio::BLOCK_FRAMES as i64;
        if samples >= block {
            self.recorder.push_audio(track, pkt);
        }
        if samples < 2 * block {
            // Otro bloque completo ya no cabe.
            *finished = true;
            if self.finished.iter().all(|&done| done) {
                let _ = self.done.try_send(());
            }
        }
    }
}

impl Recorder {
    pub(super) fn into_audio_tail(self) -> Option<(AudioTail, crossbeam_channel::Receiver<()>)> {
        let (end_ms, tracks) = {
            let d = self.delivery.lock();
            (d.last_video_ms?.wrapping_add(d.frame_ms), d.audio_tracks)
        };
        let (done, rx) = bounded(1);
        Some((AudioTail { recorder: self, end_ms, finished: vec![false; tracks], done }, rx))
    }

    pub fn start(
        dir: &str,
        info: StreamInfo,
        headers: Headers,
        request_keyframe: super::video_encoder::KeyframeRequester,
        workers: &OutputWorkers,
        audio_tracks: &[String],
        format: crate::config::RecordFormat,
    ) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| trf!("No se pudo crear la carpeta {dir}", "Could not create the folder {dir}"))?;
        let dir_path = Path::new(dir);
        check_free_space(dir_path)?;
        let path = unique_path(dir_path, format.extension());
        let file = File::create(&path).with_context(|| trf!("No se pudo crear {}", "Could not create {}", path.display()))?;
        let writer = BufWriter::with_capacity(1 << 20, file);
        let mut container: Box<dyn Container> = match format {
            crate::config::RecordFormat::Mkv => {
                let names: Vec<String> = if audio_tracks.is_empty() { vec!["SoundHandler".to_string()] } else { audio_tracks.to_vec() };
                Box::new(mkv::MkvWriter::new(writer, &info, &names))
            }
            crate::config::RecordFormat::Mp4 if audio_tracks.len() > 1 => {
                Box::new(Mp4Writer::with_audio_tracks(writer, &info, audio_tracks)?)
            }
            crate::config::RecordFormat::Mp4 => Box::new(Mp4Writer::new(writer, &info)?),
        };
        let (tx, rx) = bounded::<MediaPacket>(RECORD_QUEUE_CAPACITY);
        let bytes = Arc::new(AtomicU64::new(0));
        let error = Arc::new(Mutex::new(None));
        let delivery = Arc::new(Mutex::new(RecorderDelivery {
            frame_ms: (VIDEO_TIMESCALE / info.fps.max(1)).max(1),
            audio_tracks: audio_tracks.len().max(1),
            ..Default::default()
        }));
        let queued = Arc::new(AtomicU64::new(0));
        let (bytes2, error2, delivery2, queued2) = (bytes.clone(), error.clone(), delivery.clone(), queued.clone());
        let space_dir = PathBuf::from(dir);
        let worker = std::thread::Builder::new()
            .name("midulive-record".into())
            .spawn(move || {
                let mut state = Rebase::default();
                let mut next_space_check = std::time::Instant::now();
                let mut last_checkpoint = std::time::Instant::now();
                let mut run = || -> std::io::Result<()> {
                    for pkt in headers.video.iter().filter(|p| p.track == 0).chain(&headers.audio) {
                        state.feed(pkt, container.as_mut())?;
                    }
                    while let Ok(pkt) = rx.recv() {
                        if !pkt.header {
                            queued2.fetch_sub(pkt.data.len() as u64, Ordering::Relaxed);
                        }
                        state.feed(&pkt, container.as_mut())?;
                        bytes2.store(container.bytes_written(), Ordering::Relaxed);
                        let now = std::time::Instant::now();
                        if rx.len() <= RECORD_QUEUE_CAPACITY / 4 {
                            let ask = {
                                let mut d = delivery2.lock();
                                if d.awaiting_keyframe
                                    && d.last_keyframe_req.is_none_or(|t| {
                                        now.saturating_duration_since(t) >= std::time::Duration::from_secs(1)
                                    })
                                {
                                    d.last_keyframe_req = Some(now);
                                    true
                                } else {
                                    false
                                }
                            };
                            if ask {
                                // Con el codificador del directo, uno forzado lo pagarían los espectadores.
                                request_keyframe(Some(0), super::video_encoder::KeyframeNeed::Recovery);
                            }
                        }
                        if now >= next_space_check {
                            next_space_check = now + SPACE_CHECK_INTERVAL;
                            #[cfg(windows)]
                            let start = platform::video_encode::FrameTrace::mark();
                            check_free_space(&space_dir)?;
                            #[cfg(windows)]
                            platform::video_encode::FrameTrace::end(start, "space", "MP4");
                        }
                        if container.checkpoint_due(now.saturating_duration_since(last_checkpoint)) {
                            last_checkpoint = now;
                            #[cfg(windows)]
                            let start = platform::video_encode::FrameTrace::mark();
                            container.checkpoint()?;
                            #[cfg(windows)]
                            platform::video_encode::FrameTrace::end(start, "checkpoint", "MP4");
                        }
                    }
                    Ok(())
                };
                // Aunque falle la escritura, se intenta cerrar el MP4: sin el índice
                // final (moov) no se podría abrir nada de lo grabado.
                let result = run();
                let finished = container.finish();
                if let Err(e) = result.and(finished) {
                    log::error!("Grabación detenida: {e}");
                    *error2.lock() = Some(e.to_string());
                }
            })
            .context(tr("No se pudo iniciar el hilo de grabación", "Could not start the recording thread"))?;
        workers.track(worker);
        Ok(Self { tx, path, bytes, error, dropped: AtomicU64::new(0), delivery, queued, byte_cap: RECORD_QUEUE_BYTES })
    }

    /// El vídeo del lienzo. El audio llega aparte, de su propia mezcla (ver `push_audio`).
    pub fn push(&self, pkt: &MediaPacket) {
        if pkt.track != 0 || pkt.kind != PacketKind::Video {
            return;
        }
        self.deliver(pkt);
    }

    /// Audio de la pista `track` del MP4 (0 = la mezcla de la grabación).
    pub fn push_audio(&self, track: u8, pkt: &MediaPacket) {
        if pkt.kind != PacketKind::Audio {
            return;
        }
        let mut pkt = pkt.clone();
        pkt.track = track;
        self.deliver(&pkt);
    }

    fn deliver(&self, pkt: &MediaPacket) {
        let mut delivery = self.delivery.lock();
        if pkt.header {
            if delivery.flush_headers(&self.tx).is_err() || self.tx.try_send(pkt.clone()).is_err() {
                delivery.pending_headers.retain(|h| h.kind != pkt.kind || h.track != pkt.track);
                delivery.pending_headers.push_back(pkt.clone());
            }
            return;
        }
        let video_frame = pkt.kind == PacketKind::Video;
        if video_frame && !pkt.keyframe && delivery.awaiting_keyframe {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if delivery.flush_headers(&self.tx).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            if video_frame {
                delivery.awaiting_keyframe = true;
            }
            return;
        }
        let video_limit = self.tx.capacity().map_or(usize::MAX, |cap| {
            if cap > RECORD_VIDEO_HEADROOM * 2 { cap - RECORD_VIDEO_HEADROOM } else { cap }
        });
        let over_bytes = self.queued.load(Ordering::Relaxed) + pkt.data.len() as u64 > self.byte_cap;
        if video_frame && (over_bytes || (!pkt.keyframe && self.tx.len() >= video_limit)) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            delivery.awaiting_keyframe = true;
            return;
        }
        let size = pkt.data.len() as u64;
        // El consumidor puede extraer el paquete antes de que vuelva try_send.
        // Reservar primero y deshacer sólo si no se publicó.
        self.queued.fetch_add(size, Ordering::Relaxed);
        match self.tx.try_send(pkt.clone()) {
            Ok(()) if video_frame => {
                if pkt.keyframe {
                    delivery.awaiting_keyframe = false;
                    delivery.last_keyframe_req = None;
                }
                if pkt.keyframe || delivery.last_video_ms.is_some() {
                    delivery.last_video_ms = Some(pkt.ts_ms);
                }
            }
            Ok(()) => {}
            Err(_) => {
                self.queued.fetch_sub(size, Ordering::Relaxed);
                self.dropped.fetch_add(1, Ordering::Relaxed);
                if video_frame {
                    delivery.awaiting_keyframe = true;
                }
            }
        }
    }
}

/// Con menos espacio libre que esto se cierra la grabación (aún cabe su índice
/// y el sistema, y el directo, siguen funcionando con el disco sin llenar).
const MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const SPACE_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Para qué se mira el espacio: una grabación (que crece) o un clip de
/// tamaño conocido.
#[derive(Clone, Copy)]
enum ClipOrRecording {
    Recording,
    Clip(u64),
}

fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    let free = rustix::fs::statvfs(dir).ok().map(|s| s.f_bavail.saturating_mul(s.f_frsize));
    #[cfg(windows)]
    let free = platform::process::free_disk_space(dir);
    free
}

/// El aviso si no cabe. Sin saber el espacio libre no se bloquea nada.
fn space_problem(free: Option<u64>, what: ClipOrRecording) -> Option<String> {
    let free = free?;
    let gb = free as f64 / 1e9;
    match what {
        ClipOrRecording::Recording => (free < MIN_FREE_BYTES).then(|| {
            trf!(
                "Queda poco espacio en el disco ({gb:.1} GB): grabación cerrada",
                "Low disk space ({gb:.1} GB): recording closed"
            )
        }),
        // El clip y un margen de 64 MB para el sistema.
        ClipOrRecording::Clip(bytes) => (free < bytes + (64 << 20)).then(|| {
            trf!(
                "No hay espacio en el disco para el clip (quedan {gb:.1} GB)",
                "There's no disk space for the clip ({gb:.1} GB left)"
            )
        }),
    }
}

fn check_free_space(dir: &Path) -> std::io::Result<()> {
    match space_problem(free_space(dir), ClipOrRecording::Recording) {
        Some(problem) => Err(std::io::Error::other(problem)),
        None => Ok(()),
    }
}

/// Escribe un clip (ver `super::clip`) en `dir` con el nombre `file_name`
/// (` (2)`, ` (3)`… si ya existe). Bloquea mientras escribe: llamar fuera de
/// la interfaz y de los hilos de audio y vídeo.
pub fn write_clip(dir: &Path, file_name: &str, clip: &super::clip::Clip) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| trf!("No se pudo crear la carpeta {}", "Could not create the folder {}", dir.display()))?;
    let size = clip.video.iter().chain(&clip.audio).map(|p| p.data.len() as u64).sum();
    if let Some(problem) = space_problem(free_space(dir), ClipOrRecording::Clip(size)) {
        bail!("{problem}");
    }
    // `create_new`: dos clips guardados a la vez nunca se pisan.
    let (path, file) = (1..)
        .map(|n| unique_named_path(dir, file_name, n))
        .find_map(|path| match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
            result => Some((path, result)),
        })
        .expect("siempre hay un nombre libre");
    let file = file.with_context(|| trf!("No se pudo crear {}", "Could not create {}", path.display()))?;
    let mut container = Mp4Writer::new(BufWriter::with_capacity(1 << 20, file), &clip.info)?;
    let mut state = Rebase::default();
    let mut write = || -> std::io::Result<()> {
        for pkt in &clip.headers.video {
            state.feed(pkt, &mut container)?;
        }
        // Vídeo y audio en orden de tiempo; a igual tiempo, primero el vídeo.
        let (mut video, mut audio) = (clip.video.iter().peekable(), clip.audio.iter().peekable());
        loop {
            let pkt = match (video.peek(), audio.peek()) {
                (Some(v), Some(a)) if a.ts_ms < v.ts_ms => audio.next(),
                (Some(_), _) => video.next(),
                (None, Some(_)) => audio.next(),
                (None, None) => break,
            };
            if let Some(pkt) = pkt {
                state.feed(pkt, &mut container)?;
            }
        }
        Ok(())
    };
    let result = write();
    let finished = container.finish();
    if let Err(e) = result.and(finished) {
        let _ = std::fs::remove_file(&path);
        return Err(anyhow::Error::from(e).context(trf!("No se pudo guardar {}", "Could not save {}", path.display())));
    }
    Ok(path)
}

/// Candidato `n` para `dir/name`: el propio nombre y luego `«name sin extensión» (2).ext`, `(3)`…
fn unique_named_path(dir: &Path, name: &str, n: u32) -> PathBuf {
    if n <= 1 {
        return dir.join(name);
    }
    let (stem, ext) = name.rsplit_once('.').map_or((name, ""), |(s, e)| (s, e));
    dir.join(if ext.is_empty() { format!("{stem} ({n})") } else { format!("{stem} ({n}).{ext}") })
}

fn unique_path(dir: &Path, ext: &str) -> PathBuf {
    let stamp = local_timestamp();
    let mut path = dir.join(format!("{APP_NAME} {stamp}.{ext}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{APP_NAME} {stamp} ({n}).{ext}"));
        n += 1;
    }
    path
}

fn local_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H-%M-%S").to_string()
}

/// Espera al primer keyframe y rebasa los timestamps a cero.
#[derive(Default)]
struct Rebase {
    base_ms: Option<u32>,
}

impl Rebase {
    fn feed(&mut self, pkt: &MediaPacket, out: &mut dyn Container) -> std::io::Result<()> {
        let ts = match pkt.kind {
            PacketKind::Video if pkt.header => 0,
            PacketKind::Video => {
                if pkt.data.len() <= video_header_len(pkt) {
                    return Ok(());
                }
                let base = match self.base_ms {
                    Some(base) => base,
                    None if pkt.keyframe => *self.base_ms.insert(pkt.ts_ms),
                    None => return Ok(()),
                };
                pkt.ts_ms.wrapping_sub(base)
            }
            PacketKind::Audio if !pkt.header && pkt.data.len() > 2 => {
                let Some(base) = self.base_ms else { return Ok(()) };
                let delta = pkt.ts_ms.wrapping_sub(base);
                if (delta as i32) < 0 {
                    return Ok(());
                }
                delta
            }
            _ => return Ok(()),
        };
        out.packet(ts, pkt)
    }
}

fn video_header_len(pkt: &MediaPacket) -> usize {
    if pkt.data.first().is_some_and(|b| b & 0x80 != 0) { 8 } else { 5 }
}

trait Container: Send {
    fn packet(&mut self, ts_ms: u32, pkt: &MediaPacket) -> std::io::Result<()>;
    fn bytes_written(&self) -> u64;
    fn finish(&mut self) -> std::io::Result<()>;
    /// ¿Toca dejar el archivo legible (ver `Mp4Writer::checkpoint`)?
    fn checkpoint_due(&self, _since_last: std::time::Duration) -> bool {
        false
    }
    fn checkpoint(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Salida que se puede asegurar en disco (en los tests, en memoria).
trait Durable: Write {
    fn sync(&mut self) -> std::io::Result<()>;
    /// Recorta (o alarga) la salida a `len` bytes.
    fn set_len(&mut self, len: u64) -> std::io::Result<()>;
}

impl Durable for BufWriter<File> {
    fn sync(&mut self) -> std::io::Result<()> {
        self.flush()?;
        match self.get_ref().sync_data() {
            Ok(()) => Ok(()),
            // Sistemas de archivos de red o externos que no admiten fsync (EINVAL=22, ENOTSUP=45, EOPNOTSUPP=102).
            Err(e) if matches!(e.raw_os_error(), Some(22 | 45 | 102)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn set_len(&mut self, len: u64) -> std::io::Result<()> {
        self.flush()?;
        self.get_ref().set_len(len)
    }
}

impl Durable for std::io::Cursor<Vec<u8>> {
    fn sync(&mut self) -> std::io::Result<()> {
        Ok(())
    }

    fn set_len(&mut self, len: u64) -> std::io::Result<()> {
        self.get_mut().resize(len as usize, 0);
        Ok(())
    }
}

/// Puntos de control: cada cierto tiempo se cierra el bloque de datos y se
/// escribe detrás un índice (moov) válido. Si la app se cierra de golpe (o se
/// va la luz), el archivo se abre con todo lo grabado hasta el último.
const CHECKPOINT_MIN: std::time::Duration = std::time::Duration::from_secs(30);
const CHECKPOINT_MAX: std::time::Duration = std::time::Duration::from_secs(300);
/// Cada índice intermedio se queda en el archivo (como `free`): no puede
/// ocupar más de 1/50 (2 %) de lo grabado desde el anterior.
const CHECKPOINT_RATIO: u64 = 50;
/// Un índice de hasta este tamaño (unos minutos de grabación) se repite cada
/// `CHECKPOINT_MIN` aunque se haya grabado poco (escena quieta).
const CHECKPOINT_SMALL: u64 = 256 * 1024;

// ---------- MP4 ----------

mod index;
mod mkv;
use index::{Boxes, Runs, Table};
use crate::APP_NAME;

#[derive(Default)]
struct TrackIndex {
    sizes: Table,
    offsets: Table,
    count: u32,
    timing: Runs,
}

impl TrackIndex {
    fn sample(&mut self, offset: u64, size: u32) -> std::io::Result<()> {
        self.sizes.append(&size.to_be_bytes())?;
        self.offsets.append(&offset.to_be_bytes())?;
        self.count += 1;
        Ok(())
    }

    /// `switches`: muestra (desde 0) en la que empieza cada descripción a
    /// partir de la segunda (ver `MovieIndex::later_configs`).
    fn write<'a>(&'a self, b: &mut Boxes<'a>, switches: &[u32]) {
        sample_to_chunk(b, switches);
        full_box(b, b"stsz", 0, 0, |b| {
            put32(b, 0);
            put32(b, self.count);
            b.table(&self.sizes);
        });
        full_box(b, b"co64", 0, 0, |b| {
            put32(b, self.count);
            b.table(&self.offsets);
        });
    }
}

struct Mp4Writer<W: Write + Seek> {
    w: W,
    pos: u64,
    mdat_start: u64,
    mdat_open: bool,
    index: MovieIndex,
    /// Posición y tamaño del último índice intermedio.
    checkpoint: Option<(u64, u64)>,
    /// Falló la escritura de las tablas (su archivo temporal está en el disco
    /// del sistema, no en el de la grabación): pueden haber quedado a medias y
    /// un índice construido con ellas no se podría abrir. Vale el último intermedio.
    index_broken: bool,
}

struct MovieIndex {
    #[cfg(windows)]
    cadence: platform::video_encode::Cadence,
    width: u32,
    height: u32,
    fps: u32,
    audio_bitrate: u32,
    hevc: bool,
    video_config: Vec<u8>,
    /// Configuraciones del códec que llegaron con la grabación en marcha (al
    /// recrearse la sesión de VideoToolbox puede cambiar su SPS/PPS) y la
    /// muestra desde la que valen. Cada una es otra descripción en `stsd`: sin
    /// ellas, lo grabado después se decodificaría con la anterior.
    later_configs: Vec<(u32, Vec<u8>)>,
    video: TrackIndex,
    /// La 0 es la mezcla; las demás, un canal cada una (ver `Recorder::push_audio`).
    audio: Vec<AudioTrack>,
    video_previous: Option<u32>,
    video_duration: u64,
    cts: Runs,
    has_cts: bool,
    keyframes: Table,
    keyframe_count: u32,
}

struct AudioTrack {
    index: TrackIndex,
    first: Option<u64>,
    last: u64,
    /// Va en su `hdlr`: los editores lo muestran como nombre de la pista.
    name: String,
}

impl AudioTrack {
    /// Inicio (ms), duración (muestras) y duración (ms).
    fn span(&self) -> (u32, u64, u64) {
        let first = self.first.unwrap_or(0);
        let duration = self.first.map_or(0, |first| self.last + 1024 - first);
        let duration_ms = (duration * 1000).div_ceil(u64::from(AUDIO_TIMESCALE));
        ((first * 1000 / u64::from(AUDIO_TIMESCALE)) as u32, duration, duration_ms)
    }
}

const VIDEO_TIMESCALE: u32 = 1000;
const AUDIO_TIMESCALE: u32 = 48_000;
const MOVIE_TIMESCALE: u32 = 1000;

impl<W: Write + Seek> Mp4Writer<W> {
    /// Con una sola pista de audio, como siempre.
    fn new(w: W, info: &StreamInfo) -> std::io::Result<Self> {
        Self::with_audio_tracks(w, info, &["SoundHandler".to_string()])
    }

    /// Una pista de audio por nombre; la primera es la que suena.
    fn with_audio_tracks(mut w: W, info: &StreamInfo, audio_names: &[String]) -> std::io::Result<Self> {
        let mut head = Boxes::default();
        mp4_box(&mut head, b"ftyp", |b| {
            b.bytes.extend_from_slice(b"isom");
            b.bytes.extend_from_slice(&0x200u32.to_be_bytes());
            b.bytes.extend_from_slice(b"isomiso2mp41");
        });
        let mdat_start = head.len();
        head.bytes.extend_from_slice(&OPEN_MDAT);
        head.write_to(&mut w)?;
        Ok(Self {
            w,
            checkpoint: None,
            index_broken: false,
            pos: head.len(),
            mdat_start,
            mdat_open: true,
            index: MovieIndex {
                #[cfg(windows)]
                cadence: Default::default(),
                width: info.width,
                height: info.height,
                fps: info.fps.max(1),
                audio_bitrate: info.audio_kbps * 1000,
                hevc: info.hevc,
                video_config: Vec::new(),
                later_configs: Vec::new(),
                video: TrackIndex::default(),
                audio: audio_names
                    .iter()
                    .map(|name| AudioTrack { index: TrackIndex::default(), first: None, last: 0, name: name.clone() })
                    .collect(),
                video_previous: None,
                video_duration: 0,
                cts: Runs::default(),
                has_cts: false,
                keyframes: Table::default(),
                keyframe_count: 0,
            },
        })
    }
}

/// Cabecera de un mdat abierto: tamaño 0 («hasta el final del archivo»,
/// válido para la última caja) y 8 bytes de relleno donde irá el tamaño de
/// 64 bits al cerrarlo (ver `Mp4Writer::close_mdat`).
const OPEN_MDAT: [u8; 16] = [0, 0, 0, 0, b'm', b'd', b'a', b't', 0, 0, 0, 0, 0, 0, 0, 0];

impl<W: Write + Seek + Durable> Mp4Writer<W> {
    /// Pone su tamaño real al mdat abierto.
    fn close_mdat(&mut self) -> std::io::Result<()> {
        if !self.mdat_open {
            return Ok(());
        }
        let size = self.pos - self.mdat_start;
        let mut header = [0u8; 16];
        header[..4].copy_from_slice(&1u32.to_be_bytes());
        header[4..8].copy_from_slice(b"mdat");
        header[8..].copy_from_slice(&size.to_be_bytes());
        self.w.seek(SeekFrom::Start(self.mdat_start))?;
        self.w.write_all(&header)?;
        self.w.seek(SeekFrom::Start(self.pos))?;
        self.mdat_open = false;
        Ok(())
    }

    fn ensure_mdat_open(&mut self) -> std::io::Result<()> {
        if self.mdat_open {
            return Ok(());
        }
        let next_mdat = self.pos;
        if let Err(e) = self.w.write_all(&OPEN_MDAT) {
            let _ = self.w.set_len(next_mdat);
            let _ = self.w.seek(SeekFrom::Start(next_mdat));
            return Err(e);
        }
        self.mdat_start = next_mdat;
        self.pos = next_mdat + OPEN_MDAT.len() as u64;
        self.mdat_open = true;
        Ok(())
    }

    /// El índice intermedio anterior pasa a ser relleno (`free`): sólo vale el último.
    fn retire_checkpoint(&mut self) -> std::io::Result<()> {
        if let Some((at, _)) = self.checkpoint.take() {
            self.w.seek(SeekFrom::Start(at + 4))?;
            self.w.write_all(b"free")?;
            self.w.seek(SeekFrom::Start(self.pos))?;
        }
        Ok(())
    }

    /// Deja el archivo legible tal como está: cierra el mdat, escribe detrás
    /// un índice con todo lo grabado, lo asegura en disco, retira el anterior
    /// y abre otro mdat. En cualquier punto de un cierre brusco queda al menos
    /// un índice válido (el nuevo o, si no llegó a disco, el anterior).
    fn write_checkpoint(&mut self) -> std::io::Result<()> {
        if self.index.video_config.is_empty() || self.index.video.count == 0 {
            return Ok(());
        }
        self.close_mdat()?;
        let at = self.pos;
        let moov = self.index.build_moov_at(true);
        let len = moov.len();
        if let Err(e) = moov.write_to(&mut self.w).and_then(|()| self.w.sync()) {
            let _ = self.w.set_len(at);
            let _ = self.w.seek(SeekFrom::Start(at));
            return Err(e);
        }
        self.pos = at + len;
        self.retire_checkpoint()?;
        self.checkpoint = Some((at, len));
        self.ensure_mdat_open()
    }
}

impl MovieIndex {
    // Completa la duración de la última muestra de cada pista una sola vez.
    fn finish_timing(&mut self) -> std::io::Result<()> {
        #[cfg(windows)]
        self.cadence.report("MP4");
        if self.video.count != 0 {
            let last = (VIDEO_TIMESCALE / self.fps).max(1);
            self.video.timing.push(last)?;
            self.video_duration += u64::from(last);
        }
        for track in self.audio.iter_mut().filter(|t| t.index.count != 0) {
            track.index.timing.push(1024)?;
        }
        Ok(())
    }

    fn build_moov(&self) -> Boxes<'_> {
        self.build_moov_at(false)
    }

    /// `pending`: índice intermedio, sin `finish_timing` (se cuenta la duración
    /// de la última muestra de cada pista sin añadirla).
    fn build_moov_at(&self, pending: bool) -> Boxes<'_> {
        let video_extra = (pending && self.video.count != 0).then(|| (VIDEO_TIMESCALE / self.fps.max(1)).max(1));
        let video_duration = self.video_duration + u64::from(video_extra.unwrap_or(0));
        let audio_end = self.audio.iter().map(|t| {
            let (start, _, duration_ms) = t.span();
            u64::from(start) + duration_ms
        });
        let movie_duration = audio_end.fold(video_duration, u64::max);
        let several = self.audio.len() > 1;
        let mut moov = Boxes::default();
        mp4_box(&mut moov, b"moov", |b| {
            full_box(b, b"mvhd", 0, 0, |b| {
                put32(b, 0);
                put32(b, 0);
                put32(b, MOVIE_TIMESCALE);
                put32(b, movie_duration as u32);
                put32(b, 0x0001_0000);
                put16(b, 0x0100);
                b.bytes.extend_from_slice(&[0; 10]);
                put_matrix(b);
                b.bytes.extend_from_slice(&[0; 24]);
                put32(b, 2 + self.audio.len() as u32);
            });
            // --- pista de vídeo ---
            mp4_box(b, b"trak", |b| {
                tkhd(b, 1, video_duration as u32, false, self.width, self.height, 0x7, 0);
                mp4_box(b, b"mdia", |b| {
                    mdhd(b, VIDEO_TIMESCALE, video_duration);
                    hdlr(b, b"vide", "VideoHandler");
                    mp4_box(b, b"minf", |b| {
                        full_box(b, b"vmhd", 0, 1, |b| b.bytes.extend_from_slice(&[0; 8]));
                        dinf(b);
                        mp4_box(b, b"stbl", |b| {
                            full_box(b, b"stsd", 0, 0, |b| {
                                let configs = std::iter::once(&self.video_config).chain(self.later_configs.iter().map(|(_, c)| c));
                                put32(b, 1 + self.later_configs.len() as u32);
                                let (entry, config_box) =
                                    if self.hevc { (b"hvc1", b"hvcC") } else { (b"avc1", b"avcC") };
                                for config in configs {
                                mp4_box(b, entry, |b| {
                                    b.bytes.extend_from_slice(&[0; 6]);
                                    put16(b, 1);
                                    b.bytes.extend_from_slice(&[0; 16]);
                                    put16(b, self.width as u16);
                                    put16(b, self.height as u16);
                                    put32(b, 0x0048_0000);
                                    put32(b, 0x0048_0000);
                                    put32(b, 0);
                                    put16(b, 1);
                                    b.bytes.extend_from_slice(&[0; 32]);
                                    put16(b, 0x0018);
                                    put16(b, 0xFFFF);
                                    mp4_box(b, config_box, |b| b.bytes.extend_from_slice(config));
                                    mp4_box(b, b"colr", |b| {
                                        b.bytes.extend_from_slice(b"nclx");
                                        put16(b, 1); // BT.709 primaries
                                        put16(b, 13); // sRGB transfer (IEC 61966-2-1)
                                        put16(b, 1); // BT.709 matrix
                                        b.bytes.push(0); // video range
                                    });
                                });
                                }
                            });
                            full_box(b, b"stts", 0, 0, |b| self.video.timing.write_with(b, video_extra));
                            if self.has_cts {
                                full_box(b, b"ctts", 1, 0, |b| self.cts.write(b));
                            }
                            full_box(b, b"stss", 0, 0, |b| {
                                put32(b, self.keyframe_count);
                                b.table(&self.keyframes);
                            });
                            let switches: Vec<u32> = self.later_configs.iter().map(|(at, _)| *at).collect();
                            self.video.write(b, &switches);
                        });
                    });
                });
            });
            // --- pistas de audio ---
            for (i, track) in self.audio.iter().enumerate().filter(|(_, t)| t.first.is_some()) {
                let (audio_start, audio_duration, audio_duration_ms) = track.span();
                let audio_end = u64::from(audio_start) + audio_duration_ms;
                let audio_extra = (pending && track.index.count != 0).then_some(1024);
                // Con varias, son alternativas: los reproductores suenan sólo la
                // primera y los editores las abren todas.
                let (flags, group) = match (several, i) {
                    (false, _) => (0x7, 0),
                    (true, 0) => (0x7, 1),
                    (true, _) => (0x2, 1),
                };
                mp4_box(b, b"trak", |b| {
                    tkhd(b, 2 + i as u32, audio_end as u32, true, 0, 0, flags, group);
                    if audio_start != 0 {
                        // El primer AAC puede empezar después del primer fotograma.
                        mp4_box(b, b"edts", |b| full_box(b, b"elst", 0, 0, |b| {
                            put32(b, 2);
                            for (duration, media_time) in [(audio_start, u32::MAX), (audio_duration_ms as u32, 0)] {
                                put32(b, duration);
                                put32(b, media_time);
                                put32(b, 0x0001_0000);
                            }
                        }));
                    }
                    mp4_box(b, b"mdia", |b| {
                        mdhd(b, AUDIO_TIMESCALE, audio_duration);
                        hdlr(b, b"soun", &track.name);
                        mp4_box(b, b"minf", |b| {
                            full_box(b, b"smhd", 0, 0, |b| put32(b, 0));
                            dinf(b);
                            mp4_box(b, b"stbl", |b| {
                                full_box(b, b"stsd", 0, 0, |b| {
                                    put32(b, 1);
                                    mp4_box(b, b"mp4a", |b| {
                                        b.bytes.extend_from_slice(&[0; 6]);
                                        put16(b, 1);
                                        b.bytes.extend_from_slice(&[0; 8]);
                                        put16(b, 2);
                                        put16(b, 16);
                                        put32(b, 0);
                                        put32(b, AUDIO_TIMESCALE << 16);
                                        full_box(b, b"esds", 0, 0, |b| {
                                            // ES_Descriptor
                                            b.bytes.extend_from_slice(&[0x03, 25, 0x00, 0x02, 0x00]);
                                            // DecoderConfigDescriptor: AAC, AudioStream
                                            b.bytes.extend_from_slice(&[0x04, 17, 0x40, 0x15, 0, 0, 0]);
                                            put32(b, self.audio_bitrate);
                                            put32(b, self.audio_bitrate);
                                            b.bytes.extend_from_slice(&[0x05, 2]);
                                            b.bytes.extend_from_slice(&AAC_LC_48K_STEREO_ASC);
                                            // SLConfigDescriptor
                                            b.bytes.extend_from_slice(&[0x06, 1, 0x02]);
                                        });
                                    });
                                });
                                full_box(b, b"stts", 0, 0, |b| {
                                    track.index.timing.write_with(b, audio_extra);
                                });
                                track.index.write(b, &[]);
                            });
                        });
                    });
                });
            }
        });
        moov
    }
}

impl<W: Write + Seek + Send + Durable> Container for Mp4Writer<W> {
    fn packet(&mut self, ts_ms: u32, pkt: &MediaPacket) -> std::io::Result<()> {
        let at = match pkt.kind {
            PacketKind::Video if pkt.header => {
                self.index.video_header(pkt);
                return Ok(());
            }
            PacketKind::Audio if pkt.header => return Ok(()),
            PacketKind::Audio if usize::from(pkt.track) >= self.index.audio.len() => return Ok(()),
            PacketKind::Video => video_header_len(pkt),
            PacketKind::Audio => 2,
            PacketKind::Script => return Ok(()),
        };
        let Some(data) = pkt.data.get(at..) else {
            return Ok(());
        };
        let size = u32::try_from(data.len()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                tr("Muestra demasiado grande para la tabla stsz", "Sample too large for the stsz table"),
            )
        })?;
        self.ensure_mdat_open()?;
        let offset = self.pos;
        self.w.write_all(data)?;
        self.pos += u64::from(size);
        if let Err(e) = self.index.add(ts_ms, pkt, at, offset, size) {
            self.index_broken = true;
            return Err(e);
        }
        Ok(())
    }

    fn bytes_written(&self) -> u64 {
        self.pos
    }

    fn finish(&mut self) -> std::io::Result<()> {
        self.close_mdat()?;
        // Un fallo a mitad de escribir datos puede dejar bytes detrás de `pos`:
        // el archivo sigue donde termina lo que sí está en el índice.
        self.w.set_len(self.pos)?;
        if self.index_broken || self.checkpoint.is_some_and(|(at, len)| at + len == self.pos) {
            // Sin índice final fiable (o si el último intermedio ya cierra el archivo
            // tras fallar la apertura del siguiente mdat) se conserva el último intermedio.
            return self.w.sync();
        }
        let written = self.index.finish_timing().and_then(|()| self.index.build_moov().write_to(&mut self.w));
        if let Err(e) = written {
            // Un índice a medias tras el intermedio lo taparía: fuera.
            let _ = self.w.set_len(self.pos);
            let _ = self.w.sync();
            return Err(e);
        }
        self.w.sync()?;
        self.retire_checkpoint()?;
        self.w.flush()
    }

    fn checkpoint_due(&self, since_last: std::time::Duration) -> bool {
        if !self.mdat_open {
            return false;
        }
        let written = self.pos.saturating_sub(self.mdat_start);
        if written == 0 {
            return false;
        }
        let last = self.checkpoint.map_or(0, |(_, len)| len);
        let worth_it = last <= CHECKPOINT_SMALL || written >= last.saturating_mul(CHECKPOINT_RATIO);
        since_last >= CHECKPOINT_MAX || (since_last >= CHECKPOINT_MIN && worth_it)
    }

    fn checkpoint(&mut self) -> std::io::Result<()> {
        if self.index_broken {
            return Ok(());
        }
        self.write_checkpoint()
    }
}

/// Descripciones de vídeo como mucho (una por recreación de la sesión).
const MAX_VIDEO_CONFIGS: usize = 64;

impl MovieIndex {
    /// Cabecera del códec: la primera, o una distinta con la grabación en marcha.
    fn video_header(&mut self, pkt: &MediaPacket) {
        let config = pkt.data.get(5..).unwrap_or_default();
        let hevc = video_header_len(pkt) == 8;
        if self.video_config.is_empty() {
            self.video_config.extend_from_slice(config);
            self.hevc = hevc;
            return;
        }
        let current = self.later_configs.last().map_or(&self.video_config, |(_, c)| c);
        if config.is_empty() || hevc != self.hevc || current.as_slice() == config {
            return;
        }
        let at = self.video.count;
        if at == 0 {
            // Aún no hay muestras: vale la nueva desde el principio.
            self.video_config = config.to_vec();
        } else if self.later_configs.last().is_some_and(|(from, _)| *from == at) {
            self.later_configs.last_mut().unwrap().1 = config.to_vec();
        } else if self.later_configs.len() + 1 < MAX_VIDEO_CONFIGS {
            log::info!("Grabación: cambia la configuración del vídeo en la muestra {at}");
            self.later_configs.push((at, config.to_vec()));
        }
    }

    /// Añade a las tablas la muestra de `size` bytes que empieza en `offset`.
    fn add(&mut self, ts_ms: u32, pkt: &MediaPacket, at: usize, offset: u64, size: u32) -> std::io::Result<()> {
        let index = self;
        if pkt.kind == PacketKind::Video {
            let cts_ms = if at >= 3 {
                let b0 = pkt.data[at - 3];
                let sign = if b0 & 0x80 != 0 { 0xFF } else { 0x00 };
                i32::from_be_bytes([sign, b0, pkt.data[at - 2], pkt.data[at - 1]]) as u32
            } else {
                0
            };
            index.has_cts |= cts_ms != 0;
            index.cts.push(cts_ms)?;
            if let Some(previous) = index.video_previous.replace(ts_ms) {
                let duration = ts_ms.saturating_sub(previous).max(1);
                index.video.timing.push(duration)?;
                index.video_duration += u64::from(duration);
            }
            index.video.sample(offset, size)?;
            #[cfg(windows)]
            index.cadence.observe("MP4", u64::from(ts_ms), pkt.keyframe);
            if pkt.keyframe {
                index.keyframes.append(&index.video.count.to_be_bytes())?;
                index.keyframe_count += 1;
            }
        } else {
            let Some(track) = index.audio.get_mut(usize::from(pkt.track)) else { return Ok(()) };
            let wire_dts = u64::from(ts_ms) * u64::from(AUDIO_TIMESCALE) / 1000;
            if track.first.is_some() {
                let expected = track.last + 1024;
                // El redondeo de RTMP llega a 1 ms. Sólo un hueco real cambia
                // la duración AAC nominal de 1024 muestras.
                let next = if wire_dts > expected + u64::from(AUDIO_TIMESCALE / 1000) { wire_dts } else { expected };
                track.index.timing.push(u32::try_from(next - track.last)
                    .map_err(|_| std::io::Error::other(tr("Hueco de audio fuera de rango", "Audio gap out of range")))?)?;
                track.last = next;
            } else {
                track.first = Some(wire_dts);
                track.last = wire_dts;
            }
            track.index.sample(offset, size)?;
        }
        Ok(())
    }
}

fn put16(b: &mut Boxes<'_>, v: u16) {
    b.bytes.extend_from_slice(&v.to_be_bytes());
}

fn put32(b: &mut Boxes<'_>, v: u32) {
    b.bytes.extend_from_slice(&v.to_be_bytes());
}

fn put_matrix(b: &mut Boxes<'_>) {
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        put32(b, v);
    }
}

fn mp4_box<'a>(out: &mut Boxes<'a>, kind: &[u8; 4], body: impl FnOnce(&mut Boxes<'a>)) {
    let start = out.len();
    let header = out.bytes.len();
    out.bytes.extend_from_slice(&[0; 4]);
    out.bytes.extend_from_slice(kind);
    body(out);
    let size = (out.len() - start) as u32;
    out.bytes[header..header + 4].copy_from_slice(&size.to_be_bytes());
}

fn full_box<'a>(out: &mut Boxes<'a>, kind: &[u8; 4], version: u8, flags: u32, body: impl FnOnce(&mut Boxes<'a>)) {
    mp4_box(out, kind, |b| {
        put32(b, ((version as u32) << 24) | (flags & 0xFF_FFFF));
        body(b);
    });
}

#[allow(clippy::too_many_arguments)]
fn tkhd(b: &mut Boxes<'_>, track_id: u32, duration: u32, audio: bool, width: u32, height: u32, flags: u32, alternate_group: u16) {
    full_box(b, b"tkhd", 0, flags, |b| {
        put32(b, 0);
        put32(b, 0);
        put32(b, track_id);
        put32(b, 0);
        put32(b, duration);
        b.bytes.extend_from_slice(&[0; 8]);
        put16(b, 0);
        put16(b, alternate_group);
        put16(b, if audio { 0x0100 } else { 0 });
        put16(b, 0);
        put_matrix(b);
        put32(b, width << 16);
        put32(b, height << 16);
    });
}

fn mdhd(b: &mut Boxes<'_>, timescale: u32, duration: u64) {
    // A 48 kHz la duración supera los 32 bits tras 24 h 51 min de grabación.
    let wide = duration > u64::from(u32::MAX);
    full_box(b, b"mdhd", u8::from(wide), 0, |b| {
        b.bytes.extend_from_slice(if wide { &[0; 16][..] } else { &[0; 8][..] });
        put32(b, timescale);
        if wide {
            b.bytes.extend_from_slice(&duration.to_be_bytes());
        } else {
            put32(b, duration as u32);
        }
        put16(b, 0x55C4); // 'und'
        put16(b, 0);
    });
}

fn hdlr(b: &mut Boxes<'_>, kind: &[u8; 4], name: &str) {
    full_box(b, b"hdlr", 0, 0, |b| {
        put32(b, 0);
        b.bytes.extend_from_slice(kind);
        b.bytes.extend_from_slice(&[0; 12]);
        b.bytes.extend_from_slice(name.as_bytes());
        b.bytes.push(0);
    });
}

fn dinf(b: &mut Boxes<'_>) {
    mp4_box(b, b"dinf", |b| {
        full_box(b, b"dref", 0, 0, |b| {
            put32(b, 1);
            full_box(b, b"url ", 0, 1, |_| {});
        });
    });
}

/// Una muestra por chunk (el chunk n es la muestra n). Con `switches`, la
/// descripción de muestra cambia en cada uno (la segunda, la tercera…).
fn sample_to_chunk(b: &mut Boxes<'_>, switches: &[u32]) {
    full_box(b, b"stsc", 0, 0, |b| {
        put32(b, 1 + switches.len() as u32);
        let entries = std::iter::once((0, 1)).chain(switches.iter().zip(2u32..).map(|(at, desc)| (*at, desc)));
        for (first_sample, description) in entries {
            put32(b, first_sample + 1);
            put32(b, 1);
            put32(b, description);
        }
    });
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_clip_needs_only_its_own_size_in_free_space() {
        let mb = 1u64 << 20;
        assert_eq!(space_problem(Some(500 * mb), ClipOrRecording::Clip(45 * mb)), None, "45 MB caben en 500 MB");
        let e = space_problem(Some(100 * mb), ClipOrRecording::Clip(45 * mb)).unwrap();
        assert!(e.contains("clip") && !e.contains("grabación"), "{e}");
        let e = space_problem(Some(500 * mb), ClipOrRecording::Recording).unwrap();
        assert!(e.contains("grabación"), "una grabación sigue pidiendo 2 GB: {e}");
        assert_eq!(space_problem(None, ClipOrRecording::Recording), None, "sin saberlo, no se bloquea");
    }
    use super::*;
    use crate::engine::flv;

    #[test]
    fn video_timing_preserves_short_and_long_gaps() {
        let info = StreamInfo { width: 320, height: 180, fps: 60, video_kbps: 1000, audio_kbps: 128, hevc: false };
        let mut mp4 = Mp4Writer::new(std::io::Cursor::new(Vec::new()), &info).unwrap();
        for ts in [5, 21, 38, 293, 549, 549, 500, u32::MAX] {
            mp4.packet(ts, &flv::video_frame(&[1], true, ts, 0, false)).unwrap();
        }
        mp4.index.finish_timing().unwrap();
        let mut boxes = Boxes::default();
        mp4.index.video.timing.write(&mut boxes);
        let mut data = Vec::new();
        boxes.write_to(&mut data).unwrap();
        let mut durations = Vec::new();
        for run in data[4..].as_chunks::<8>().0 {
            let count = u32::from_be_bytes(run[..4].try_into().unwrap());
            let value = u32::from_be_bytes(run[4..].try_into().unwrap());
            durations.extend(std::iter::repeat_n(value, count as usize));
        }
        assert_eq!(durations, [16, 17, 255, 256, 1, 1, u32::MAX - 500, 16]);
        assert_eq!(mp4.index.video_duration, durations.into_iter().map(u64::from).sum::<u64>());
    }

    /// FNV-1a de 64 bits: una huella estable del índice.
    fn fnv(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3))
    }

    fn sample_recording(mp4: &mut Mp4Writer<std::io::Cursor<Vec<u8>>>, audio_tracks: u8) {
        mp4.packet(0, &flv::video_sequence_header_track(&[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 0, 1, 0], false, 0)).unwrap();
        for i in 0..30u32 {
            mp4.packet(i * 33, &flv::video_frame(&[1, 2, 3], i % 10 == 0, i * 33, 0, false)).unwrap();
            for track in 0..audio_tracks {
                let mut pkt = flv::audio_frame(&[track + 1; 9], i * 21 + 5);
                pkt.track = track;
                mp4.packet(i * 21 + 5, &pkt).unwrap();
            }
        }
        mp4.index.finish_timing().unwrap();
    }

    #[test]
    fn single_track_recording_is_unchanged() {
        let info = StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 1000, audio_kbps: 128, hevc: false };
        let mut mp4 = Mp4Writer::new(std::io::Cursor::new(Vec::new()), &info).unwrap();
        sample_recording(&mut mp4, 1);
        let mut moov = Vec::new();
        mp4.index.build_moov().write_to(&mut moov).unwrap();
        assert_eq!((moov.len(), fnv(&moov)), (1828, 17944576513279858806), "el índice de una sola pista no cambia");
    }

    #[test]
    fn writes_one_trak_per_audio_track() {
        let info = StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 1000, audio_kbps: 128, hevc: false };
        let names = ["Mezcla", "Micrófono", "Spotify"].map(String::from);
        let mut mp4 = Mp4Writer::with_audio_tracks(std::io::Cursor::new(Vec::new()), &info, &names).unwrap();
        sample_recording(&mut mp4, 3);
        let mut moov = Vec::new();
        mp4.index.build_moov().write_to(&mut moov).unwrap();
        let tags = |tag: &[u8]| moov.windows(4).enumerate().filter(|(_, w)| *w == tag).map(|(p, _)| p).collect::<Vec<_>>();
        let be32 = |at: usize| u32::from_be_bytes(moov[at..at + 4].try_into().unwrap());
        let sound: Vec<String> = tags(b"hdlr").into_iter().filter(|p| &moov[p + 12..p + 16] == b"soun").map(|p| {
            let name = &moov[p + 28..];
            String::from_utf8(name[..name.iter().position(|b| *b == 0).unwrap()].to_vec()).unwrap()
        }).collect();
        assert_eq!(sound, names, "una pista de sonido por canal, con su nombre");
        let tkhd: Vec<(u32, u32, u16)> = tags(b"tkhd").into_iter()
            .map(|p| (be32(p + 4) & 0xff_ffff, be32(p + 16), u16::from_be_bytes([moov[p + 38], moov[p + 39]])))
            .collect();
        assert_eq!(tkhd, [(0x7, 1, 0), (0x7, 2, 1), (0x2, 3, 1), (0x2, 4, 1)], "sólo suena la mezcla; las demás son alternativas");
        let mvhd = tags(b"mvhd")[0];
        let size = be32(mvhd - 4) as usize;
        assert_eq!(be32(mvhd - 4 + size - 4), 5, "siguiente id de pista");
        // Cada pista con sus 30 muestras de audio.
        let counts: Vec<u32> = tags(b"stsz").into_iter().map(|p| be32(p + 12)).collect();
        assert_eq!(counts, [30, 30, 30, 30]);
    }

    #[test]
    fn box_sizes_are_patched() {
        let mut b = Boxes::default();
        mp4_box(&mut b, b"moov", |b| full_box(b, b"mvhd", 0, 0, |b| put32(b, 7)));
        assert_eq!(&b.bytes[..8], &[0, 0, 0, 24, b'm', b'o', b'o', b'v']);
        assert_eq!(&b.bytes[8..12], &16u32.to_be_bytes());
    }

    #[test]
    fn mp4_preserves_audio_start_and_discontinuities() {
        let info = StreamInfo { width: 320, height: 180, fps: 60, video_kbps: 1000, audio_kbps: 128, hevc: false };
        let mut mp4 = Mp4Writer::new(std::io::Cursor::new(Vec::new()), &info).unwrap();
        for ts in [15, 36, 58, 215, 236] {
            mp4.packet(ts, &flv::audio_frame(&[1], ts)).unwrap();
        }
        mp4.index.finish_timing().unwrap();
        let mut moov = Vec::new();
        mp4.index.build_moov().write_to(&mut moov).unwrap();
        let colr = moov.windows(4).position(|tag| tag == b"colr").unwrap();
        assert_eq!(&moov[colr + 4..colr + 15], &[b'n', b'c', b'l', b'x', 0, 1, 0, 13, 0, 1, 0]);
        let stts = moov.windows(4).rposition(|tag| tag == b"stts").unwrap();
        let runs: Vec<_> = moov[stts + 8..stts + 36].chunks_exact(4)
            .map(|bytes| u32::from_be_bytes(bytes.try_into().unwrap())).collect();
        assert_eq!(runs, [3, 2, 1024, 1, 7552, 2, 1024]);
        let edit = moov.windows(4).position(|tag| tag == b"elst").unwrap();
        assert_eq!(&moov[edit + 8..edit + 20], &[0, 0, 0, 2, 0, 0, 0, 15, 255, 255, 255, 255]);
    }

    #[test]
    #[ignore = "26 horas de índices a 60 fps con AAC a 48 kHz"]
    fn day_long_recording_writes_full_index_in_blocks() {
        use std::io::{Read, SeekFrom};
        let info = StreamInfo { width: 1920, height: 1080, fps: 60, video_kbps: 6000, audio_kbps: 128, hevc: false };
        let output = BufWriter::new(tempfile::tempfile().unwrap());
        let mut mp4 = Mp4Writer::new(output, &info).unwrap();
        let mut video = flv::video_frame(&[1], true, 0, 0, false);
        let audio = flv::audio_frame(&[1], 0);
        let frames = 26 * 3600 * 60;
        let mut audio_packets = 0u64;
        for frame in 0..frames {
            let ts = (u64::from(frame) * 1000 / 60) as u32;
            video.keyframe = frame % 120 == 0;
            mp4.packet(ts, &video).unwrap();
            while audio_packets * 1024 * 1000 / 48_000 <= u64::from(ts) {
                mp4.packet((audio_packets * 1024 * 1000 / 48_000) as u32, &audio).unwrap();
                audio_packets += 1;
            }
        }
        let moov_at = mp4.pos;
        mp4.finish().unwrap();
        let index = &mp4.index;
        assert_eq!(index.video.count, frames);
        assert_eq!(u64::from(index.audio[0].index.count), audio_packets);
        let moov = index.build_moov();
        assert!(moov.bytes.len() < 2048 && moov.len() > 128 * 1024 * 1024);
        assert_eq!(mp4.w.get_ref().metadata().unwrap().len(), moov_at + moov.len());
        let mdhd = moov.bytes.windows(4).rposition(|b| b == b"mdhd").unwrap();
        assert_eq!(moov.bytes[mdhd + 4], 1);
        assert_eq!(&moov.bytes[mdhd + 28..mdhd + 36], &(audio_packets * 1024).to_be_bytes());
        let last_audio_offset = mp4.mdat_start + 16 + u64::from(frames) + audio_packets - 2;
        let mut file = mp4.w.into_inner().unwrap();
        file.seek(SeekFrom::End(-8)).unwrap();
        let mut last = [0; 8];
        file.read_exact(&mut last).unwrap();
        // El audio o el vídeo puede ser la última muestra de mdat.
        assert!((last_audio_offset..=last_audio_offset + 1).contains(&u64::from_be_bytes(last)));
        println!("{frames} fotogramas, {audio_packets} paquetes AAC, {} bytes de índice", moov.len());
    }

    /// Cajas de primer nivel: (tipo, posición, tamaño).
    fn top_level_boxes(bytes: &[u8]) -> Vec<(String, u64, u64)> {
        let mut boxes = Vec::new();
        let mut at = 0u64;
        while at + 8 <= bytes.len() as u64 {
            let i = at as usize;
            let size32 = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as u64;
            let kind = String::from_utf8_lossy(&bytes[i + 4..i + 8]).to_string();
            let size = match size32 {
                0 => bytes.len() as u64 - at,
                1 => u64::from_be_bytes(bytes[i + 8..i + 16].try_into().unwrap()),
                n => n,
            };
            boxes.push((kind, at, size));
            if size < 8 {
                break;
            }
            at += size;
        }
        boxes
    }

    /// Número de muestras de vídeo (stsz) del moov en `bytes[at..]`.
    fn video_samples_in_moov(bytes: &[u8], at: u64) -> u32 {
        let moov = &bytes[at as usize..];
        let stsz = moov.windows(4).position(|tag| tag == b"stsz").unwrap();
        u32::from_be_bytes(moov[stsz + 12..stsz + 16].try_into().unwrap())
    }

    #[test]
    fn checkpoints_keep_the_file_readable_if_the_app_dies() {
        use std::io::Read;
        let info = StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 1000, audio_kbps: 128, hevc: false };
        let file = tempfile::tempfile().unwrap();
        let mut mp4 = Mp4Writer::new(BufWriter::new(file.try_clone().unwrap()), &info).unwrap();
        mp4.packet(0, &flv::video_sequence_header_track(&[1, 0x64, 0, 0x1f, 0xff], false, 0)).unwrap();
        let mut ts = 0;
        let mut feed = |mp4: &mut Mp4Writer<BufWriter<File>>, frames: u32| {
            for _ in 0..frames {
                mp4.packet(ts, &flv::video_frame(&[7; 300], ts % 1000 == 0, ts, 0, false)).unwrap();
                mp4.packet(ts, &flv::audio_frame(&[3; 40], ts)).unwrap();
                ts += 33;
            }
        };
        let read = |file: &File| {
            let mut bytes = Vec::new();
            let mut file = file.try_clone().unwrap();
            file.seek(SeekFrom::Start(0)).unwrap();
            file.read_to_end(&mut bytes).unwrap();
            bytes
        };
        feed(&mut mp4, 90);
        mp4.checkpoint().unwrap();
        feed(&mut mp4, 60);
        mp4.checkpoint().unwrap();
        feed(&mut mp4, 30);
        mp4.w.flush().unwrap();
        // La app muere aquí: hay un índice válido con las 150 primeras muestras.
        let bytes = read(&file);
        let boxes = top_level_boxes(&bytes);
        let kinds: Vec<_> = boxes.iter().map(|(k, ..)| k.as_str()).collect();
        assert_eq!(kinds, ["ftyp", "mdat", "free", "mdat", "moov", "mdat"]);
        assert_eq!(video_samples_in_moov(&bytes, boxes[4].1), 150);
        // Cada muestra que cita el índice está dentro de un mdat cerrado.
        let last_mdat = &boxes[3];
        assert_eq!(last_mdat.1 + last_mdat.2, boxes[4].1);
        // Al terminar bien, un solo índice al final con todo.
        mp4.finish().unwrap();
        let bytes = read(&file);
        let boxes = top_level_boxes(&bytes);
        let kinds: Vec<_> = boxes.iter().map(|(k, ..)| k.as_str()).collect();
        assert_eq!(kinds, ["ftyp", "mdat", "free", "mdat", "free", "mdat", "moov"]);
        assert_eq!(video_samples_in_moov(&bytes, boxes[6].1), 180);
        assert_eq!(boxes[6].1 + boxes[6].2, bytes.len() as u64);
    }

    /// Entradas de `stsd` y de `stsc` de la pista de vídeo (la primera `stsd`).
    fn video_descriptions(bytes: &[u8]) -> (u32, Vec<[u32; 3]>) {
        let at = |tag: &[u8]| bytes.windows(4).position(|w| w == tag).unwrap();
        let u32_at = |i: usize| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap());
        let stsd = at(b"stsd");
        let stsc = at(b"stsc");
        let entries = (0..u32_at(stsc + 8) as usize).map(|k| {
            let e = stsc + 12 + k * 12;
            [u32_at(e), u32_at(e + 4), u32_at(e + 8)]
        });
        (u32_at(stsd + 8), entries.collect())
    }

    #[test]
    fn a_new_codec_configuration_mid_recording_gets_its_own_description() {
        let info = StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 1000, audio_kbps: 128, hevc: false };
        let mut mp4 = Mp4Writer::new(std::io::Cursor::new(Vec::new()), &info).unwrap();
        let header = |config: &[u8]| flv::video_sequence_header_track(config, false, 0);
        let (a, b) = ([1, 0x64, 0, 0x1f, 0xff], [1, 0x64, 0, 0x28, 0xff]);
        mp4.packet(0, &header(&a)).unwrap();
        for frame in 0..90u32 {
            mp4.packet(frame * 33, &flv::video_frame(&[7; 50], frame % 30 == 0, frame * 33, 0, false)).unwrap();
            if frame == 59 {
                mp4.packet(0, &header(&a)).unwrap(); // repetida: no cambia nada
                mp4.packet(0, &header(&b)).unwrap(); // la sesión de VideoToolbox se recreó
            }
        }
        mp4.finish().unwrap();
        let bytes = mp4.w.into_inner();
        let (descriptions, stsc) = video_descriptions(&bytes);
        assert_eq!(descriptions, 2);
        assert_eq!(stsc, [[1, 1, 1], [61, 1, 2]], "desde la muestra 61, la segunda descripción");
        assert!(bytes.windows(a.len()).any(|w| w == a) && bytes.windows(b.len()).any(|w| w == b));
    }

    /// Con VideoToolbox de verdad: dos sesiones con perfiles distintos (otro
    /// SPS) en el mismo MP4. `MIDULIVE_MP4_OUT` guarda el archivo para
    /// decodificarlo (p. ej. `ffmpeg -v error -i ARCHIVO -f null -`).
    #[test]
    #[ignore = "VideoToolbox; deja el MP4 en MIDULIVE_MP4_OUT"]
    fn codec_change_mid_recording_with_real_encoders() {
        use crate::config::{EncoderKind, H264Profile, RateControl};
        use crate::engine::sys::{BufferPool, ColorMatrix};
        use crate::engine::video_encoder::{VideoEncoder, VideoEncoderConfig};
        #[cfg(target_os = "macos")]
        use objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
        #[cfg(not(target_os = "macos"))]
        use platform::cv::format::NV12_VIDEO as kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
        let pool = BufferPool::new(320, 180, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, ColorMatrix::Bt709).unwrap();
        let frame = pool.next().unwrap();
        let mut packets = Vec::new();
        for (profile, from) in [(H264Profile::Main, 0u64), (H264Profile::High, 30)] {
            let cfg = VideoEncoderConfig {
                width: 320, height: 180, fps: 30, bitrate_kbps: 800, keyframe_sec: 1,
                kind: EncoderKind::H264Hardware, profile, rate_control: RateControl::Abr, real_time: true, quality: None,
            };
            let (tx, rx) = std::sync::mpsc::channel();
            let encoder = VideoEncoder::new(&cfg, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
            for i in from..from + 30 {
                assert!(encoder.encode(&frame, i * 33, 33));
            }
            drop(encoder);
            packets.extend(rx);
        }
        let info = StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 800, audio_kbps: 128, hevc: false };
        let mut mp4 = Mp4Writer::new(std::io::Cursor::new(Vec::new()), &info).unwrap();
        let mut rebase = Rebase::default();
        for pkt in &packets {
            rebase.feed(pkt, &mut mp4).unwrap();
        }
        mp4.finish().unwrap();
        let bytes = mp4.w.into_inner();
        let (descriptions, stsc) = video_descriptions(&bytes);
        assert_eq!(descriptions, 2, "Main y High tienen SPS distintos");
        assert_eq!(stsc.len(), 2);
        if let Some(path) = std::env::var_os("MIDULIVE_MP4_OUT") {
            std::fs::write(path, &bytes).unwrap();
        }
    }

    #[test]
    fn audio_tail_limits_each_track_to_complete_packets_across_clock_wrap() {
        let (tx, rx) = bounded(8);
        let recorder = Recorder {
            tx, path: PathBuf::new(), bytes: Arc::default(), error: Arc::default(),
            dropped: AtomicU64::new(0), queued: Arc::default(), byte_cap: RECORD_QUEUE_BYTES,
            delivery: Arc::new(Mutex::new(RecorderDelivery {
                frame_ms: 33, audio_tracks: 2, ..Default::default()
            })),
        };
        // El vídeo termina en 10 ms tras dar la vuelta al reloj de 32 bits.
        recorder.push(&flv::video_frame(&[1; 10], true, u32::MAX - 22, 0, false));
        assert!(rx.try_recv().unwrap().keyframe);
        let (mut tail, done) = recorder.into_audio_tail().unwrap();
        let packet = |before| flv::audio_frame(&[3; 8], 10u32.wrapping_sub(before));
        tail.push(0, &packet(43));
        tail.push(0, &packet(22));
        tail.push(0, &packet(1));
        assert!(done.try_recv().is_err());
        tail.push(1, &packet(21));
        assert!(done.try_recv().is_ok());
        let saved: Vec<_> = rx.try_iter().map(|p| (p.track, 10u32.wrapping_sub(p.ts_ms))).collect();
        assert_eq!(saved, [(0, 43), (0, 22)]);
    }

    #[test]
    fn audio_reaches_the_recording_only_through_push_audio() {
        let (tx, rx) = bounded(8);
        let recorder = Recorder {
            tx, path: PathBuf::new(), bytes: Arc::default(), error: Arc::default(),
            dropped: AtomicU64::new(0), delivery: Arc::default(), queued: Arc::default(), byte_cap: RECORD_QUEUE_BYTES,
        };
        recorder.push(&flv::audio_frame(&[3; 8], 10));
        assert!(rx.try_recv().is_err(), "el audio del directo no entra en la grabación");
        recorder.push_audio(2, &flv::audio_frame(&[3; 8], 10));
        let pkt = rx.try_recv().unwrap();
        assert_eq!((pkt.kind, pkt.track), (PacketKind::Audio, 2));
    }

    #[test]
    fn after_a_full_queue_video_waits_for_the_next_keyframe() {
        let (tx, rx) = bounded(1);
        let recorder = Recorder {
            tx, path: PathBuf::new(), bytes: Arc::default(), error: Arc::default(),
            dropped: AtomicU64::new(0), delivery: Arc::default(), queued: Arc::default(), byte_cap: RECORD_QUEUE_BYTES,
        };
        let frame = |key: bool, ts: u32| flv::video_frame(&[1; 10], key, ts, 0, false);
        let header = flv::video_sequence_header_track(&[1, 0x64, 0, 0x1f, 0xff], false, 0);
        recorder.push(&frame(true, 0));
        recorder.push(&header); // cola llena: la cabecera queda pendiente, nunca se pierde
        recorder.push(&frame(false, 33)); // cola llena: se pierde
        assert!(rx.try_recv().unwrap().keyframe);
        recorder.push(&frame(false, 66)); // depende del perdido
        recorder.push_audio(0, &flv::audio_frame(&[3; 8], 70)); // sale antes la cabecera pendiente y luego el audio
        assert!(rx.try_recv().unwrap().header);
        recorder.push_audio(0, &flv::audio_frame(&[3; 8], 70));
        assert_eq!(rx.try_recv().unwrap().kind, PacketKind::Audio);
        recorder.push(&frame(true, 99));
        assert_eq!(rx.try_recv().unwrap().ts_ms, 99);
        recorder.push(&frame(false, 132));
        assert_eq!(rx.try_recv().unwrap().ts_ms, 132);
        assert_eq!(recorder.dropped.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn failed_send_and_headers_do_not_reserve_recording_bytes() {
        let (tx, rx) = bounded(1);
        let recorder = Recorder {
            tx, path: PathBuf::new(), bytes: Arc::default(), error: Arc::default(),
            dropped: AtomicU64::new(0), delivery: Arc::default(), queued: Arc::default(), byte_cap: RECORD_QUEUE_BYTES,
        };
        recorder.push(&flv::video_sequence_header_track(&[1, 0x64, 0, 0x1f, 0xff], false, 0));
        recorder.push_audio(0, &flv::audio_frame(&[1; 8], 10));
        assert_eq!(recorder.queued.load(Ordering::Relaxed), 0);
        assert!(rx.try_recv().unwrap().header);
        let audio = flv::audio_frame(&[1; 8], 20);
        recorder.push_audio(0, &audio);
        assert_eq!(recorder.queued.load(Ordering::Relaxed), audio.data.len() as u64);
    }

    #[test]
    fn a_slow_disk_never_holds_more_than_the_byte_cap() {
        let (tx, rx) = bounded(4096);
        let recorder = Recorder {
            tx, path: PathBuf::new(), bytes: Arc::default(), error: Arc::default(),
            dropped: AtomicU64::new(0), delivery: Arc::default(), queued: Arc::default(), byte_cap: 1000,
        };
        let frame = |key: bool, ts: u32| flv::video_frame(&[1; 300], key, ts, 0, false);
        for i in 0..10u32 {
            recorder.push(&frame(i == 0, i * 33));
        }
        assert!(recorder.queued.load(Ordering::Relaxed) <= 1000 + 400, "{}", recorder.queued.load(Ordering::Relaxed));
        assert!(rx.len() < 10 && recorder.dropped.load(Ordering::Relaxed) > 0);
        // El audio, pequeño, sigue entrando.
        recorder.push_audio(0, &flv::audio_frame(&[3; 8], 400));
        assert_eq!(rx.iter().take(rx.len()).filter(|p| p.kind == PacketKind::Audio).count(), 1);
    }

    #[test]
    fn negative_cts_is_sign_extended_in_ctts() {
        let info = StreamInfo { width: 320, height: 180, fps: 60, video_kbps: 1000, audio_kbps: 128, hevc: false };
        let mut mp4 = Mp4Writer::new(std::io::Cursor::new(Vec::new()), &info).unwrap();
        mp4.packet(0, &flv::video_frame(&[1], true, 0, -16, false)).unwrap();
        mp4.index.finish_timing().unwrap();
        let mut boxes = Boxes::default();
        mp4.index.cts.write(&mut boxes);
        let mut data = Vec::new();
        boxes.write_to(&mut data).unwrap();
        let offset = i32::from_be_bytes(data[8..12].try_into().unwrap());
        assert_eq!(offset, -16);
    }

    #[test]
    fn a_broken_index_keeps_the_last_checkpoint() {
        use std::io::Read;
        let info = StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 1000, audio_kbps: 128, hevc: false };
        let file = tempfile::tempfile().unwrap();
        let mut mp4 = Mp4Writer::new(BufWriter::new(file.try_clone().unwrap()), &info).unwrap();
        mp4.packet(0, &flv::video_sequence_header_track(&[1, 0x64, 0, 0x1f, 0xff], false, 0)).unwrap();
        for frame in 0..120u32 {
            let ts = frame * 33;
            mp4.packet(ts, &flv::video_frame(&[7; 300], frame % 30 == 0, ts, 0, false)).unwrap();
            if frame == 89 {
                mp4.checkpoint().unwrap();
            }
        }
        // Fallan las tablas (disco del sistema lleno) tras una escritura de datos a medias.
        mp4.index_broken = true;
        mp4.w.write_all(&[0xAB; 500]).unwrap();
        mp4.checkpoint().unwrap();
        mp4.finish().unwrap();
        let mut bytes = Vec::new();
        let mut file = file.try_clone().unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.read_to_end(&mut bytes).unwrap();
        let boxes = top_level_boxes(&bytes);
        let kinds: Vec<_> = boxes.iter().map(|(k, ..)| k.as_str()).collect();
        assert_eq!(kinds, ["ftyp", "mdat", "moov", "mdat"], "el intermedio sigue siendo el índice");
        assert_eq!(video_samples_in_moov(&bytes, boxes[2].1), 90);
        let last = &boxes[3];
        assert_eq!(last.1 + last.2, bytes.len() as u64, "sin bytes sueltos al final");
        assert_eq!(bytes.len() as u64, mp4.pos);
    }

    #[test]
    fn checkpoint_index_stays_small_relative_to_the_recording() {
        let info = StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 1000, audio_kbps: 128, hevc: false };
        let mut mp4 = Mp4Writer::new(std::io::Cursor::new(Vec::new()), &info).unwrap();
        mp4.checkpoint = Some((0, 1_000_000));
        mp4.pos = mp4.mdat_start + 10_000_000;
        assert!(!mp4.checkpoint_due(CHECKPOINT_MIN), "1 MB de índice para 10 MB de datos: espera");
        assert!(mp4.checkpoint_due(CHECKPOINT_MAX), "pero nunca más de 5 minutos");
        mp4.pos = mp4.mdat_start + 50_000_000;
        assert!(mp4.checkpoint_due(CHECKPOINT_MIN));
        // Con un índice pequeño, cada 30 s aunque apenas se haya grabado.
        mp4.checkpoint = Some((0, 40_000));
        mp4.pos = mp4.mdat_start + 100_000;
        assert!(mp4.checkpoint_due(CHECKPOINT_MIN));
    }

    #[test]
    fn interleaved_offsets_cross_four_gib() {
        let info = StreamInfo { width: 320, height: 180, fps: 60, video_kbps: 1000, audio_kbps: 128, hevc: false };
        let mut mp4 = Mp4Writer::new(std::io::Cursor::new(Vec::new()), &info).unwrap();
        let first = mp4.pos;
        for (kind, size) in [(PacketKind::Audio, 128u32), (PacketKind::Video, u32::MAX), (PacketKind::Audio, 80), (PacketKind::Video, 4)] {
            let track = if kind == PacketKind::Video { &mut mp4.index.video } else { &mut mp4.index.audio[0].index };
            track.sample(mp4.pos, size).unwrap();
            mp4.pos += u64::from(size);
        }
        for (track, expected) in [
            (PacketKind::Audio, [first, first + 128 + u64::from(u32::MAX)]),
            (PacketKind::Video, [first + 128, first + 208 + u64::from(u32::MAX)]),
        ] {
            let mut table = Vec::new();
            let mut boxes = Boxes::default();
            if track == PacketKind::Video { &mp4.index.video } else { &mp4.index.audio[0].index }.write(&mut boxes, &[]);
            boxes.write_to(&mut table).unwrap();
            let at = table.windows(4).position(|tag| tag == b"co64").unwrap() + 12;
            assert_eq!(&table[at..], expected.map(u64::to_be_bytes).as_flattened());
        }
    }

    #[test]
    fn rebase_waits_for_keyframe() {
        struct Log(Vec<(char, u32)>);
        impl Container for Log {
            fn packet(&mut self, ts: u32, pkt: &MediaPacket) -> std::io::Result<()> {
                self.0.push((if pkt.kind == PacketKind::Audio { 'a' } else { 'v' }, ts));
                Ok(())
            }
            fn bytes_written(&self) -> u64 {
                0
            }
            fn finish(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut log = Log(Vec::new());
        let mut rebase = Rebase::default();
        let nal = [0, 0, 0, 1, 0x65];
        rebase.feed(&flv::audio_frame(&[1, 2, 3], 5000), &mut log).unwrap();
        rebase.feed(&flv::video_frame(&nal, false, 5010, 0, false), &mut log).unwrap();
        rebase.feed(&flv::video_frame(&nal, true, 5040, 0, false), &mut log).unwrap();
        rebase.feed(&flv::audio_frame(&[1, 2, 3], 5030), &mut log).unwrap();
        rebase.feed(&flv::audio_frame(&[1, 2, 3], 5051), &mut log).unwrap();
        rebase.feed(&flv::video_frame(&nal, false, 5073, 0, false), &mut log).unwrap();
        assert_eq!(log.0, vec![('v', 0), ('a', 11), ('v', 33)]);
    }
}

#[cfg(test)]
mod clip_tests {
    use super::*;
    use crate::engine::clip::Clip;
    use crate::engine::flv;
    use crate::engine::output::Headers;

    pub(super) fn sample_clip_pub() -> Clip {
        sample_clip()
    }

    fn sample_clip() -> Clip {
        let header = flv::video_sequence_header_track(&[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 0, 1, 0], false, 0);
        // El clip empieza a mitad del directo: sus tiempos no salen de cero.
        let video = (0..90u32).map(|i| flv::video_frame(&[1, 2, 3], i % 30 == 0, 50_000 + i * 33, 0, false)).collect();
        let audio = (0..140u32).map(|i| flv::audio_frame(&[7; 9], 50_000 + i * 21)).collect();
        Clip {
            info: StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 1000, audio_kbps: 128, hevc: false },
            headers: Headers { video: vec![header], ..Headers::default() },
            video,
            audio,
        }
    }

    #[test]
    fn clip_mp4_has_video_and_one_audio_track_from_zero() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_clip(dir.path(), "Prueba – clip 21-05.mp4", &sample_clip()).unwrap();
        assert_eq!(path.file_name().unwrap(), "Prueba – clip 21-05.mp4");
        let bytes = std::fs::read(&path).unwrap();
        let count = |tag: &[u8]| bytes.windows(4).filter(|w| *w == tag).count();
        assert_eq!(count(b"trak"), 2, "un vídeo y un audio");
        assert_eq!(count(b"moov"), 1);
        // 90 frames a 30 fps: unos 3 s (mvhd en milisegundos).
        let mvhd = bytes.windows(4).position(|w| w == b"mvhd").unwrap();
        let duration = u32::from_be_bytes(bytes[mvhd + 20..mvhd + 24].try_into().unwrap());
        assert!((2900..=3100).contains(&duration), "{duration} ms: empieza en cero");
    }

    #[test]
    fn clip_names_do_not_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let a = write_clip(dir.path(), "X – short 21-05.mp4", &sample_clip()).unwrap();
        let b = write_clip(dir.path(), "X – short 21-05.mp4", &sample_clip()).unwrap();
        assert_ne!(a, b);
        assert_eq!(b.file_name().unwrap(), "X – short 21-05 (2).mp4");
    }

    #[test]
    fn clip_into_missing_folder_creates_it() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("clips/nuevos");
        assert!(write_clip(&sub, "c.mp4", &sample_clip()).unwrap().exists());
    }
}

#[cfg(test)]
#[test]
fn clips_saved_at_once_get_their_own_files() {
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| write_clip(dir.path(), "X – short 21-05.mp4", &clip_tests::sample_clip_pub()).unwrap()))
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    });
    let unique: std::collections::HashSet<_> = paths.iter().collect();
    assert_eq!(unique.len(), 8, "{paths:?}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 8);
}
