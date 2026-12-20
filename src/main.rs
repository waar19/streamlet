// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Midulive: alternativa nativa a OBS para macOS. Todo el código `unsafe` (FFI con
//! los frameworks del sistema) vive en `crates/platform`, tras APIs seguras.
#![forbid(unsafe_code)]
// En Windows, sin ventana de consola detrás de la app (la versión de depuración
// la conserva para ver el registro).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// Fuera de macOS el motor todavía no captura, compone ni codifica (fase 0 del
// port a Linux): el código que sólo usaban esas partes queda sin usar.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

#[macro_use]
mod i18n;
mod config;
mod engine;
mod logging;
mod obs_import;
mod selftest;
mod setup;
mod shortcuts;
mod kick;
mod twitch;
mod update;
mod ws;
mod youtube;
mod ui;

/// Marca con la que se compila (`brand.env`, que lee `build.rs`; sin él,
/// Midulive). Una versión modificada que se reparta necesita una propia
/// (NOTICE.md, TRADEMARKS.md).
pub const APP_NAME: &str = app_name!();
/// En Linux, el `app_id` de la ventana: tiene que coincidir con el nombre del
/// lanzador (`packaging/linux/<APP_ID>.desktop`) para que el escritorio le
/// ponga su icono. En macOS el bundle id sale del Info.plist.
pub const APP_ID: &str = env!("MIDULIVE_APP_ID");
/// Repositorio con el código fuente de esta versión (la GPL pide ofrecerlo).
pub const APP_REPO: &str = env!("MIDULIVE_APP_REPO");
/// Repositorio original, el de la atribución que exige NOTICE.md.
pub const ORIGINAL_REPO: &str = "https://github.com/midudev/midulive";

/// ¿Es una versión con marca propia, basada en Midulive?
pub fn is_derived() -> bool {
    APP_NAME != "Midulive"
}

fn main() {
    // WebKit (fuentes de navegador) usa en este proceso su propio asignador, cuyo
    // hilo de limpieza suspende periódicamente todos los hilos (también los de
    // audio y composición) y gasta ~1,5 puntos de CPU con una página abierta. Con
    // el `malloc` del sistema (`Malloc=1`) no existe ese hilo. Sólo afecta a este
    // proceso (la página se ejecuta en el suyo).
    //
    // La variable tiene que estar en el entorno desde el principio: al abrir la
    // app la pone LaunchServices (`LSEnvironment` del Info.plist). Lanzada de otro
    // modo (`cargo run`, terminal), el proceso se reemplaza a sí mismo con ella
    // (`exec`, mismo PID): cambiar el entorno en marcha no es seguro, porque los
    // frameworks del sistema ya han creado hilos que podrían leerlo a la vez.
    #[cfg(target_os = "macos")]
    if std::env::var_os("Malloc").is_none() {
        relaunch_with_env("Malloc", "1");
    }
    logging::init();
    log::info!(
        "{APP_NAME} {} · {} {} · {}",
        env!("CARGO_PKG_VERSION"),
        if cfg!(target_os = "macos") {
            "macOS"
        } else if cfg!(windows) {
            "Windows"
        } else {
            "Linux"
        },
        platform::process::sysctl_string("kern.osproductversion").unwrap_or_default(),
        platform::process::sysctl_string("machdep.cpu.brand_string").unwrap_or_default(),
    );
    config::adopt_original_settings();
    #[cfg(not(target_os = "macos"))]
    platform::audio_capture::set_client_name(APP_NAME);
    let args: Vec<String> = std::env::args().collect();
    // Esta prueba arranca el sondeo en su propia fase, antes de crear el motor.
    #[cfg(windows)]
    if args.iter().any(|a| a == "--selftest") && args.iter().any(|a| a == "--window-phases") {
        exit_now(selftest::window_phases(&args));
    }
    // GPUs y códecs por hardware: en segundo plano, el panel de GPU lo muestra al terminar.
    #[cfg(not(target_os = "macos"))]
    platform::hw::start();
    if args.iter().any(|a| a == "--import-obs") {
        std::process::exit(obs_import::cli(&args));
    }
    if args.iter().any(|a| a == "--selftest") {
        // La prueba corre en un hilo; el principal atiende el run loop como en la app real
        // (AVFoundation lo necesita para entregar muestras).
        #[cfg(not(target_os = "macos"))]
        {
            let code = selftest::run(&args);
            exit_now(code);
        }
        #[cfg(target_os = "macos")]
        std::thread::spawn(move || std::process::exit(selftest::run(&args)));
        // Las fuentes de navegador necesitan NSApplication (sin icono en el Dock).
        #[cfg(target_os = "macos")]
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
            app.setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Accessory);
        }
        #[cfg(target_os = "macos")]
        objc2_core_foundation::CFRunLoop::run();
        #[cfg(target_os = "macos")]
        return;
    }
    ui::run();
    #[cfg(not(target_os = "macos"))]
    exit_now(0);
}

/// Sale sin los destructores de las librerías: si el compositor aún tiene la
/// GPU, el controlador no se desmonta debajo (ver `platform::process::exit_now`).
#[cfg(not(target_os = "macos"))]
fn exit_now(code: i32) -> ! {
    log::info!("{APP_NAME} se cierra");
    logging::flush();
    platform::process::exit_now(code)
}

#[cfg(target_os = "macos")]
/// Reemplaza el proceso por el mismo ejecutable, con los mismos argumentos y
/// `key=value` en el entorno. Sólo vuelve si no se pudo (y se sigue sin ella).
fn relaunch_with_env(key: &str, value: &str) {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return };
    let mut args = std::env::args_os();
    let arg0 = args.next().unwrap_or_else(|| exe.clone().into_os_string());
    let error = std::process::Command::new(&exe).arg0(arg0).args(args).env(key, value).exec();
    eprintln!("[WARN] No se pudo relanzar con {key}={value}: {error}");
}
