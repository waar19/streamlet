/// Ajustes que se incrustan al compilar (los leen `option_env!`). No van en el
/// código: cada build usa los suyos, del entorno o de `.env.local` (ignorado por git).
const BUILD_SETTINGS: [&str; 5] = [
    "MIDULIVE_TWITCH_CLIENT_ID",
    "MIDULIVE_YOUTUBE_CLIENT_ID",
    "MIDULIVE_YOUTUBE_CLIENT_SECRET",
    "MIDULIVE_KICK_CLIENT_ID",
    "MIDULIVE_KICK_TOKEN_URL",
];

fn main() {
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());

    // Incrusta Info.plist en el binario para que macOS muestre los diálogos de
    // permisos (cámara, micrófono) también al ejecutar con `cargo run`, sin bundle.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let plist = root.join("resources/Info.plist");
        println!("cargo:rerun-if-changed={}", plist.display());
        println!("cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{}", plist.display());
    }

    // La marca (nombre, identificador, repositorio) siempre se fija: el código la
    // lee con `env!`. Manda el entorno, luego `brand.env` y, sin él, Midulive.
    let brand = read_settings(&root.join("brand.env"), &BRAND_SETTINGS);
    for (key, default) in BRAND_SETTINGS.iter().zip(BRAND_DEFAULTS) {
        println!("cargo:rerun-if-env-changed={key}");
        let value = std::env::var(key).ok().filter(|v| !v.is_empty());
        let value = value.or_else(|| brand.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()));
        println!("cargo:rustc-env={key}={}", value.as_deref().unwrap_or(default));
    }

    // Lo que ya viene en el entorno manda sobre `.env.local`.
    for key in BUILD_SETTINGS {
        println!("cargo:rerun-if-env-changed={key}");
    }
    for (key, value) in read_settings(&root.join(".env.local"), &BUILD_SETTINGS) {
        if std::env::var_os(&key).is_none() {
            println!("cargo:rustc-env={key}={value}");
        }
    }
}

/// Marca con la que se compila. Una versión modificada que se reparta necesita
/// una propia (TRADEMARKS.md): va en `brand.env`.
const BRAND_SETTINGS: [&str; 3] = ["MIDULIVE_APP_NAME", "MIDULIVE_APP_ID", "MIDULIVE_APP_REPO"];
const BRAND_DEFAULTS: [&str; 3] = ["Midulive", "dev.midu.midulive", "https://github.com/midudev/midulive"];

/// Las claves de `keys` con valor en un archivo `CLAVE=valor`. Si el archivo no
/// existe no se vigila (Cargo recompilaría siempre): tras crearlo, `touch build.rs`.
fn read_settings(file: &std::path::Path, keys: &[&str]) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(file) else { return Vec::new() };
    println!("cargo:rerun-if-changed={}", file.display());
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_string(), value.trim().trim_matches('"').to_string()))
        .filter(|(key, value)| keys.contains(&key.as_str()) && !value.is_empty())
        .collect()
}
