//! Actualizaciones desde las releases de GitHub (de momento, Windows).
//!
//! La CI (`.github/workflows/windows.yml`) sube a cada release con etiqueta
//! `<app>-v<versión>` el instalador (`…-windows-x86_64-setup.exe`) y su
//! `.sha256`. La app pregunta por la última, la compara con la suya y, si el
//! usuario quiere, descarga el instalador, comprueba su SHA256 y lo ejecuta
//! en silencio: el instalador cierra la app, la actualiza y la vuelve a abrir.

use crate::twitch::http::{self, Body};
use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Lo más que puede pesar el instalador (el de 0.7 ocupa ~80 MB).
const MAX_SETUP: u64 = 512 * 1024 * 1024;
const SETUP_SUFFIX: &str = "-windows-x86_64-setup.exe";

/// Versión `mayor.menor.parche`.
pub type Version = (u64, u64, u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub tag: String,
    /// Página de la release, para leer qué cambia.
    pub page: String,
    pub setup_name: String,
    pub setup_url: String,
    pub sha256_url: String,
}

impl Release {
    pub fn version_text(&self) -> String {
        let (a, b, c) = self.version;
        format!("{a}.{b}.{c}")
    }
}

/// «0.7.1» → (0, 7, 1). Las versiones previas («0.8.0-beta») no cuentan.
pub fn parse_version(text: &str) -> Option<Version> {
    let mut parts = text.trim().split('.');
    let mut next = || parts.next()?.parse::<u64>().ok();
    let version = (next()?, next()?, next()?);
    parts.next().is_none().then_some(version)
}

/// La versión de esta compilación.
pub fn current() -> Version {
    parse_version(env!("CARGO_PKG_VERSION")).unwrap_or_default()
}

/// Prefijo de las etiquetas de las releases de esta marca («streamlet-v»).
fn tag_prefix() -> String {
    format!("{}-v", crate::APP_NAME.to_lowercase())
}

/// `https://github.com/dueño/repo` → la API de sus releases.
fn releases_api(repo: &str) -> Option<String> {
    let path = repo.trim_end_matches('/').strip_prefix("https://github.com/")?;
    let mut parts = path.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    (parts.next().is_none() && !owner.is_empty() && !name.is_empty())
        .then(|| format!("https://api.github.com/repos/{owner}/{name}/releases?per_page=30"))
}

/// De la lista de releases de la API, la más nueva con instalador que sea
/// posterior a `current`. Sin borradores ni versiones previas.
pub fn pick(releases: &serde_json::Value, prefix: &str, current: Version) -> Option<Release> {
    releases
        .as_array()?
        .iter()
        .filter(|r| !r["draft"].as_bool().unwrap_or(true) && !r["prerelease"].as_bool().unwrap_or(true))
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?;
            let version = parse_version(tag.strip_prefix(prefix)?)?;
            let assets = r["assets"].as_array()?;
            let url_of = |name: &str| {
                assets.iter().find(|a| a["name"].as_str() == Some(name)).and_then(|a| a["browser_download_url"].as_str()).map(str::to_string)
            };
            let setup_name = assets.iter().filter_map(|a| a["name"].as_str()).find(|n| n.ends_with(SETUP_SUFFIX))?.to_string();
            Some(Release {
                version,
                tag: tag.to_string(),
                page: r["html_url"].as_str().unwrap_or_default().to_string(),
                setup_url: url_of(&setup_name)?,
                sha256_url: url_of(&format!("{setup_name}.sha256"))?,
                setup_name,
            })
        })
        .filter(|r| r.version > current)
        .max_by_key(|r| r.version)
}

/// ¿Hay una versión más nueva publicada? `Ok(None)` si no (o si esta marca no
/// publica en GitHub).
pub fn check() -> Result<Option<Release>> {
    let Some(url) = releases_api(crate::APP_REPO) else { return Ok(None) };
    let response = http::request("GET", &url, &[("Accept", "application/vnd.github+json")], Body::None)?;
    if !response.ok() {
        bail!("GitHub respondió {}: {}", response.status, response.error_message());
    }
    Ok(pick(&response.json()?, &tag_prefix(), current()))
}

/// El hash de un archivo `.sha256` («<hex>  nombre» o sólo el hex).
fn expected_sha256(text: &str) -> Option<String> {
    let hex = text.split_whitespace().next()?.to_ascii_lowercase();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Escribe en el archivo y calcula a la vez su SHA256.
struct Hashing<W> {
    inner: W,
    hasher: Sha256,
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(data)?;
        self.hasher.update(&data[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Carpeta temporal de las descargas de actualizaciones.
fn download_dir() -> PathBuf {
    std::env::temp_dir().join(format!("{}-update", crate::APP_NAME))
}

/// Descarga el instalador de `release` y comprueba que su SHA256 es el
/// publicado. Devuelve su ruta. `progress` recibe la fracción descargada.
pub fn download(release: &Release, progress: &mut dyn FnMut(f32)) -> Result<PathBuf> {
    let sums = http::download(&release.sha256_url)?;
    let expected = expected_sha256(&String::from_utf8_lossy(&sums)).ok_or_else(|| anyhow!("{} no es válido", release.sha256_url))?;
    let dir = download_dir();
    // Las de versiones anteriores sobran.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("No se pudo crear {}", dir.display()))?;
    // Sólo el nombre: nada de rutas que lleguen de fuera.
    let name = Path::new(&release.setup_name).file_name().ok_or_else(|| anyhow!("nombre de instalador no válido"))?;
    let path = dir.join(name);
    let partial = path.with_extension("part");
    let file = std::fs::File::create(&partial).with_context(|| format!("No se pudo crear {}", partial.display()))?;
    let mut out = Hashing { inner: std::io::BufWriter::new(file), hasher: Sha256::new() };
    http::download_to(&release.setup_url, &mut out, MAX_SETUP, &mut |done, total| {
        if let Some(total) = total.filter(|t| *t > 0) {
            progress(done as f32 / total as f32);
        }
    })?;
    let Hashing { inner, hasher } = out;
    inner.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    let got = to_hex(&<[u8; 32]>::from(hasher.finalize()));
    if got != expected {
        let _ = std::fs::remove_file(&partial);
        bail!("El instalador descargado no coincide con el publicado (SHA256 {got}, se esperaba {expected})");
    }
    std::fs::rename(&partial, &path)?;
    log::info!("Actualización {} descargada y comprobada: {}", release.tag, path.display());
    Ok(path)
}

/// Ejecuta el instalador en silencio. Cierra la app si sigue abierta y, con
/// `/update=1`, la vuelve a abrir al terminar (ver `packaging/windows/installer.iss`).
/// Quien llama cierra la app justo después.
#[cfg(windows)]
pub fn install(setup: &Path) -> Result<()> {
    std::process::Command::new(setup)
        .args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CLOSEAPPLICATIONS", "/update=1"])
        .spawn()
        .with_context(|| format!("No se pudo ejecutar {}", setup.display()))?;
    log::info!("Instalando la actualización: {}", setup.display());
    Ok(())
}

#[cfg(not(windows))]
pub fn install(_setup: &Path) -> Result<()> {
    bail!("las actualizaciones automáticas sólo están en Windows")
}

/// ¿Busca esta compilación actualizaciones? Sólo la de Windows publicada
/// (en depuración o en los tests, nunca).
pub fn supported() -> bool {
    cfg!(windows) && !cfg!(debug_assertions) && !cfg!(test) && releases_api(crate::APP_REPO).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str, draft: bool, pre: bool, assets: &[&str]) -> serde_json::Value {
        let assets: Vec<_> = assets
            .iter()
            .map(|n| json!({"name": n, "browser_download_url": format!("https://github.com/o/r/releases/download/{tag}/{n}")}))
            .collect();
        json!({"tag_name": tag, "draft": draft, "prerelease": pre, "html_url": format!("https://github.com/o/r/releases/tag/{tag}"), "assets": assets})
    }

    fn setup(version: &str) -> [String; 2] {
        let name = format!("Streamlet-{version}-windows-x86_64-setup.exe");
        [name.clone(), format!("{name}.sha256")]
    }

    fn with_setup(tag: &str, version: &str) -> serde_json::Value {
        let [a, b] = setup(version);
        release(tag, false, false, &[&a, &b, "Streamlet-x.zip"])
    }

    #[test]
    fn versions_parse_and_compare() {
        assert_eq!(parse_version("0.7.1"), Some((0, 7, 1)));
        assert_eq!(parse_version("1.10.0"), Some((1, 10, 0)));
        assert_eq!(parse_version("0.8.0-beta"), None);
        assert_eq!(parse_version("0.8"), None);
        assert_eq!(parse_version("0.8.0.1"), None);
        assert!(parse_version("0.10.0") > parse_version("0.9.9"));
    }

    #[test]
    fn picks_the_newest_published_release_with_an_installer() {
        let list = json!([
            with_setup("streamlet-v0.7.1", "0.7.1"),
            with_setup("streamlet-v0.9.0", "0.9.0"),
            // Borrador, versión previa, otra marca, sin instalador o sin su .sha256: no.
            release("streamlet-v1.0.0", true, false, &setup("1.0.0").iter().map(String::as_str).collect::<Vec<_>>()),
            release("streamlet-v0.9.5", false, true, &setup("0.9.5").iter().map(String::as_str).collect::<Vec<_>>()),
            with_setup("v2.0.0", "2.0.0"),
            release("streamlet-v0.9.8", false, false, &["Streamlet-0.9.8.zip"]),
            release("streamlet-v0.9.9", false, false, &[setup("0.9.9")[0].as_str()]),
        ]);
        let found = pick(&list, "streamlet-v", (0, 7, 0)).unwrap();
        assert_eq!(found.version, (0, 9, 0));
        assert_eq!(found.version_text(), "0.9.0");
        assert_eq!(found.setup_name, "Streamlet-0.9.0-windows-x86_64-setup.exe");
        assert!(found.setup_url.ends_with("/streamlet-v0.9.0/Streamlet-0.9.0-windows-x86_64-setup.exe"));
        assert!(found.sha256_url.ends_with("-setup.exe.sha256"));
        assert_eq!(found.page, "https://github.com/o/r/releases/tag/streamlet-v0.9.0");
    }

    #[test]
    fn nothing_when_already_up_to_date() {
        let list = json!([with_setup("streamlet-v0.7.0", "0.7.0"), with_setup("streamlet-v0.6.2", "0.6.2")]);
        assert_eq!(pick(&list, "streamlet-v", (0, 7, 0)), None);
        assert_eq!(pick(&json!({"message": "Not Found"}), "streamlet-v", (0, 7, 0)), None);
    }

    #[test]
    fn github_repos_map_to_the_releases_api() {
        assert_eq!(
            releases_api("https://github.com/waar19/streamlet").as_deref(),
            Some("https://api.github.com/repos/waar19/streamlet/releases?per_page=30")
        );
        assert!(releases_api("https://github.com/waar19/streamlet/").is_some());
        assert_eq!(releases_api("https://gitlab.com/a/b"), None);
        assert_eq!(releases_api("https://github.com/solo"), None);
        assert_eq!(releases_api("https://github.com/a/b/c"), None);
    }

    #[test]
    fn reads_sha256_files() {
        let hex = "3b36e8ce762654c670b1f23e4a42f92285e29857ea7404524055ca2a23f144c4";
        assert_eq!(expected_sha256(&format!("{hex}  Streamlet-0.7.0-windows-x86_64-setup.exe\n")).as_deref(), Some(hex));
        assert_eq!(expected_sha256(&hex.to_uppercase()).as_deref(), Some(hex));
        assert_eq!(expected_sha256("nope  file"), None);
        assert_eq!(expected_sha256(""), None);
    }

    /// Contra GitHub de verdad: `cargo test --bin midulive -- --ignored update::tests::downloads`.
    #[test]
    #[ignore = "red"]
    fn downloads_and_verifies_a_published_installer() {
        let url = releases_api(crate::APP_REPO).unwrap();
        let response = http::request("GET", &url, &[("Accept", "application/vnd.github+json")], Body::None).unwrap();
        // La más antigua con instalador: ya publicada antes que cualquier versión de desarrollo.
        let release = pick(&response.json().unwrap(), &tag_prefix(), (0, 0, 0)).expect("una release con instalador");
        let mut last = 0.0;
        let path = download(&release, &mut |f| last = f).unwrap();
        assert!(last > 0.99, "progreso final {last}");
        assert!(std::fs::metadata(&path).unwrap().len() > 10_000_000);
        let _ = std::fs::remove_dir_all(download_dir());
    }

    #[test]
    fn hashes_while_writing() {
        let mut out = Hashing { inner: Vec::new(), hasher: Sha256::new() };
        out.write_all(b"hola ").unwrap();
        out.write_all(b"mundo").unwrap();
        assert_eq!(out.inner, b"hola mundo");
        assert_eq!(to_hex(&<[u8; 32]>::from(out.hasher.finalize())), to_hex(&<[u8; 32]>::from(Sha256::digest(b"hola mundo"))));
    }
}
