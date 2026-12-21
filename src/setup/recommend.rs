//! Ajustes recomendados a partir del equipo, la conexión y los destinos.

use crate::config::{Content, EncoderKind, Platform};
use crate::i18n::tr;

/// Lo que importa del equipo para recomendar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hardware {
    /// Codificador por hardware que se usará (p. ej. «NVENC»), si hay.
    pub hardware_encoder: Option<String>,
    pub cores: usize,
    /// Memoria (GB); 0 si no se sabe.
    pub ram_gb: f64,
    /// Tiene batería (un portátil) y si ahora va con ella.
    pub laptop: bool,
    pub on_battery: bool,
}

impl Hardware {
    /// Un equipo justo para emitir: sin codificador en la gráfica, pocos
    /// núcleos o poca memoria. Con él se recomienda el modo «equipo modesto».
    pub fn modest(&self) -> bool {
        self.hardware_encoder.is_none() || self.cores < 6 || (self.ram_gb > 0.0 && self.ram_gb < 8.0)
    }
}

/// Resultado de la prueba de velocidad.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Speed {
    pub down_mbps: f64,
    pub up_mbps: f64,
    pub ping_ms: f64,
    pub jitter_ms: f64,
    /// Cómo llega el equipo al router.
    pub link: Link,
    /// Red del proveedor (ASN) según Cloudflare: dice si es por satélite.
    pub asn: Option<u32>,
    /// La subida mantenida a ritmo de directo (sin ella, sólo la prueba corta).
    pub stability: Option<Stability>,
}

impl Speed {
    /// El proveedor por satélite («Starlink»…), si lo es.
    pub fn satellite(&self) -> Option<&'static str> {
        self.asn.and_then(satellite)
    }
}

/// Cómo llega el equipo al router.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Link {
    #[default]
    Unknown,
    Wired,
    Wireless,
    /// Datos móviles (módem 4G/5G, el teléfono por USB).
    Mobile,
}

impl Link {
    pub fn label(self) -> &'static str {
        match self {
            Link::Wired => tr("Cable", "Cable"),
            Link::Wireless => tr("Wifi", "Wifi"),
            Link::Mobile => tr("Datos móviles", "Mobile data"),
            Link::Unknown => tr("No se sabe (¿VPN?)", "Unknown (VPN?)"),
        }
    }
}

/// Proveedores por satélite conocidos, por su red (ASN).
pub fn satellite(asn: u32) -> Option<&'static str> {
    match asn {
        14593 => Some("Starlink"),
        7155 => Some("Viasat"),
        6621 => Some("HughesNet"),
        _ => None,
    }
}

/// Lo que se vio subiendo a ritmo de directo durante un rato.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stability {
    /// Ritmo al que se subió (Mbps).
    pub pace_mbps: f64,
    /// Lo que salió de verdad cada segundo (Mbps).
    pub per_second_mbps: Vec<f64>,
    /// Ida y vuelta al servidor sin carga y con la subida ocupada (ms, medianas).
    pub idle_rtt_ms: Option<f64>,
    pub loaded_rtt_ms: Option<f64>,
    /// Intentos de conexión al servidor que no respondieron (%).
    pub lost_pct: f64,
    /// Servidor de la latencia («live.twitch.tv»…).
    pub probe_host: String,
}

impl Stability {
    /// Segundos en que salió menos de la mitad del ritmo.
    pub fn dips(&self) -> usize {
        self.per_second_mbps.iter().filter(|m| **m < self.pace_mbps * 0.5).count()
    }

    /// El peor segundo (Mbps).
    pub fn worst_mbps(&self) -> f64 {
        self.per_second_mbps.iter().copied().fold(f64::INFINITY, f64::min).min(self.pace_mbps)
    }

    /// La racha más larga de segundos casi parados (menos del 10 % del ritmo).
    pub fn longest_stall_secs(&self) -> usize {
        let mut longest = 0;
        let mut run = 0;
        for m in &self.per_second_mbps {
            run = if *m < self.pace_mbps * 0.1 { run + 1 } else { 0 };
            longest = longest.max(run);
        }
        longest
    }

    /// Lo que sube de forma sostenida: la mediana de los segundos.
    pub fn median_mbps(&self) -> f64 {
        let mut sorted = self.per_second_mbps.clone();
        if sorted.is_empty() {
            return self.pace_mbps;
        }
        sorted.sort_by(f64::total_cmp);
        sorted[sorted.len() / 2]
    }

    /// Cuánto crece el retardo con la subida llena (bufferbloat), en ms.
    pub fn bloat_ms(&self) -> Option<f64> {
        Some(self.loaded_rtt_ms? - self.idle_rtt_ms?).map(|d| d.max(0.0))
    }
}

/// Lo que se hace a la vez que el directo.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Activities {
    /// Un juego en línea (Fortnite, Valorant…).
    pub game: bool,
    /// Música por streaming (Spotify…).
    pub music: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Recommendation {
    /// Límite que admite el equipo. Una conexión lenta sólo limita la salida
    /// de esta sesión, no debe reducir definitivamente el lienzo del usuario.
    pub ceiling: StreamPlan,
    pub content: Content,
    pub share_percent: u8,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_kbps: u32,
    pub encoder: EncoderKind,
    pub dynamic_bitrate: bool,
    /// Subida que ocupan el directo (todos los destinos) y el juego.
    pub upload_used_mbps: f64,
    /// Subida que se puede usar (sin prueba de velocidad, `None`).
    pub upload_budget_mbps: Option<f64>,
    /// La subida que se sostuvo en la prueba (kbps), para la calidad automática.
    pub measured_upload_kbps: Option<u32>,
    pub warnings: Vec<String>,
    /// Lo que puede pasar en directo con este equipo y esta conexión.
    pub forecast: Vec<String>,
    /// Modo «equipo modesto»: sólo para equipos justos.
    pub light_mode: bool,
}

/// Peldaños de calidad, de mejor a peor: ancho, alto, fps, bitrate ideal y mínimo (kbps).
const HD30: (u32, u32, u32, u32, u32) = (1280, 720, 30, 3000, 2000);
const LADDER: [(u32, u32, u32, u32, u32); 6] = [
    // Con mucho movimiento, dejar más bits por píxel en 720p60 antes de
    // pasar a 1080p60. A 4,5 Mbps el perfil recomendado sigue siendo 720p60.
    (1920, 1080, 60, 6000, 5500),
    // Para juegos, 60 fps se nota más que la resolución: 720p60 antes que 1080p30.
    (1280, 720, 60, 4500, 3000),
    (1920, 1080, 30, 4500, 3500),
    // En juegos, reducir píxeles antes de sacrificar la mitad de los cuadros.
    (960, 540, 60, 2900, 2500),
    HD30,
    (854, 480, 30, 1500, 800),
];
/// Escalones de la calidad automática con pantalla o código: el texto casi
/// quieto se comprime muy bien y necesita resolución, no fps.
const SCREEN_LADDER: [(u32, u32, u32, u32, u32); 3] = [
    (1920, 1080, 30, 4000, 2500),
    (1280, 720, 30, 2500, 1000),
    (854, 480, 30, 1200, 500),
];
/// Con una cámara (caras, gestos): resolución a 30 fps y más bits por píxel
/// que una pantalla.
const TALK_LADDER: [(u32, u32, u32, u32, u32); 3] = [
    (1920, 1080, 30, 4500, 3000),
    (1280, 720, 30, 3000, 1500),
    (854, 480, 30, 1500, 700),
];

fn ladder(content: Content) -> &'static [(u32, u32, u32, u32, u32)] {
    match content {
        Content::Game => &LADDER,
        Content::Screen => &SCREEN_LADDER,
        Content::Talk => &TALK_LADDER,
    }
}

/// Parte de la subida medida que se usa: el resto, para picos y lo demás.
const HEADROOM: f64 = 0.75;
/// Con wifi, datos móviles o satélite la subida cambia más: más margen.
const HEADROOM_WIFI: f64 = 0.65;
const HEADROOM_UNSTEADY: f64 = 0.6;
/// Lo que se quita además si la prueba vio bajones o retardo con carga.
const HEADROOM_PENALTY: f64 = 0.05;
/// Retardo extra con la subida llena a partir del que se avisa (ms).
const BLOAT_MS: f64 = 100.0;
/// Intentos al servidor sin respuesta a partir de los que se avisa (%).
const LOSS_PCT: f64 = 5.0;

/// La subida que se sostiene: la de la prueba corta, salvo que a ritmo de
/// directo no aguantara ni el 90 % (entonces, lo que sí sostuvo).
/// La subida que se sostuvo en la prueba, en kbps (la que se guarda para la
/// calidad automática): la menor entre la medida y la de ritmo de directo.
pub fn sustained_upload_kbps(speed: &Speed) -> u32 {
    (sustained_up(speed).0.max(0.0) * 1000.0) as u32
}

fn sustained_up(speed: &Speed) -> (f64, bool) {
    match &speed.stability {
        Some(st) if !st.per_second_mbps.is_empty() && st.median_mbps() < st.pace_mbps * 0.9 => {
            (speed.up_mbps.min(st.median_mbps()), true)
        }
        _ => (speed.up_mbps, false),
    }
}

/// Qué parte de la subida usar según cómo se conecta y lo que vio la prueba.
fn headroom(speed: &Speed) -> f64 {
    let base = if speed.satellite().is_some() || speed.link == Link::Mobile {
        HEADROOM_UNSTEADY
    } else if speed.link == Link::Wireless {
        HEADROOM_WIFI
    } else {
        HEADROOM
    };
    let st = speed.stability.as_ref();
    let dips = st.map_or(0, Stability::dips);
    let bloat = st.and_then(Stability::bloat_ms).is_some_and(|b| b > BLOAT_MS);
    let conservative = base - if dips > 0 { HEADROOM_PENALTY } else { 0.0 } - if bloat { HEADROOM_PENALTY } else { 0.0 };
    let Some(st) = st else { return conservative };
    // Un segundo flojo no invalida el resto de la prueba a ritmo de directo.
    // Exigir que al menos el 90 % de las muestras sostengan el 90 % del ritmo.
    let seconds = &st.per_second_mbps;
    if conservative >= HEADROOM_WIFI || speed.up_mbps <= 0.0 || seconds.len() < 30
        || dips > 1 || st.longest_stall_secs() != 0 || st.lost_pct != 0.0
        || !st.bloat_ms().is_some_and(|ms| ms <= BLOAT_MS)
        || seconds.iter().filter(|&&v| v >= st.pace_mbps * 0.9).count() * 10 < seconds.len() * 9
    {
        return conservative;
    }
    // En el sondeo se reserva un 20 % del ritmo sostenido y un 35 % de
    // la prueba corta. El juego, el audio y RTMP se descuentan después.
    let usable = st.median_mbps().min(st.pace_mbps) * 0.8;
    conservative.max((usable / speed.up_mbps).min(HEADROOM_WIFI))
}

pub fn share_percent(speed: &Speed) -> u8 {
    (headroom(speed) * 100.0).round() as u8
}

/// El asistente y el arranque reservan exactamente lo mismo. Descontar el
/// juego una vez, y el transporte y el audio para cada copia por separado.
#[derive(Clone, Copy, Debug)]
pub struct UploadBudget {
    pub kbps: u32,
    pub share_percent: u8,
}

impl UploadBudget {
    fn available(self, game: bool) -> u32 {
        let share = self.share_percent.clamp(50, 75);
        let usable = (u64::from(self.kbps) * u64::from(share) / 100) as u32;
        usable.saturating_sub(if game { 100 } else { 0 })
    }

    fn video(self, game: bool, copies: usize, audio_kbps: u32) -> u32 {
        let media = u64::from(self.available(game)) * 100 / 105 / copies.max(1) as u64;
        (media as u32).saturating_sub(audio_kbps)
    }
}

/// Lo que se espera de la conexión en directo.
fn network_forecast(speed: &Speed, sustained: Option<f64>, out: &mut Vec<String>) {
    let mut calm = true;
    if let Some(name) = speed.satellite() {
        calm = false;
        out.push(trf!(
            "{name} (satélite): la latencia es más alta y habrá parones de unos segundos al cambiar de satélite, con lluvia fuerte o si algo tapa la antena. La app baja la calidad un momento y la recupera sola; un parón de hasta 20 s no corta el directo.",
            "{name} (satellite): latency is higher and there will be pauses of a few seconds when it switches satellites, in heavy rain or if something blocks the dish. The app lowers quality for a moment and recovers it on its own; a pause of up to 20 s doesn't drop the stream."
        ));
    }
    match speed.link {
        Link::Wireless => {
            calm = false;
            out.push(tr(
                "Vas por wifi: si otro aparato usa la red o te alejas del router, la subida puede bajar de golpe. Por cable irá más estable.",
                "You're on wifi: if another device uses the network or you move away from the router, upload can drop suddenly. A cable is steadier.",
            ).into());
        }
        Link::Mobile => {
            calm = false;
            out.push(tr(
                "Vas con datos móviles: la subida cambia con la cobertura y un directo gasta mucho (1 hora a 6000 kbps son unos 2,7 GB). Revisa el límite de tu tarifa.",
                "You're on mobile data: upload changes with coverage and a stream uses a lot (1 hour at 6000 kbps is about 2.7 GB). Check your plan's cap.",
            ).into());
        }
        _ => {}
    }
    if let Some(sustained) = sustained {
        calm = false;
        out.push(trf!(
            "La prueba corta dio {:.1} Mbps de subida, pero a ritmo de directo sólo se sostiene {:.1}: se recomienda con lo que aguanta de verdad.",
            "The short test gave {:.1} Mbps of upload, but at stream pace it only holds {:.1}: the recommendation uses what it really holds.",
            speed.up_mbps,
            sustained
        ));
    }
    if let Some(st) = &speed.stability {
        let secs = st.per_second_mbps.len();
        if st.dips() > 0 {
            calm = false;
            let stall = st.longest_stall_secs();
            let longest = if stall > 0 {
                trf!(" El parón más largo fue de {stall} s.", " The longest pause was {stall} s.")
            } else {
                String::new()
            };
            out.push(trf!(
                "En {secs} s subiendo a {:.1} Mbps, la subida bajó de la mitad {} veces (la peor, {:.1} Mbps).{longest} Espera bajadas de calidad puntuales.",
                "Over {secs} s uploading at {:.1} Mbps, upload fell below half {} times (the worst, {:.1} Mbps).{longest} Expect brief quality drops.",
                st.pace_mbps,
                st.dips(),
                st.worst_mbps()
            ));
        }
        if let (Some(bloat), Some(idle), Some(loaded)) = (st.bloat_ms(), st.idle_rtt_ms, st.loaded_rtt_ms)
            && bloat > BLOAT_MS
        {
            calm = false;
            out.push(trf!(
                "Con la subida ocupada, el retardo pasa de {:.0} a {:.0} ms: el router acumula datos. El juego y el chat irán con retraso si la llenas; por eso se deja más margen.",
                "With upload busy, the delay goes from {:.0} to {:.0} ms: the router piles up data. Games and chat will lag if you fill it, so more headroom is left.",
                idle,
                loaded
            ));
        }
        if st.lost_pct >= LOSS_PCT {
            calm = false;
            out.push(trf!(
                "El {:.0} % de los intentos de conexión a {} no respondió: puede haber cortes y reconexiones.",
                "{:.0}% of connection attempts to {} got no answer: there may be drops and reconnections.",
                st.lost_pct,
                st.probe_host
            ));
        }
    }
    if calm && speed.link == Link::Wired && speed.stability.is_some() {
        out.push(tr(
            "Conexión por cable y estable durante la prueba: no se esperan cortes por la red.",
            "Wired and steady during the test: no network drops expected.",
        ).into());
    }
}
/// Lo que ocupan RTMP y los paquetes además del audio y el vídeo.
const OVERHEAD: f64 = 1.05;
pub(crate) const GAME_UP_MBPS: f64 = 0.1;
const GAME_DOWN_MBPS: f64 = 0.3;
const MUSIC_DOWN_MBPS: f64 = 0.32;
/// Bitrate de vídeo más bajo que se recomienda aunque no quepa.
const FLOOR_KBPS: u32 = 500;

pub fn recommend(hw: &Hardware, speed: Option<&Speed>, destinations: &[Platform], audio_kbps: u32, act: Activities) -> Recommendation {
    recommend_with_saved_upload(hw, speed, None, destinations, audio_kbps, act)
}

/// Usa una subida guardada cuando no se ha repetido la prueba. La cifra no
/// sustituye una medición nueva ni aporta datos de latencia o estabilidad.
pub fn recommend_with_saved_upload(hw: &Hardware, speed: Option<&Speed>, saved_upload_kbps: Option<u32>, destinations: &[Platform], audio_kbps: u32, act: Activities) -> Recommendation {
    let network = speed.map(|s| UploadBudget { kbps: sustained_upload_kbps(s), share_percent: share_percent(s) })
        .or_else(|| saved_upload_kbps.filter(|k| *k > 0).map(|kbps| UploadBudget { kbps, share_percent: 75 }));
    recommend_for(hw, speed, network, destinations, audio_kbps, act, Content::Game)
}

pub fn recommend_for(
    hw: &Hardware, speed: Option<&Speed>, network: Option<UploadBudget>, destinations: &[Platform],
    audio_kbps: u32, act: Activities, content: Content,
) -> Recommendation {
    let mut warnings = Vec::new();
    let hardware = hw.hardware_encoder.is_some();
    if !hardware {
        warnings.push(
            tr(
                "No hay codificador por hardware: se codificará con el procesador y por eso se limita la calidad. Instalar el driver de la tarjeta gráfica lo mejora.",
                "There's no hardware encoder: the processor will encode, so quality is capped. Installing the graphics driver improves it.",
            )
            .to_string(),
        );
    }
    let top = match (hardware, content) {
        (false, Content::Game) if hw.cores >= 8 => LADDER[1],
        (false, _) => HD30,
        (true, _) => ladder(content)[0],
    };
    let copies = destinations.len().max(1) as f64;
    let canvas = (top.0, top.1, top.2);
    let ceiling = plan_for(canvas, top.3, None, destinations, destinations.len(), audio_kbps, content, act.game);
    let plan = plan_for(canvas, top.3, network, destinations, destinations.len(), audio_kbps, content, act.game);
    let game_up = if act.game { GAME_UP_MBPS } else { 0.0 };
    let budget = network.map(|n| f64::from(n.available(act.game)) / 1000.0);
    if network.is_some_and(|n| n.video(act.game, destinations.len(), audio_kbps) < ladder(content).last().unwrap().4) {
        warnings.push(
            tr(
                "Tu subida no alcanza para emitir bien ni a 480p: emite a menos destinos o usa una conexión por cable.",
                "Your upload isn't enough to stream well even at 480p: stream to fewer destinations or use a wired connection.",
            )
            .to_string(),
        );
    }
    let StreamPlan { width, height, fps, video_kbps, .. } = plan;
    let stream_mbps = (video_kbps + audio_kbps) as f64 * OVERHEAD * copies / 1000.0;
    // Una conexión que cambia (wifi, satélite, bajones en la prueba) lo pide siempre.
    let unsteady = speed.is_some_and(|s| headroom(s) < HEADROOM);
    let dynamic_bitrate = unsteady || budget.is_none_or(|b| b < 1.5 * stream_mbps);

    let mut forecast = Vec::new();
    if let Some(s) = speed {
        let (up, lowered) = sustained_up(s);
        network_forecast(s, lowered.then_some(up), &mut forecast);
        if let Some(n) = network.filter(|n| n.kbps < (up * 1000.0) as u32) {
            forecast.push(trf!(
                "La medición actual dio {:.1} Mbps. Por congestión reciente en estos destinos, Streamlet calcula el inicio con {:.1} Mbps antes de reservar margen.",
                "The current test measured {:.1} Mbps. Because these destinations were recently congested, Streamlet starts with a {:.1} Mbps budget before reserving headroom.",
                up, f64::from(n.kbps) / 1000.0
            ));
        }
    }
    if hw.on_battery {
        forecast.push(tr(
            "El portátil va con batería: así la gráfica y el procesador rinden menos. Conéctalo al cargador para emitir.",
            "The laptop is on battery: the graphics card and processor run slower like that. Plug in the charger to stream.",
        ).into());
    }
    if act.game && hardware {
        forecast.push(tr(
            "El juego y la codificación comparten la gráfica: si el juego la usa al 100 %, el directo puede perder imágenes. Limita los fps del juego o activa su V-Sync; si pasa, la app te lo dirá.",
            "The game and the encoder share the graphics card: if the game uses it fully, the stream can lose frames. Cap the game's fps or turn on V-Sync; if it happens, the app will tell you.",
        ).into());
    }
    let light_mode = hw.modest();
    if light_mode {
        forecast.push(tr(
            "Tu equipo es justo para emitir: se activa el modo equipo modesto (vista previa más ligera, cámara a 720p y una sola codificación si grabas mientras emites). La calidad del directo no cambia.",
            "Your computer is tight for streaming: the modest computer mode turns on (lighter preview, camera at 720p and a single encode when recording while streaming). Stream quality doesn't change.",
        ).into());
    }

    match speed {
        None if destinations.is_empty() => {},
        None => warnings.push(if network.is_some() {
            tr("Se usa la subida guardada de una prueba anterior; mídela de nuevo si cambió tu conexión.", "Using upload speed saved from an earlier test; measure again if your connection changed.")
        } else {
            tr("No se midió tu conexión: la recomendación sólo tiene en cuenta tu equipo.", "Your connection wasn't measured: the recommendation only considers your computer.")
        }.to_string()),
        Some(s) => {
            if act.game && (s.ping_ms > 80.0 || s.jitter_ms > 30.0) {
                warnings.push(trf!(
                    "Ping de {:.0} ms (variación {:.0} ms): el juego en línea puede ir a tirones. Mejor por cable que por wifi.",
                    "Ping of {:.0} ms (jitter {:.0} ms): online games may stutter. Cable is better than wifi.",
                    s.ping_ms,
                    s.jitter_ms
                ));
            }
            let needed = 1.0 + if act.game { GAME_DOWN_MBPS } else { 0.0 } + if act.music { MUSIC_DOWN_MBPS } else { 0.0 };
            if s.down_mbps < needed {
                warnings.push(trf!(
                    "Tu bajada ({:.1} Mbps) es justa para el chat, el juego y la música.",
                    "Your download ({:.1} Mbps) is tight for chat, game and music.",
                    s.down_mbps
                ));
            }
        }
    }

    Recommendation {
        ceiling,
        content,
        share_percent: network.map_or(75, |n| n.share_percent),
        width,
        height,
        fps,
        video_kbps,
        encoder: if hardware { EncoderKind::H264Hardware } else { EncoderKind::H264Software },
        dynamic_bitrate,
        upload_used_mbps: stream_mbps + game_up,
        upload_budget_mbps: budget,
        measured_upload_kbps: speed.map(sustained_upload_kbps),
        warnings,
        forecast,
        light_mode,
    }
}

/// La calidad con la que sale el lienzo principal en modo automático.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamPlan {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_kbps: u32,
    /// Sale por debajo de lo elegido (tamaño, fps o bitrate) por la subida.
    pub lowered: bool,
}

/// El fps del lienzo con el que se emite un escalón: el entero o la mitad
/// (un fotograma de cada dos), nunca otro que obligue a inventar imágenes.
fn step_fps(canvas_fps: u32, step: u32) -> Option<u32> {
    let half = (canvas_fps.is_multiple_of(2) && canvas_fps >= 50).then_some(canvas_fps / 2);
    match step {
        60 => (canvas_fps >= 50).then_some(canvas_fps),
        _ if canvas_fps <= 30 => Some(canvas_fps),
        _ => half,
    }
}

/// Calidad automática: lo elegido (`canvas` y `wanted_kbps`) si cabe en la
/// subida conocida repartida entre los destinos y en el tope de cada
/// plataforma; si no, el escalón más alto que quepa, con la forma del lienzo.
/// Sin subida conocida sólo se aplica el tope de las plataformas.
pub fn auto_plan(canvas: (u32, u32, u32), wanted_kbps: u32, upload_kbps: Option<u32>, destinations: &[Platform], audio_kbps: u32) -> StreamPlan {
    auto_plan_for(canvas, wanted_kbps, upload_kbps, destinations, destinations.len(), audio_kbps, Content::Game)
}

/// Como [`auto_plan`], con los topes de `destinations` (los del lienzo) y la
/// subida repartida entre `copies` (también las del lienzo vertical). Si hay
/// que rebajar, los escalones dependen de `content` (ver [`ladder`]).
pub fn auto_plan_for(
    canvas: (u32, u32, u32),
    wanted_kbps: u32,
    upload_kbps: Option<u32>,
    destinations: &[Platform],
    copies: usize,
    audio_kbps: u32,
    content: Content,
) -> StreamPlan {
    let upload = upload_kbps.map(|kbps| UploadBudget { kbps, share_percent: 75 });
    plan_for(canvas, wanted_kbps, upload, destinations, copies, audio_kbps, content, content == Content::Game)
}

pub fn plan_for(
    canvas: (u32, u32, u32), wanted_kbps: u32, upload: Option<UploadBudget>, destinations: &[Platform],
    copies: usize, audio_kbps: u32, content: Content, game: bool,
) -> StreamPlan {
    let (cw, ch, cfps) = canvas;
    let cap = destinations.iter().map(|p| p.max_bitrate_kbps()).fold(wanted_kbps, u32::min);
    let full = StreamPlan { width: cw, height: ch, fps: cfps, video_kbps: cap, lowered: false };
    let Some(upload) = upload else { return full };
    let room = upload.video(game, copies, audio_kbps);
    if cap <= room {
        return full;
    }
    let short = cw.min(ch).max(1);
    let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(2);
    let steps: Vec<_> = ladder(content)
        .iter()
        .filter(|step| step.1 <= short)
        .filter_map(|&(_, h, fps, ideal, min)| step_fps(cfps, fps).map(|fps| (h, fps, ideal, min)))
        .collect();
    let Some(&lowest) = steps.last() else { return StreamPlan { video_kbps: room.max(FLOOR_KBPS).min(cap), lowered: true, ..full } };
    let (h, fps, ideal, _) = steps.iter().copied().find(|step| step.3 <= room).unwrap_or(lowest);
    let scale = h as f64 / short as f64;
    let video_kbps = (ideal.min(cap).min(room.max(FLOOR_KBPS)) / 100 * 100).max(FLOOR_KBPS.min(cap));
    StreamPlan { width: even(cw as f64 * scale), height: even(ch as f64 * scale), fps, video_kbps, lowered: true }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Platform::*;

    const BOTH: Activities = Activities { game: true, music: true };
    const NONE: Activities = Activities { game: false, music: false };

    fn hw() -> Hardware {
        Hardware { hardware_encoder: Some("NVENC".into()), cores: 16, ram_gb: 32.0, ..Default::default() }
    }

    fn foresees(r: &Recommendation, word: &str) -> bool {
        r.forecast.iter().any(|f| f.to_lowercase().contains(word))
    }

    fn steady(pace: f64, secs: &[f64]) -> Stability {
        Stability {
            pace_mbps: pace,
            per_second_mbps: secs.to_vec(),
            idle_rtt_ms: Some(20.0),
            loaded_rtt_ms: Some(25.0),
            lost_pct: 0.0,
            probe_host: "live.twitch.tv".into(),
        }
    }

    fn wired(up: f64) -> Speed {
        Speed { link: Link::Wired, stability: Some(steady(up * 0.8, &[up * 0.8; 40])), ..speed(up) }
    }

    #[test]
    fn stability_numbers() {
        let mut secs = vec![8.0; 40];
        secs[10] = 3.0;
        secs[20] = 0.0;
        secs[21] = 0.5;
        secs[22] = 0.2;
        let st = steady(8.0, &secs);
        assert_eq!(st.dips(), 4);
        assert_eq!(st.worst_mbps(), 0.0);
        assert_eq!(st.longest_stall_secs(), 3);
        assert_eq!(st.median_mbps(), 8.0);
        assert_eq!(st.bloat_ms(), Some(5.0));
    }

    #[test]
    fn a_steady_cable_expects_no_cuts() {
        let r = recommend(&hw(), Some(&wired(50.0)), &[Twitch], 160, NONE);
        assert!(foresees(&r, "cable"), "{:?}", r.forecast);
        assert!(!r.light_mode);
    }

    #[test]
    fn starlink_leaves_more_room_and_explains_its_drops() {
        let cable = recommend(&hw(), Some(&wired(8.0)), &[Twitch], 160, NONE);
        let starlink = recommend(&hw(), Some(&Speed { asn: Some(14593), ..wired(8.0) }), &[Twitch], 160, NONE);
        assert!(starlink.upload_budget_mbps.unwrap() < cable.upload_budget_mbps.unwrap());
        assert!(starlink.dynamic_bitrate);
        assert!(foresees(&starlink, "starlink"), "{:?}", starlink.forecast);
        assert!(!foresees(&starlink, "no se esperan"), "{:?}", starlink.forecast);
    }

    #[test]
    fn wifi_and_mobile_are_foreseen() {
        let wifi = recommend(&hw(), Some(&Speed { link: Link::Wireless, ..wired(50.0) }), &[Twitch], 160, NONE);
        assert!(foresees(&wifi, "wifi") && wifi.dynamic_bitrate, "{:?}", wifi.forecast);
        let mobile = recommend(&hw(), Some(&Speed { link: Link::Mobile, ..wired(50.0) }), &[Twitch], 160, NONE);
        assert!(foresees(&mobile, "datos"), "{:?}", mobile.forecast);
    }

    #[test]
    fn an_upload_that_cannot_hold_its_pace_lowers_the_budget() {
        // Mide 10 Mbps en la prueba corta pero sólo sostiene 4.
        let mut sp = wired(10.0);
        sp.stability = Some(steady(8.0, &[4.0; 40]));
        let r = recommend(&hw(), Some(&sp), &[Twitch], 160, NONE);
        assert!(r.upload_budget_mbps.unwrap() <= 4.0 * 0.75 + 0.001, "{r:?}");
        assert!(foresees(&r, "sostiene"), "{:?}", r.forecast);
    }

    #[test]
    fn drops_bufferbloat_and_losses_are_foreseen() {
        let mut secs = vec![8.0; 40];
        secs[5] = 0.0;
        secs[6] = 0.0;
        secs[30] = 2.0;
        let mut st = steady(8.0, &secs);
        st.loaded_rtt_ms = Some(400.0);
        st.lost_pct = 10.0;
        let r = recommend(&hw(), Some(&Speed { stability: Some(st), ..wired(10.0) }), &[Twitch], 160, NONE);
        assert!(r.dynamic_bitrate);
        assert!(foresees(&r, "bajó"), "{:?}", r.forecast);
        assert!(foresees(&r, "retardo"), "{:?}", r.forecast);
        assert!(foresees(&r, "live.twitch.tv"), "{:?}", r.forecast);
    }

    #[test]
    fn a_laptop_on_battery_is_warned() {
        let laptop = Hardware { laptop: true, on_battery: true, ..hw() };
        assert!(foresees(&recommend(&laptop, None, &[Twitch], 160, NONE), "cargador"));
        let plugged = Hardware { laptop: true, on_battery: false, ..hw() };
        assert!(!foresees(&recommend(&plugged, None, &[Twitch], 160, NONE), "cargador"));
    }

    #[test]
    fn modest_computers_get_the_light_mode_and_strong_ones_do_not() {
        assert!(!recommend(&hw(), None, &[Twitch], 160, BOTH).light_mode);
        let no_gpu = Hardware { hardware_encoder: None, ..hw() };
        assert!(recommend(&no_gpu, None, &[Twitch], 160, BOTH).light_mode);
        let few_cores = Hardware { cores: 4, ..hw() };
        assert!(recommend(&few_cores, None, &[Twitch], 160, BOTH).light_mode);
        let little_ram = Hardware { ram_gb: 6.0, ..hw() };
        let r = recommend(&little_ram, None, &[Twitch], 160, BOTH);
        assert!(r.light_mode && foresees(&r, "modesto"), "{:?}", r.forecast);
    }

    #[test]
    fn a_game_on_the_same_graphics_card_is_foreseen() {
        assert!(foresees(&recommend(&hw(), None, &[Twitch], 160, BOTH), "juego"));
        assert!(!foresees(&recommend(&hw(), None, &[Twitch], 160, NONE), "juego"));
    }

    fn speed(up: f64) -> Speed {
        Speed { down_mbps: 100.0, up_mbps: up, ping_ms: 20.0, jitter_ms: 3.0, ..Default::default() }
    }

    fn mentions(r: &Recommendation, word: &str) -> bool {
        r.warnings.iter().any(|w| w.to_lowercase().contains(word))
    }

    #[test]
    fn hardware_and_fast_upload_give_1080p60() {
        let r = recommend(&hw(), Some(&speed(50.0)), &[Twitch], 160, BOTH);
        assert_eq!((r.width, r.height, r.fps, r.video_kbps, r.encoder), (1920, 1080, 60, 6000, EncoderKind::H264Hardware));
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(!r.dynamic_bitrate || r.upload_budget_mbps.unwrap() < 1.5 * r.upload_used_mbps);
    }

    #[test]
    fn two_destinations_double_the_cost_and_take_the_lowest_cap() {
        let r = recommend(&hw(), Some(&speed(20.0)), &[Twitch, YouTube], 160, NONE);
        assert_eq!((r.height, r.fps, r.video_kbps), (1080, 60, 6000));
        let expected = 2.0 * (6000.0 + 160.0) * 1.05 / 1000.0;
        assert!((r.upload_used_mbps - expected).abs() < 0.01, "{}", r.upload_used_mbps);
        // Kick admite menos que YouTube: con mucha subida, manda el tope de Kick.
        let r = recommend(&hw(), Some(&speed(500.0)), &[Kick, YouTube], 160, NONE);
        assert!(r.video_kbps <= Kick.max_bitrate_kbps());
    }

    #[test]
    fn slow_upload_steps_down() {
        let r = recommend(&hw(), Some(&speed(5.0)), &[Twitch], 160, BOTH);
        assert!(r.height <= 720, "{r:?}");
        let budget = r.upload_budget_mbps.unwrap();
        assert!((budget - (5.0 * 0.75 - 0.1)).abs() < 0.001);
        assert!(r.upload_used_mbps <= budget + 0.1 + 0.001, "{r:?}");
        assert!(r.dynamic_bitrate, "con poco margen, bitrate dinámico");
    }

    #[test]
    fn tiny_or_failed_upload_warns() {
        for up in [0.5, 0.0] {
            let r = recommend(&hw(), Some(&speed(up)), &[Twitch], 160, NONE);
            assert_eq!((r.width, r.height, r.fps), (854, 480, 30), "{up}");
            assert!(r.video_kbps > 0);
            assert!(mentions(&r, "subida"), "{:?}", r.warnings);
        }
    }

    #[test]
    fn software_encoder_caps_by_cores() {
        let few = Hardware { hardware_encoder: None, cores: 4, ..Default::default() };
        let r = recommend(&few, Some(&speed(50.0)), &[Twitch], 160, NONE);
        assert_eq!((r.height, r.fps, r.encoder), (720, 30, EncoderKind::H264Software));
        assert!(mentions(&r, "procesador"), "{:?}", r.warnings);
        let many = Hardware { hardware_encoder: None, cores: 12, ..Default::default() };
        let r = recommend(&many, Some(&speed(50.0)), &[Twitch], 160, NONE);
        assert_eq!((r.height, r.fps), (720, 60));
    }

    #[test]
    fn no_speed_test_uses_hardware_only() {
        let r = recommend(&hw(), None, &[Twitch], 160, BOTH);
        assert_eq!((r.height, r.fps), (1080, 60));
        assert!(r.upload_budget_mbps.is_none() && r.dynamic_bitrate);
        assert!(mentions(&r, "no se midió"), "{:?}", r.warnings);
        // Sin destinos también se recomienda algo.
        let r = recommend(&hw(), None, &[], 160, NONE);
        assert_eq!(r.height, 1080);
    }

    #[test]
    fn high_ping_warns_for_the_game() {
        let mut s = speed(50.0);
        s.ping_ms = 120.0;
        assert!(mentions(&recommend(&hw(), Some(&s), &[Twitch], 160, BOTH), "juego"));
        assert!(!mentions(&recommend(&hw(), Some(&s), &[Twitch], 160, NONE), "juego"));
    }

    #[test]
    fn slow_download_warns() {
        let mut s = speed(50.0);
        s.down_mbps = 1.2;
        assert!(mentions(&recommend(&hw(), Some(&s), &[Twitch], 160, BOTH), "bajada"));
        assert!(!mentions(&recommend(&hw(), Some(&speed(50.0)), &[Twitch], 160, BOTH), "bajada"));
    }

    #[test]
    fn games_prefer_60_fps_over_1080p30() {
        // Unos 3,8 Mbps de vídeo por copia: caben 1080p30 (mín. 3500) y 720p60 (mín. 3000).
        let r = recommend(&hw(), Some(&speed(5.7)), &[Twitch], 160, BOTH);
        assert_eq!((r.height, r.fps), (720, 60), "{r:?}");
    }

    #[test]
    fn plenty_of_upload_keeps_dynamic_bitrate_off() {
        let r = recommend(&hw(), Some(&speed(100.0)), &[Twitch], 160, NONE);
        assert!(!r.dynamic_bitrate);
    }

    const HD60: (u32, u32, u32) = (1920, 1080, 60);

    #[test]
    fn a_sustained_upload_can_support_720p60_without_spending_the_full_speed_test() {
        let mut seconds = [6.3; 40];
        seconds[5] = 3.0;
        let mut upload = steady(6.3, &seconds);
        let profile = |st: &Stability, platforms: &[Platform]| {
            let speed = Speed { asn: Some(14593), stability: Some(st.clone()), ..wired(7.868) };
            recommend(&hw(), Some(&speed), platforms, 160, BOTH)
        };
        let r = profile(&upload, &[Twitch]);
        assert_eq!((r.width, r.height, r.fps, r.video_kbps), (1280, 720, 60, 4500));
        assert!(r.upload_used_mbps <= 6.3 * 0.8 && r.dynamic_bitrate);
        let both = profile(&upload, &[Twitch, Kick]);
        assert!(both.upload_used_mbps <= 6.3 * 0.8 && both.video_kbps < 3000);
        // El pico de la prueba corta no justifica gastar más si hay pérdidas,
        // pausas, latencia bajo carga, pocos datos o bajones continuados.
        for issue in ["loss", "stall", "latency", "short", "dips"] {
            let mut bad = upload.clone();
            match issue {
                "loss" => bad.lost_pct = 5.0,
                "stall" => bad.per_second_mbps[5] = 0.0,
                "latency" => bad.loaded_rtt_ms = Some(300.0),
                "short" => bad.per_second_mbps.truncate(10),
                _ => bad.per_second_mbps[..12].fill(3.0),
            }
            assert!(profile(&bad, &[Twitch]).video_kbps < 4500, "{issue}");
        }
        upload.per_second_mbps.fill(3.0);
        assert!(profile(&upload, &[Twitch]).video_kbps < 2000);
    }

    #[test]
    fn gaming_profiles_prefer_motion_at_the_next_lower_resolution() {
        let p = auto_plan(HD60, 6000, Some(4000), &[Twitch], 160);
        assert_eq!((p.width, p.height, p.fps, p.video_kbps), (960, 540, 60, 2600));
        let p = auto_plan((1920, 1080, 30), 6000, Some(4000), &[Twitch], 160);
        assert_eq!((p.height, p.fps), (720, 30));
        let p = auto_plan(HD60, 6000, Some(3500), &[Twitch], 160);
        assert_eq!((p.height, p.fps), (720, 30));
    }

    #[test]
    fn gaming_profiles_prioritize_motion_and_budget_per_copy() {
        let profile = |upload| {
            let p = auto_plan(HD60, 6000, Some(upload), &[Twitch, Kick], 160);
            (p.height, p.fps, p.video_kbps)
        };
        assert_eq!(profile(18_000), (1080, 60, 6000));
        assert_eq!(profile(15_110), (720, 60, 4500));
        assert_eq!(profile(7555), (720, 30, 2400));
        assert_eq!(profile(3777), (480, 30, 1100));
        assert_eq!(profile(6553), (720, 30, 2100));
    }

    #[test]
    fn wizard_and_start_share_the_same_policy_for_every_kind_of_content() {
        for content in Content::ALL {
            for share_percent in [50, 60, 65, 75] {
                for kbps in [300, 3500, 4096, 6553, 9000, 15110, 35_000] {
                    let upload = Some(UploadBudget { kbps, share_percent });
                    let act = Activities { game: content == Content::Game, music: false };
                    let destinations = [Twitch, Kick];
                    let rec = recommend_for(&hw(), None, upload, &destinations, 160, act, content);
                    let top = rec.ceiling;
                    let plan = plan_for((top.width, top.height, top.fps), top.video_kbps, upload,
                        &destinations, 2, 160, content, act.game);
                    assert_eq!((rec.width, rec.height, rec.fps, rec.video_kbps),
                        (plan.width, plan.height, plan.fps, plan.video_kbps));
                    assert!(plan.width <= top.width && plan.height <= top.height && plan.fps <= top.fps);
                }
            }
        }
    }

    /// El caso que lo pidió: ~3,5 Mbps de subida a Twitch y Kick a la vez con
    /// un lienzo 1080p60 a 5600 kbps no caben; cada copia baja a lo que entra.
    #[test]
    fn two_destinations_on_a_small_upload_step_down() {
        let p = auto_plan(HD60, 5600, Some(3500), &[Twitch, Kick], 160);
        assert!(p.lowered, "{p:?}");
        assert_eq!((p.width, p.height, p.fps), (854, 480, 30), "{p:?}");
        let used = (p.video_kbps + 160) as f64 * OVERHEAD * 2.0;
        assert!(used <= 3500.0 * HEADROOM + 1.0, "cabe en la subida: {used} {p:?}");
        assert!(p.video_kbps >= 800, "{p:?}");
    }

    #[test]
    fn one_destination_on_the_same_upload_gets_720p() {
        let p = auto_plan(HD60, 5600, Some(3500), &[Kick], 160);
        assert_eq!((p.width, p.height, p.fps), (1280, 720, 30), "{p:?}");
        assert!(p.video_kbps <= 2400 && p.video_kbps >= 2000, "{p:?}");
    }

    #[test]
    fn saved_upload_limits_two_destinations_without_claiming_new_measurement() {
        let r = recommend_with_saved_upload(&hw(), None, Some(3500), &[Twitch, Kick], 160, NONE);
        let unbounded = recommend(&hw(), None, &[Twitch, Kick], 160, NONE);
        assert!(r.video_kbps < unbounded.video_kbps);
        assert!(r.upload_budget_mbps.is_some());
        assert_eq!(r.measured_upload_kbps, None);
        assert!(r.warnings.iter().any(|w| w.contains("guardada") || w.contains("saved")));
    }

    /// Con subida de sobra se emite lo que el usuario eligió, sin pasar del
    /// máximo de la plataforma.
    #[test]
    fn plenty_of_upload_keeps_the_chosen_quality() {
        let p = auto_plan(HD60, 6000, Some(50_000), &[Twitch, YouTube], 160);
        assert!(!p.lowered);
        assert_eq!((p.width, p.height, p.fps, p.video_kbps), (1920, 1080, 60, 6000));
        let p = auto_plan(HD60, 12_000, Some(50_000), &[Kick], 160);
        assert_eq!(p.video_kbps, 8000, "el tope de Kick");
        assert_eq!((p.width, p.height), (1920, 1080));
    }

    /// Sin saber la subida no se adivina: lo elegido (con el tope de la plataforma).
    #[test]
    fn an_unknown_upload_changes_nothing_but_the_platform_cap() {
        let p = auto_plan(HD60, 9000, None, &[Twitch], 160);
        assert!(!p.lowered);
        assert_eq!((p.width, p.height, p.fps, p.video_kbps), (1920, 1080, 60, 8500));
    }

    /// Nunca sube por encima de lo elegido ni de la tasa del lienzo, y respeta
    /// su forma (un lienzo ultraancho sigue siéndolo).
    #[test]
    fn the_plan_never_goes_above_the_canvas() {
        let p = auto_plan((1280, 720, 30), 3000, Some(4500), &[Twitch], 160);
        assert!(p.width <= 1280 && p.fps == 30, "{p:?}");
        let p = auto_plan((2560, 1080, 60), 6000, Some(5000), &[Twitch], 160);
        assert!(p.lowered);
        assert_eq!(p.height, 720, "{p:?}");
        assert_eq!(p.width, 1706, "misma forma, ancho par: {p:?}");
        // 50 fps baja a 25 (un fotograma de cada dos), no a 30.
        let p = auto_plan((1920, 1080, 50), 6000, Some(3000), &[Twitch], 160);
        assert_eq!(p.fps, 25, "{p:?}");
    }

    /// Lo que se emite decide qué se sacrifica: en un juego, la resolución
    /// (60 fps se notan más); en pantalla o charla, los fps (el texto y las
    /// caras necesitan píxeles). Es el caso del directo: ~9 Mbps a dos destinos.
    #[test]
    fn the_content_decides_between_fps_and_sharpness() {
        let plan = |content| {
            let p = auto_plan_for(HD60, 5600, Some(9000), &[Twitch, Kick], 2, 160, content);
            (p.width, p.height, p.fps, p.video_kbps)
        };
        assert_eq!(plan(Content::Game), (1280, 720, 60, 3000));
        assert_eq!(plan(Content::Screen), (1920, 1080, 30, 3000));
        assert_eq!(plan(Content::Talk), (1920, 1080, 30, 3000));
    }

    /// Con poca subida, la pantalla (texto casi quieto, se comprime muy bien)
    /// aguanta 720p; una cámara o un juego necesitan más bits por píxel.
    #[test]
    fn a_small_upload_keeps_720p_for_a_screen_only() {
        let plan = |content| {
            let p = auto_plan_for(HD60, 5600, Some(3500), &[Twitch, Kick], 2, 160, content);
            (p.height, p.fps)
        };
        assert_eq!(plan(Content::Screen), (720, 30));
        assert_eq!(plan(Content::Talk), (480, 30));
        assert_eq!(plan(Content::Game), (480, 30));
    }

    /// Con subida de sobra el contenido no cambia nada: lo elegido.
    #[test]
    fn plenty_of_upload_ignores_the_content() {
        for content in Content::ALL {
            let p = auto_plan_for(HD60, 6000, Some(50_000), &[Twitch], 1, 160, content);
            assert!(!p.lowered, "{content:?}");
            assert_eq!((p.width, p.height, p.fps), (1920, 1080, 60));
        }
    }

    /// Aunque no quepa ni lo más bajo, se emite: a 480p con lo que haya.
    #[test]
    fn a_tiny_upload_still_streams_at_the_lowest_step() {
        let p = auto_plan(HD60, 6000, Some(600), &[Twitch, Kick], 160);
        assert_eq!((p.height, p.fps), (480, 30), "{p:?}");
        assert_eq!(p.video_kbps, FLOOR_KBPS, "{p:?}");
    }
}
