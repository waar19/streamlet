//! Asistente de configuración: se abre solo en una instalación nueva y desde
//! Ajustes. Tres pasos: el equipo, la conexión (prueba de velocidad y lo que
//! se hace a la vez) y la recomendación, que sólo se aplica al pulsar
//! «Aplicar».

use super::main_view::MainView;
use super::twitch::status_box;
use super::{AppIcon, palette};
use crate::config::{Config, Content, Platform, RecordQuality};
use crate::i18n::tr;
use crate::setup::recommend::{self, Activities, Hardware, Recommendation, Speed, UploadBudget};
use crate::setup::speed::Progress;
use crate::setup::system::SystemInfo;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::collections::HashSet;

const STEPS: usize = 3;

#[derive(Clone, Debug, PartialEq)]
enum TestState {
    Idle,
    Running(Progress),
    Done(Speed),
    Failed(String),
}

pub struct SetupWizard {
    main: WeakEntity<MainView>,
    step: usize,
    system: Option<SystemInfo>,
    test: TestState,
    stop: Option<Arc<AtomicBool>>,
    activities: Activities,
    content: Content,
    record_only: bool,
    selected_destinations: HashSet<u64>,
    /// Resultado de «Aplicar».
    applied: Option<Result<(), String>>,
    /// Cambia con cada prueba: lo que llegue de una anterior se descarta.
    run: u64,
    #[cfg(test)]
    live: bool,
}

/// Abre el asistente y devuelve su entidad.
pub fn open(main: WeakEntity<MainView>, window: &mut Window, cx: &mut App) -> Entity<SetupWizard> {
    let wizard = cx.new(|cx| SetupWizard::new(main, cx));
    // Cacheado: la capa de diálogos se rehace con cada frame del preview.
    let body = cx.new(|_| super::measured::Measured::new(wizard.clone()));
    window.open_dialog(cx, move |dialog, _, cx| dialog.w(px(580.)).child(super::measured::Measured::element(&body, cx)));
    wizard
}

/// Aplica la recomendación a la configuración. En directo o grabando no
/// cambia nada (como Ajustes → Vídeo).
pub fn apply_recommendation(config: &mut Config, rec: &Recommendation, live: bool) -> Result<(), String> {
    if live {
        return Err(tr(
            "Detén la emisión y la grabación para aplicar estos ajustes.",
            "Stop streaming and recording to apply these settings.",
        )
        .into());
    }
    // El plan de salida se vuelve a evaluar en cada arranque. Con el modo
    // manual se aplica literalmente el perfil que el usuario acaba de aceptar.
    let (width, height, fps, kbps) = if config.output.auto_quality {
        let max = rec.ceiling;
        (max.width, max.height, max.fps, max.video_kbps)
    } else {
        (rec.width, rec.height, rec.fps, rec.video_kbps)
    };
    config.resize_main_canvas(width, height);
    config.video.fps = fps;
    config.output.video_bitrate_kbps = kbps;
    config.output.content = rec.content;
    // La recomendación cuenta cada destino como una copia del principal: el
    // vertical no puede pasar de ese bitrate sin salirse de la subida medida.
    config.vertical.bitrate_kbps = config.vertical.bitrate_kbps.min(kbps);
    config.output.encoder = rec.encoder;
    if let Some(kbps) = rec.measured_upload_kbps {
        config.network.record_measurement(kbps, rec.share_percent);
    }
    // Se recomienda activarlo con poco margen, pero nunca se apaga: es la red
    // de seguridad si la conexión empeora.
    config.output.dynamic_bitrate |= rec.dynamic_bitrate;
    // Lo mismo: se enciende en equipos justos; si ya estaba, no se apaga.
    config.video.light_mode |= rec.light_mode;
    Ok(())
}

impl SetupWizard {
    fn new(main: WeakEntity<MainView>, cx: &mut Context<Self>) -> Self {
        let content = main.upgrade().map_or(Content::Game, |m| m.read(cx).config.output.content);
        let selected_destinations: HashSet<u64> = main.upgrade().map(|m| {
            m.read(cx).config.destinations.iter()
                .filter(|d| d.enabled && d.is_configured())
                .map(|d| d.id).collect()
        }).unwrap_or_default();
        // Las pruebas no prueban la GPU de verdad: usan `fake_system`.
        #[cfg(not(test))]
        cx.spawn(async move |this, cx| {
            let info = super::twitch::blocking(|| Ok(crate::setup::system::detect())).await;
            this.update(cx, |this, cx| this.on_detected(info.map_err(|e| format!("{e:#}")), cx)).ok();
        })
        .detach();
        #[cfg(test)]
        let _ = cx;
        Self {
            main,
            step: 0,
            system: None,
            test: TestState::Idle,
            stop: None,
            content,
            activities: Activities { game: content == Content::Game, music: true },
            record_only: false,
            selected_destinations,
            applied: None,
            run: 0,
            #[cfg(test)]
            live: false,
        }
    }

    /// Termina la revisión del equipo. Si falla, se sigue con lo prudente
    /// (sin codificador por hardware) y se dice.
    pub fn on_detected(&mut self, info: Result<SystemInfo, String>, cx: &mut Context<Self>) {
        self.system = Some(info.unwrap_or_else(|error| {
            log::warn!("Asistente: no se pudo revisar el equipo: {error}");
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
            SystemInfo {
                os: std::env::consts::OS.into(),
                cpu: tr("Procesador", "Processor").into(),
                cores: (threads / 2).max(1),
                threads,
                notes: vec![trf!(
                    "No se pudo revisar el equipo ({error}): la recomendación es prudente.",
                    "Couldn't check the computer ({error}): the recommendation is cautious."
                )],
                ..Default::default()
            }
        }));
        cx.notify();
    }

    #[cfg(test)]
    pub fn fake_live(&mut self, live: bool) {
        self.live = live;
    }

    #[cfg(test)]
    pub fn measuring(&self) -> bool {
        matches!(self.test, TestState::Running(_))
    }

    /// Emitiendo o grabando: no se mide (la prueba competiría con el directo).
    fn is_live(&self, cx: &App) -> bool {
        #[cfg(test)]
        if self.live {
            return true;
        }
        self.main.upgrade().is_some_and(|m| m.read(cx).is_live())
    }

    /// Para la prueba en curso, si hay.
    fn stop_test(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        self.run += 1;
        if matches!(self.test, TestState::Running(_)) {
            self.test = TestState::Idle;
        }
    }

    #[cfg(test)]
    pub fn fake_system(&mut self, info: SystemInfo, cx: &mut Context<Self>) {
        self.system = Some(info);
        cx.notify();
    }

    pub fn set_step(&mut self, step: usize, cx: &mut Context<Self>) {
        self.step = step.min(STEPS - 1);
        self.applied = None;
        cx.notify();
    }

    fn hardware(&self) -> Hardware {
        match &self.system {
            Some(info) => info.hardware(),
            // Aún detectando: lo prudente (sin GPU) con los hilos que haya.
            None => Hardware { hardware_encoder: None, cores: std::thread::available_parallelism().map_or(4, |n| n.get()), ..Default::default() },
        }
    }

    fn speed(&self) -> Option<&Speed> {
        match &self.test {
            TestState::Done(speed) => Some(speed),
            _ => None,
        }
    }

    fn destinations(&self, cx: &App) -> Vec<Platform> {
        if self.record_only { return Vec::new(); }
        self.main
            .upgrade()
            .map(|m| m.read(cx).config.destinations.iter()
                .filter(|d| self.selected_destinations.contains(&d.id))
                .map(|d| d.platform).collect())
            .unwrap_or_default()
    }

    /// El servidor del primer destino activo con una URL válida: la latencia
    /// se mide contra él (es por donde irá el directo).
    fn probe_target(&self, cx: &App) -> crate::setup::speed::ProbeTarget {
        if self.record_only { return None; }
        let main = self.main.upgrade()?;
        let config = &main.read(cx).config;
        config
            .destinations
            .iter()
            .filter(|d| self.selected_destinations.contains(&d.id))
            .find_map(|d| crate::engine::rtmp::parse_url(d.server.trim()).ok())
            .map(|url| (url.host, url.port))
    }

    pub fn recommendation(&self, cx: &App) -> Recommendation {
        let audio = self.main.upgrade().map_or(160, |m| m.read(cx).config.output.audio_bitrate_kbps);
        let mut ids: Vec<_> = self.selected_destinations.iter().copied().collect();
        ids.sort_unstable();
        let speed = if self.record_only { None } else { self.speed() };
        let budget = self.main.upgrade().and_then(|m| {
            let network = &m.read(cx).config.network;
            let kbps = network.planned_upload(&ids, speed.map(recommend::sustained_upload_kbps))?;
            let share_percent = speed.map_or_else(|| network.share_percent(), recommend::share_percent);
            Some(UploadBudget { kbps, share_percent })
        });
        if self.record_only {
            return recommend::recommend(&self.hardware(), None, &[], audio, self.activities);
        }
        recommend::recommend_for(&self.hardware(), speed, budget, &self.destinations(cx), audio, self.activities, self.content)
    }

    pub fn start_test(&mut self, cx: &mut Context<Self>) {
        if self.record_only || self.is_live(cx) {
            return;
        }
        self.stop_test();
        let run = self.run;
        self.test = TestState::Running(Progress::Ping);
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = Some(stop.clone());
        let (tx, rx) = async_channel::bounded(64);
        let probe = self.probe_target(cx);
        // Las pruebas no abren conexiones: el avance llega por `on_progress`.
        #[cfg(not(test))]
        if let Err(e) = std::thread::Builder::new().name("speed-test".into()).spawn(move || crate::setup::speed::run(tx, stop, probe)) {
            self.test = TestState::Failed(e.to_string());
        }
        #[cfg(test)]
        drop((tx, stop, probe));
        cx.spawn(async move |this, cx| {
            while let Ok(progress) = rx.recv().await {
                let alive = this
                    .update(cx, |this, cx| {
                        if this.run != run {
                            return false;
                        }
                        this.on_progress(progress, cx);
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub fn on_progress(&mut self, progress: Progress, cx: &mut Context<Self>) {
        if matches!(progress, Progress::Done(_) | Progress::Failed(_)) {
            // La recomendación cambia: lo aplicado antes ya no es esto.
            self.applied = None;
        }
        self.test = match progress {
            Progress::Done(speed) => TestState::Done(speed),
            Progress::Failed(error) => TestState::Failed(error),
            other => TestState::Running(other),
        };
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let rec = self.recommendation(cx);
        let record_only = self.record_only;
        let selected = self.selected_destinations.clone();
        let Some(main) = self.main.upgrade() else { return };
        let result = main.update(cx, |m, cx| {
            let live = m.is_live();
            let before = (m.config.video.width, m.config.video.height, m.config.video.fps);
            let result = if live {
                Err(tr("Detén la emisión y la grabación para aplicar estos ajustes.", "Stop streaming and recording to apply these settings.").into())
            } else if record_only {
                m.config.resize_main_canvas(rec.width, rec.height);
                m.config.video.fps = rec.fps;
                if m.config.output.record_quality == RecordQuality::SameAsStream {
                    m.config.output.record_quality = RecordQuality::High;
                }
                for d in &mut m.config.destinations { d.enabled = false; }
                Ok(())
            } else {
                let result = apply_recommendation(&mut m.config, &rec, false);
                if result.is_ok() {
                    for d in &mut m.config.destinations { d.enabled = d.is_configured() && selected.contains(&d.id); }
                }
                result
            };
            if result.is_ok() {
                let destinations = m.config.destinations.iter().filter(|d| d.enabled).map(|d| d.platform.label()).collect::<Vec<_>>().join(" + ");
                log::info!(
                    "Asistente aplicado: uso={}, destinos={}, lienzo={}×{}@{} → {}×{}@{}, vídeo={} kbps, subida={} kbps",
                    if record_only { "solo grabar" } else { "emitir" },
                    destinations,
                    before.0, before.1, before.2,
                    m.config.video.width, m.config.video.height, m.config.video.fps,
                    m.config.output.video_bitrate_kbps,
                    m.config.saved_upload().unwrap_or(0),
                );
                m.video_changed(cx);
                if before.0 != m.config.video.width || before.1 != m.config.video.height {
                    m.scene_changed(cx);
                }
                m.settings_changed(cx);
            }
            result
        });
        self.applied = Some(result);
        cx.notify();
    }
}

impl Drop for SetupWizard {
    fn drop(&mut self) {
        if let Some(stop) = &self.stop {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

fn row(label: &'static str, value: impl Into<SharedString>, cx: &App) -> Div {
    h_flex()
        .gap_3()
        .items_start()
        .child(div().w(px(150.)).flex_none().text_sm().text_color(cx.theme().muted_foreground).child(label))
        .child(div().flex_1().min_w_0().text_sm().child(value.into()))
}

fn explained_row(label: &'static str, value: impl Into<SharedString>, help: &'static str, cx: &App) -> Div {
    v_flex()
        .gap_0p5()
        .child(row(label, value, cx))
        .child(div().text_xs().text_color(cx.theme().muted_foreground).child(help))
}

/// El resultado de la prueba en pocas líneas: velocidad, cómo se conecta y
/// lo que aguantó a ritmo de directo.
fn speed_summary(s: &Speed) -> String {
    let mut lines = vec![trf!(
        "Subida {:.1} Mbps · bajada {:.1} Mbps · ping {:.0} ms (variación {:.0} ms)",
        "Upload {:.1} Mbps · download {:.1} Mbps · ping {:.0} ms (jitter {:.0} ms)",
        s.up_mbps,
        s.down_mbps,
        s.ping_ms,
        s.jitter_ms
    )];
    let link = match s.satellite() {
        Some(name) => trf!("{} · satélite ({name})", "{} · satellite ({name})", s.link.label()),
        None => s.link.label().to_string(),
    };
    lines.push(trf!("Conexión: {link}", "Connection: {link}"));
    if let Some(st) = &s.stability {
        let rtt = match (st.idle_rtt_ms, st.loaded_rtt_ms) {
            (Some(idle), Some(loaded)) => trf!(
                " · retardo a {} {:.0} → {:.0} ms con carga",
                " · delay to {} {:.0} → {:.0} ms under load",
                st.probe_host,
                idle,
                loaded
            ),
            _ => String::new(),
        };
        lines.push(trf!(
            "A ritmo de directo ({:.1} Mbps): sostuvo {:.1}, el peor segundo {:.1}{rtt}",
            "At stream pace ({:.1} Mbps): held {:.1}, worst second {:.1}{rtt}",
            st.pace_mbps,
            st.median_mbps(),
            st.worst_mbps()
        ));
    }
    lines.join("\n")
}

fn resolution(width: u32, height: u32, fps: u32) -> String {
    format!("{width}×{height} · {fps} fps")
}

impl SetupWizard {
    fn hardware_step(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let Some(info) = &self.system else {
            return v_flex().child(div().text_sm().text_color(muted).child(tr("Revisando tu equipo…", "Checking your computer…")));
        };
        let os = match &info.session {
            Some(session) => format!("{} · {session}", info.os),
            None => info.os.clone(),
        };
        let cpu = if info.threads > info.cores {
            trf!("{} · {} núcleos, {} hilos", "{} · {} cores, {} threads", info.cpu, info.cores, info.threads)
        } else {
            trf!("{} · {} núcleos", "{} · {} cores", info.cpu, info.cores)
        };
        let encoder = info.encoder.clone().unwrap_or_else(|| tr("Procesador (x264): no hay codificador por hardware", "Processor (x264): no hardware encoder").into());
        let destinations: Vec<_> = self.main.upgrade().map(|m| m.read(cx).config.destinations.iter()
            .filter(|d| d.platform != Platform::Custom || d.is_configured())
            .map(|d| (d.id, d.name.clone(), d.platform, d.is_configured()))
            .collect()).unwrap_or_default();
        v_flex()
            .gap_2()
            .child(row(tr("Sistema", "System"), os, cx))
            .child(row(tr("Procesador", "Processor"), cpu, cx))
            .child(row(tr("Memoria", "Memory"), format!("{:.1} GB", info.ram_gb), cx))
            .children(info.gpus.iter().map(|gpu| row(tr("Tarjeta gráfica", "Graphics card"), format!("{} · {}", gpu.name, gpu.encoders), cx)))
            .child(row(tr("Codificará con", "Will encode with"), encoder, cx))
            .children(info.notes.iter().map(|note| {
                status_box(palette::warn(), cx).child(div().flex_1().min_w_0().text_xs().child(note.clone()))
            }))
            .child(div().pt_2().text_sm().font_medium().child(tr("¿Para qué usarás Streamlet?", "How will you use Streamlet?")))
            .child(Switch::new("setup-record-only").small()
                .label(tr("Solo grabar", "Record only"))
                .checked(self.record_only)
                .on_change(cx.listener(|this, on: &bool, _, cx| {
                    this.stop_test();
                    this.test = TestState::Idle;
                    this.applied = None;
                    this.record_only = *on;
                    cx.notify();
                })))
            .when(!self.record_only, |el| {
                el.child(div().text_sm().font_medium().child(tr("¿Dónde quieres emitir?", "Where do you want to stream?")))
                    .child(div().text_xs().text_color(muted).child(tr(
                        "Puedes elegir plataformas antes de conectarlas. Si no eliges ninguna, se calcula la calidad para un solo destino.",
                        "Choose platforms before connecting them. If you leave them unselected, the recommendation assumes one destination.",
                    )))
                    .children(destinations.into_iter().map(|(id, name, platform, configured)| {
                        let label = if name == platform.label() { name } else { format!("{} · {name}", platform.label()) };
                        let label = if configured { label } else {
                            format!("{label} · {}", tr("Por configurar", "Setup pending"))
                        };
                        Switch::new(format!("setup-destination-{id}"))
                            .small()
                            .label(label)
                            .checked(self.selected_destinations.contains(&id))
                            .on_change(cx.listener(move |this, on: &bool, _, cx| {
                                this.stop_test();
                                this.test = TestState::Idle;
                                this.applied = None;
                                if *on { this.selected_destinations.insert(id); } else { this.selected_destinations.remove(&id); }
                                cx.notify();
                            }))
                    }))
            })
    }

    fn connection_step(&self, cx: &mut Context<Self>) -> Div {
        if self.record_only {
            return v_flex().gap_2().child(div().text_sm().child(tr(
                "Para grabar en este equipo no hace falta medir la subida. La recomendación usa el hardware detectado; la calidad del archivo no depende de Twitch ni de Kick.",
                "Recording on this computer does not need an upload test. The recommendation uses the detected hardware; file quality does not depend on Twitch or Kick.",
            )));
        }
        let muted = cx.theme().muted_foreground;
        let running = matches!(self.test, TestState::Running(_));
        let live = self.is_live(cx);
        let status: Option<(Hsla, String, &'static str)> = match &self.test {
            TestState::Idle => None,
            TestState::Running(Progress::Ping) => Some((muted, tr("Midiendo el ping…", "Measuring ping…").into(), "setup-speed-running")),
            TestState::Running(Progress::Download(m)) => {
                Some((muted, trf!("Midiendo la bajada… {m:.1} Mbps", "Measuring download… {m:.1} Mbps"), "setup-speed-running"))
            }
            TestState::Running(Progress::Upload(m)) => {
                Some((muted, trf!("Midiendo la subida… {m:.1} Mbps", "Measuring upload… {m:.1} Mbps"), "setup-speed-running"))
            }
            TestState::Running(Progress::Stability { secs, total, mbps }) => Some((
                muted,
                trf!(
                    "Probando la estabilidad, como en un directo… {secs} de {total} s · {mbps:.1} Mbps",
                    "Testing stability, like a stream… {secs} of {total} s · {mbps:.1} Mbps"
                ),
                "setup-speed-running",
            )),
            TestState::Running(_) => Some((muted, tr("Midiendo…", "Measuring…").into(), "setup-speed-running")),
            TestState::Done(s) => Some((palette::ok(), speed_summary(s), "setup-speed-result")),
            TestState::Failed(error) => Some((palette::live(), error.clone(), "setup-speed-error")),
        };
        let activity = |id: &'static str, label: &'static str, on: bool, set: fn(&mut Activities, bool), cx: &mut Context<Self>| {
            Switch::new(id).small().label(label).checked(on).on_change(cx.listener(move |this, on: &bool, _, cx| {
                set(&mut this.activities, *on);
                this.applied = None;
                cx.notify();
            }))
        };
        v_flex()
            .gap_3()
            .child(div().text_sm().text_color(muted).child(tr(
                "Mide tu subida y bajada con Cloudflare y comprueba la estabilidad durante 40 s de subida sostenida. Si elegiste un destino con servidor, también mide la latencia hasta allí. La prueba tarda alrededor de un minuto y funciona sin escenas ni claves de emisión.",
                "Measures upload and download with Cloudflare and checks stability during 40 seconds of sustained upload. If you selected a destination with a server, it also checks latency to that server. The test takes about a minute and works without scenes or stream keys.",
            )))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(div().text_sm().font_medium().child(tr("¿Qué vas a emitir?", "What will you stream?")))
                    .child(h_flex().flex_wrap().gap_2().children([
                        ("setup-game", Content::Game, tr("Juego", "Gaming")),
                        ("setup-screen", Content::Screen, tr("Pantalla", "Screen")),
                        ("setup-talk", Content::Talk, tr("Charla", "Talk")),
                    ].into_iter().map(|(id, content, label)| {
                        let button = Button::new(id).small().label(label);
                        let button = if self.content == content { button.primary() } else { button.outline() };
                        div().debug_selector(move || id.into()).child(button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.content = content;
                            this.activities.game = content == Content::Game;
                            this.applied = None;
                            cx.notify();
                        })))
                    })))
                    .child(div().text_xs().text_color(muted).child(match self.content {
                        Content::Game => tr("Priorizamos la fluidez del movimiento y reservamos subida para el juego.", "We favor smooth motion and leave upload capacity for the game."),
                        Content::Screen => tr("Priorizamos que el texto se lea bien, incluso con menos imágenes por segundo.", "We prioritize readable text, even at lower frame rates."),
                        Content::Talk => tr("Priorizamos el detalle de los rostros a 30 fps.", "We prioritize facial detail at 30 fps."),
                    }))
                    .child(activity("setup-music", tr("Escucho música (Spotify…)", "Listen to music (Spotify…)"), self.activities.music, |a, on| a.music = on, cx)),
            )
            .child(
                h_flex().child(
                    div().debug_selector(|| "setup-speed-start".into()).child(
                        Button::new("setup-speed-start")
                            .outline()
                            .small()
                            .loading(running)
                            .disabled(live)
                            .label(match self.test {
                                TestState::Idle => tr("Medir mi conexión", "Measure my connection"),
                                _ => tr("Volver a medir", "Measure again"),
                            })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start_test(cx))),
                    ),
                ),
            )
            .when(live, |el| {
                el.child(status_box(palette::warn(), cx).debug_selector(|| "setup-speed-live".into()).child(div().flex_1().min_w_0().text_sm().child(tr(
                    "Estás emitiendo o grabando: la prueba competiría con el directo y mediría de menos. Mide cuando termines.",
                    "You're streaming or recording: the test would compete with the stream and under-measure. Measure when you're done.",
                ))))
            })
            .when_some(status, |el, (color, text, selector)| {
                el.child(
                    status_box(color, cx)
                        .debug_selector(move || selector.into())
                        .child(div().debug_selector(move || format!("{selector}-text")).flex_1().min_w_0().text_sm().child(text)),
                )
            })
            .when(!running && !matches!(self.test, TestState::Done(_)), |el| {
                el.child(div().text_xs().text_color(muted).child(tr(
                    "Puedes seguir sin medir. Si tienes una subida guardada, se usará para estimar la calidad.",
                    "You can continue without measuring. If a saved upload speed is available, it will be used to estimate quality.",
                )))
            })
    }

    fn recommendation_step(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        if self.system.is_none() {
            return v_flex().child(
                status_box(muted, cx)
                    .debug_selector(|| "setup-checking".into())
                    .child(div().flex_1().min_w_0().text_sm().child(tr("Aún revisando tu equipo: un momento…", "Still checking your computer: one moment…"))),
            );
        }
        let rec = self.recommendation(cx);
        let automatic = !self.record_only && self.main.upgrade().is_some_and(|m| m.read(cx).config.output.auto_quality);
        let (current, current_kbps, current_encoder, dynamic_bitrate, light_mode) = self.main.upgrade().map_or_else(Default::default, |m| {
            let c = &m.read(cx).config;
            (
                resolution(c.video.width, c.video.height, c.video.fps),
                c.output.video_bitrate_kbps,
                c.output.encoder.label().to_string(),
                c.output.dynamic_bitrate,
                c.video.light_mode,
            )
        });
        let destinations = self.destinations(cx);
        let dests = destinations.len();
        let pending = if self.record_only {
            None
        } else {
            self.main.upgrade().and_then(|m| {
                m.read(cx).config.destinations.iter()
                    .find(|d| self.selected_destinations.contains(&d.id) && !d.is_configured())
                    .map(|d| d.id)
            })
        };
        let change = |now: String, then: String| if now == then { then } else { format!("{now}  →  {then}") };
        let usage = match rec.upload_budget_mbps {
            Some(budget) => trf!(
                "Usarás {:.1} de {:.1} Mbps de subida disponibles ({} destino(s), con margen).",
                "You'll use {:.1} of {:.1} Mbps of available upload ({} destination(s), with headroom).",
                rec.upload_used_mbps,
                budget + if self.activities.game { recommend::GAME_UP_MBPS } else { 0.0 },
                dests.max(1)
            ),
            None => trf!(
                "Ocupará unos {:.1} Mbps de subida ({} destino(s)).",
                "It will take about {:.1} Mbps of upload ({} destination(s)).",
                rec.upload_used_mbps,
                dests.max(1)
            ),
        };
        let applied = self.applied.clone();
        v_flex()
            .gap_2()
            .child(row(tr("Uso", "Use"), if self.record_only {
                tr("Solo grabar", "Record only").into()
            } else if destinations.is_empty() {
                tr("Emitir a un destino", "Stream to one destination").into()
            } else {
                destinations.iter().map(|p| p.label()).collect::<Vec<_>>().join(" + ")
            }, cx))
            .when(pending.is_some(), |el| el.child(div().text_xs().text_color(muted).child(tr(
                "Completa la conexión o añade la clave en Ajustes → Emisión antes de salir en directo.",
                "Connect your account or add the stream key in Settings → Stream before going live.",
            ))))
            .when(automatic, |el| el.child(div().text_xs().text_color(muted).child(trf!(
                "Inicio estimado para {}. Streamlet conserva un lienzo de {}p{} y un límite de {} kbps para recuperar calidad cuando mejore la conexión.",
                "Estimated start for {}. A {}p{} canvas and a {} kbps limit leave room for recovery when the connection improves.",
                rec.content.label(), rec.ceiling.height, rec.ceiling.fps, rec.ceiling.video_kbps
            ))))
            .child(explained_row(
                tr("Resolución y fluidez", "Resolution and frame rate"),
                change(current, resolution(rec.width, rec.height, rec.fps)),
                tr(
                    "La resolución determina cuánto detalle se ve. Los fps indican cuántas imágenes se muestran por segundo. 60 fps hace más fluido el movimiento y exige más al equipo.",
                    "Resolution determines how much detail you see. FPS means frames per second. At 60 fps motion is smoother and your computer does more work.",
                ), cx,
            ))
            .when(self.record_only, |el| el.child(row(tr("Calidad de grabación", "Recording quality"), self.main.upgrade().map_or(RecordQuality::High, |m| {
                let quality = m.read(cx).config.output.record_quality;
                if quality == RecordQuality::SameAsStream { RecordQuality::High } else { quality }
            }).label().to_string(), cx)))
            .when(!self.record_only, |el| el.child(explained_row(
                tr("Bitrate de vídeo", "Video bitrate"),
                change(format!("{current_kbps} kbps"), format!("{} kbps", rec.video_kbps)),
                tr(
                    "Es la cantidad de datos de vídeo que envías por segundo a cada destino. Más datos pueden mejorar la imagen y necesitan más velocidad de subida.",
                    "This is how much video data you send each second to each destination. More data can improve the picture and needs more upload speed.",
                ),
                cx,
            )))
            .when(!self.record_only, |el| el.child(explained_row(
                tr("Codificador", "Encoder"),
                change(current_encoder, rec.encoder.label().to_string()),
                super::settings::encoder_help(),
                cx,
            )))
            .when(!self.record_only, |el| el.child(explained_row(
                tr("Bitrate dinámico", "Dynamic bitrate"),
                if dynamic_bitrate || rec.dynamic_bitrate { tr("Activado", "On") } else { tr("Desactivado", "Off") },
                super::settings::dynamic_bitrate_help(),
                cx,
            )))
            .child(explained_row(
                tr("Equipo modesto", "Modest computer"),
                if light_mode || (!self.record_only && rec.light_mode) { tr("Activado", "On") } else { tr("Desactivado", "Off") },
                super::settings::light_mode_help(),
                cx,
            ))
            .when(!self.record_only, |el| el.child(div().pt_1().text_sm().text_color(muted).child(usage)))
            .children(rec.warnings.iter().map(|w| status_box(palette::warn(), cx).child(div().flex_1().min_w_0().text_xs().child(w.clone()))))
            .when(!self.record_only && !rec.forecast.is_empty(), |el| {
                el.child(
                    v_flex()
                        .debug_selector(|| "setup-forecast".into())
                        .gap_1p5()
                        .pt_1()
                        .child(div().text_sm().font_medium().child(tr("Qué esperar en directo", "What to expect live")))
                        .children(rec.forecast.iter().map(|f| status_box(muted, cx).child(div().flex_1().min_w_0().text_xs().child(f.clone())))),
                )
            })
            .when_some(applied, |el, result| match result {
                Ok(()) => el
                    .child(status_box(palette::ok(), cx).debug_selector(|| "setup-applied".into())
                        .child(div().flex_1().min_w_0().text_sm().child(tr("Listo: ajustes aplicados.", "Done: settings applied."))))
                    .when_some(pending, |el, id| el.child(
                        Button::new("setup-configure-destination").outline().small()
                            .label(tr("Configurar destino", "Set up destination"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                let Some(main) = this.main.upgrade() else { return };
                                window.close_dialog(cx);
                                main.update(cx, |m, cx| super::settings::open_destination(m, id, window, cx));
                            })),
                    )),
                Err(error) => el.child(status_box(palette::live(), cx).debug_selector(|| "setup-apply-error".into()).child(div().flex_1().min_w_0().text_sm().child(error))),
            })
    }
}

/// Alto que ocupan, fuera del contenido, el título, los botones y los
/// márgenes del diálogo y de la ventana.
const BODY_RESERVED: f32 = 260.;

impl Render for SetupWizard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        // El contenido se desplaza si no cabe: el título y los botones siempre
        // se ven, también en la ventana mínima con el zoom al máximo.
        let body_max = (window.viewport_size().height - px(BODY_RESERVED)).max(px(160.));
        let (title, body) = match self.step {
            0 => (tr("Tu equipo y destinos", "Your computer and destinations"), self.hardware_step(cx)),
            1 => (if self.record_only { tr("Grabación", "Recording") } else { tr("Tu conexión", "Your connection") }, self.connection_step(cx)),
            _ => (tr("Lo que te recomendamos", "What we recommend"), self.recommendation_step(cx)),
        };
        let step = self.step;
        let selector: &'static str = ["setup-step-0", "setup-step-1", "setup-step-2"][step];
        let next = |label: &'static str| {
            div().debug_selector(|| "setup-next".into()).child(
                Button::new("setup-next").primary().small().label(label).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    // Seguir sin medir para la prueba: si no, el resultado
                    // cambiaría la recomendación por detrás.
                    if !matches!(this.test, TestState::Done(_)) {
                        this.stop_test();
                    }
                    this.set_step(step + 1, cx)
                })),
            )
        };
        let footer = h_flex()
            .gap_2()
            .pt_2()
            .when(step > 0, |el| {
                el.child(div().debug_selector(|| "setup-back".into()).child(
                    Button::new("setup-back").ghost().small().label(tr("Atrás", "Back")).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_step(step - 1, cx)
                    })),
                ))
            })
            .child(div().flex_1())
            .child(
                Button::new("setup-close")
                    .ghost()
                    .small()
                    .label(if step + 1 == STEPS { tr("Dejar como está", "Keep my settings") } else { tr("Ahora no", "Not now") })
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .map(|el| match step {
                0 => el.child(next(tr("Siguiente", "Next"))),
                1 => el.child(next(if matches!(self.test, TestState::Done(_)) {
                    tr("Ver la recomendación", "See the recommendation")
                } else {
                    tr("Seguir sin medir", "Continue without measuring")
                })),
                _ if self.system.is_none() => {
                    el.child(Button::new("setup-apply-wait").primary().small().loading(true).label(tr("Aplicar", "Apply")))
                }
                _ => el.child(
                    div().debug_selector(|| "setup-apply".into()).child(
                        Button::new("setup-apply")
                            .primary()
                            .small()
                            .icon(AppIcon::Wrench.icon())
                            .label(tr("Aplicar", "Apply"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.apply(cx))),
                    ),
                ),
            });
        v_flex()
            .gap_4()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(div().text_xs().text_color(muted).child(trf!(
                        "Asistente de configuración · paso {} de {}",
                        "Setup assistant · step {} of {}",
                        step + 1,
                        STEPS
                    )))
                    .child(div().debug_selector(move || selector.into()).text_lg().font_semibold().child(title)),
            )
            .child(v_flex().max_h(body_max).overflow_y_scrollbar().child(body))
            .child(footer)
    }
}
