//! Avisos de actualización: «Hay una versión nueva» → descarga → «Reiniciar y
//! actualizar». Nunca en directo ni grabando: el aviso espera a que termines,
//! y el botón de instalar no hace nada mientras tanto. Ver `crate::update`.

use crate::i18n::tr;
use crate::update::{self, Release, Version};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::Sizable as _;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// La primera consulta, cuando la app ya ha arrancado; después, cada 6 horas.
const FIRST_CHECK: Duration = Duration::from_secs(20);
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, Debug, Default)]
enum Phase {
    #[default]
    Idle,
    Available(Release),
    Downloading(Release),
    Ready(Release, PathBuf),
    Failed(Release, String),
}

#[derive(Default)]
struct Shared {
    phase: Mutex<Phase>,
    /// En directo o grabando (lo pone `tick`): ni se instala ni se avisa.
    live: AtomicBool,
}

pub struct Updater {
    shared: Arc<Shared>,
    /// Versión de la que ya se avisó (para no repetirlo cada 6 horas).
    announced: Option<Version>,
    ready_announced: bool,
}

impl Updater {
    pub fn start() -> Self {
        let shared = Arc::new(Shared::default());
        if update::supported() {
            let weak = Arc::downgrade(&shared);
            ::platform::process::spawn_detached("midulive-update-check", move || {
                std::thread::sleep(FIRST_CHECK);
                while let Some(shared) = weak.upgrade() {
                    match update::check() {
                        Ok(Some(release)) => {
                            log::info!("Hay una versión nueva: {} ({})", release.version_text(), release.page);
                            let mut phase = shared.phase.lock();
                            // Una descarga en curso o lista no se pisa.
                            if matches!(*phase, Phase::Idle | Phase::Available(_) | Phase::Failed(..)) {
                                *phase = Phase::Available(release);
                            }
                        }
                        Ok(None) => {}
                        Err(e) => log::info!("No se pudo buscar actualizaciones: {e:#}"),
                    }
                    drop(shared);
                    std::thread::sleep(EVERY);
                }
            });
        }
        Self { shared, announced: None, ready_announced: false }
    }

    /// Cada segundo: el aviso que toque mostrar, si lo hay.
    pub fn tick(&mut self, live: bool) -> Option<Notification> {
        self.shared.live.store(live, Ordering::Relaxed);
        if live {
            return None;
        }
        let phase = self.shared.phase.lock().clone();
        match phase {
            Phase::Available(release) if self.announced != Some(release.version) => {
                self.announced = Some(release.version);
                Some(available_notification(&release, &self.shared))
            }
            Phase::Ready(release, path) if !self.ready_announced => {
                self.ready_announced = true;
                Some(ready_notification(&release, path, &self.shared))
            }
            Phase::Failed(release, error) => {
                // Se podrá volver a intentar desde el aviso de la próxima consulta.
                *self.shared.phase.lock() = Phase::Idle;
                self.announced = None;
                Some(
                    Notification::error(error)
                        .title(trf!("No se pudo descargar la versión {}", "Couldn't download version {}", release.version_text()))
                        .autohide(false),
                )
            }
            _ => None,
        }
    }
}

fn available_notification(release: &Release, shared: &Arc<Shared>) -> Notification {
    let (release, shared) = (release.clone(), shared.clone());
    let version = release.version_text();
    // Mismo id siempre: el aviso de una versión más nueva sustituye al anterior.
    Notification::info(tr(
        "Se descarga, se instala encima y la app se vuelve a abrir. Tu configuración se conserva.",
        "It downloads, installs over this one and the app reopens. Your settings are kept.",
    ))
    .id::<Release>()
    .title(trf!("Hay una versión nueva: {} {}", "A new version is out: {} {}", crate::APP_NAME, version))
    .action(move |_, _, cx| {
        let (release, shared) = (release.clone(), shared.clone());
        let notice = cx.entity().downgrade();
        Button::new("update-download").small().primary().label(tr("Actualizar", "Update")).on_click(move |_, window, cx| {
            start_download(&release, &shared);
            // Ya está en marcha: el aviso sobra.
            notice.update(cx, |n, cx| n.dismiss(window, cx)).ok();
            window.push_notification(
                Notification::info(tr(
                    "Te avisamos cuando esté lista para instalar. Puedes seguir usando la app.",
                    "We'll let you know when it's ready to install. You can keep using the app.",
                ))
                .title(tr("Descargando la actualización…", "Downloading the update…")),
                cx,
            );
        })
    })
}

fn ready_notification(release: &Release, path: PathBuf, shared: &Arc<Shared>) -> Notification {
    let shared = shared.clone();
    Notification::success(tr(
        "Se cierra la app, se instala la versión nueva y se vuelve a abrir.",
        "The app closes, the new version installs and it reopens.",
    ))
    .title(trf!("La versión {} está lista", "Version {} is ready", release.version_text()))
    .action(move |_, _, cx| {
        let (path, shared) = (path.clone(), shared.clone());
        let notice = cx.entity().downgrade();
        Button::new("update-install").small().primary().label(tr("Reiniciar y actualizar", "Restart and update")).on_click(move |_, window, cx| {
            if shared.live.load(Ordering::Relaxed) {
                window.push_notification(
                    Notification::warning(tr("Termina el directo o la grabación antes de actualizar.", "Finish the stream or recording before updating."))
                        .title(tr("Ahora no se puede actualizar", "Can't update right now")),
                    cx,
                );
                return;
            }
            match update::install(&path) {
                // Al cerrar se guarda todo (`on_app_quit`); el instalador espera a que termine.
                Ok(()) => {
                    notice.update(cx, |n, cx| n.dismiss(window, cx)).ok();
                    cx.quit();
                }
                Err(e) => window.push_notification(Notification::error(format!("{e:#}")).title(tr("No se pudo actualizar", "Couldn't update")), cx),
            }
        })
    })
}

fn start_download(release: &Release, shared: &Arc<Shared>) {
    {
        let mut phase = shared.phase.lock();
        if matches!(*phase, Phase::Downloading(_) | Phase::Ready(..)) {
            return;
        }
        *phase = Phase::Downloading(release.clone());
    }
    let (release, shared) = (release.clone(), shared.clone());
    ::platform::process::spawn_detached("midulive-update-download", move || {
        let mut last = 0;
        let result = update::download(&release, &mut |fraction| {
            let tenth = (fraction * 10.0) as u32;
            if tenth > last {
                last = tenth;
                log::info!("Descargando la actualización: {} %", tenth * 10);
            }
        });
        *shared.phase.lock() = match result {
            Ok(path) => Phase::Ready(release, path),
            Err(e) => {
                log::warn!("No se pudo descargar la actualización {}: {e:#}", release.tag);
                Phase::Failed(release, format!("{e:#}"))
            }
        };
    });
}
