# Compilar y publicar Streamlet

Guía para quien tenga que sacar una versión nueva, sea una persona o un agente, sin más contexto que este archivo. Los ejemplos usan `X.Y.Z` para la versión nueva. La última publicada al escribir esto es la 0.8.4.

Esto es sólo para **Streamlet** en Windows y Linux. La sección «Releases» de [DEVELOPMENT.md](DEVELOPMENT.md#releases) y `scripts/release.sh` son de Midulive en macOS: usan etiquetas `vX.Y.Z`, que Streamlet no reconoce. **No uses `scripts/release.sh` aquí.**

## Lo que no se puede fallar

1. La etiqueta de la release es **`streamlet-vX.Y.Z`**. Con `vX.Y.Z` la app no ve la actualización y no da ningún error (pasó con la 0.8.3).
2. La versión de la etiqueta, la de `Cargo.toml` y la de los nombres de los archivos es **la misma**.
3. La release lleva el instalador **y su `.sha256`**, con los nombres exactos de [esta tabla](#nombres).
4. La release no es borrador ni «pre-release».
5. Los paquetes salen del commit que se publica, y ese commit ya está en GitHub.

## Antes de empezar

- **Pide permiso para publicar.** Una release llega a todos los que tienen Streamlet instalado. Que te pidan un arreglo no es permiso para publicarlo.
- **El push lo hace el dueño** del repositorio con GitHub Desktop. El agente hace el commit, avisa y espera.
- **No compiles ni pruebes mientras haya un directo** en ese equipo: compilar ocupa todo el procesador. Para saberlo, busca la última línea «Emisión iniciada» o «Emisión detenida» en `%USERPROFILE%\.local\state\Streamlet\midulive.log`.
- **No enseñes ni subas `.env.local`** (los Client ID) ni claves de emisión. Está en `.gitignore`.
- La rama de trabajo es `linux-port-phase0`.

## Cómo busca la app las actualizaciones

Sólo se actualiza sola la versión de **Windows**, y sólo compilada en `release`. En Linux se instala a mano el `.deb` nuevo. El código está en [`src/update.rs`](../src/update.rs) (buscar, descargar, instalar) y [`src/ui/updates.rs`](../src/ui/updates.rs) (avisos).

1. 20 segundos después de abrirse, y luego cada 6 horas, consulta `https://api.github.com/repos/waar19/streamlet/releases?per_page=30`. El repositorio sale de `MIDULIVE_APP_REPO` en `brand.env`.
2. De esas 30 releases descarta las que no cumplan **todo** esto:
   - No es borrador ni pre-release.
   - La etiqueta empieza por `streamlet-v` (el `MIDULIVE_APP_NAME` de `brand.env` en minúsculas, más `-v`).
   - Lo que sigue son exactamente tres números: `0.8.4` vale; `0.9`, `0.9.0-beta` y `0.9.0.1` no.
   - Tiene un archivo cuyo nombre termina en `-windows-x86_64-setup.exe`.
   - Tiene otro que se llama igual que ese instalador más `.sha256`.
3. Se queda con la de número más alto y la ofrece sólo si es **mayor** que la instalada (la de `Cargo.toml` al compilar). No mira la fecha ni cuál está marcada como «Latest».
4. No avisa durante un directo o una grabación: espera a que terminen.
5. Al pulsar **«Actualizar»** descarga el instalador en `%TEMP%\Streamlet-update` y comprueba que su SHA-256 es el del `.sha256`. Si no coincide, lo borra y da error.
6. Al pulsar **«Reiniciar y actualizar»** ejecuta el instalador con `/SILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /update=1` y cierra la app. Con `/update=1` el instalador la vuelve a abrir al terminar.

Consecuencias:

- Para corregir una release hay que publicar un número **mayor**. Quien ya tiene la X.Y.Z no vuelve a recibir la X.Y.Z.
- Si la etiqueta dice una versión mayor que la de `Cargo.toml`, la app ofrecerá la misma actualización una y otra vez.
- El `MIDULIVE_APP_ID` de `brand.env` identifica la instalación en Windows. Si cambia, el instalador crea otra en vez de actualizar.
- Cambiar `MIDULIVE_APP_NAME` o `MIDULIVE_APP_REPO` cambia dónde y qué buscan las versiones **nuevas**; las ya instaladas siguen buscando lo de antes.

## Nombres

| Qué | Nombre exacto | Quién lo usa |
| --- | --- | --- |
| Etiqueta | `streamlet-vX.Y.Z` | El actualizador |
| Título de la release | `Streamlet X.Y.Z` | Las personas |
| Commit de la versión | `Streamlet X.Y.Z` | Costumbre |
| Instalador de Windows | `Streamlet-X.Y.Z-windows-x86_64-setup.exe` | El actualizador |
| Su suma | `Streamlet-X.Y.Z-windows-x86_64-setup.exe.sha256` | El actualizador |
| Windows portable | `Streamlet-X.Y.Z-windows-x86_64.zip` (y `.sha256`) | Descarga manual |
| Ubuntu | `streamlet_X.Y.Z_amd64.deb` (y `.sha256`) | Descarga manual |

Los scripts ya ponen estos nombres a los archivos: no los cambies a mano. Cada `.sha256` es una línea `<64 caracteres hexadecimales>  <nombre del archivo>`.

## 1. Subir la versión

1. `Cargo.toml`: `version = "X.Y.Z"` en `[package]`.
2. `Cargo.lock`: la `version` del paquete `midulive` (la actualiza cualquier orden de `cargo` sin `--locked`).
3. `src/ui/whats_new.rs`, la ventana «Lo nuevo»:
   - Añade `Release { version: "X.Y.Z", items: release_X_Y_Z }` **la primera** de `RELEASES`.
   - Escribe `fn release_X_Y_Z()` con los textos en español e inglés. Copia el formato de la anterior.
   - Añade la prueba `news_for_X_Y_Z_…`, que comprueba que es la primera y que coincide con `CARGO_PKG_VERSION`.
   - En la prueba de la versión anterior, quita esas dos comprobaciones y usa `release("…").items` en vez de `RELEASES[0].items`.

Cuenta sólo lo que de verdad cambia para quien usa la app, sin prometer de más.

Pasa las pruebas (el entorno de Windows está en el [paso 2](#2-paquete-de-windows)):

```powershell
cargo test --bin midulive
cargo test -p midulive-platform
```

En el equipo de Windows del proyecto, estas pruebas de `midulive` fallan o van y vienen sin que sea culpa de la versión (diciembre de 2026). Cualquier **otro** fallo hay que mirarlo:

- `browser_urls_are_normalized`
- `weights_snap_like_css`
- `a_window_source_can_pick_another_window`
- `a_page_that_moves_to_another_site_keeps_drawing` (a veces)
- `an_animated_page_reaches_the_source_fps` (a veces)
- `two_pages_draw_at_the_same_time` (a veces)

Haz el commit `Streamlet X.Y.Z` antes de compilar los paquetes, para que salgan de él.

## 2. Paquete de Windows

Lo hace `scripts/package-windows.ps1`: compila en `release` y deja en `dist\` el instalador, el ZIP y sus `.sha256`. Tarda unos 20 minutos. Borra y vuelve a crear `dist\Streamlet`.

### Qué hace falta

| Programa | Cómo instalarlo |
| --- | --- |
| Rust estable (MSVC) | `winget install Rustlang.Rustup` |
| Visual Studio Build Tools 2022, con «Desarrollo para el escritorio con C++» | `winget install Microsoft.VisualStudio.2022.BuildTools` y marcar esa carga de trabajo |
| pkg-config | `winget install bloodrock.pkg-config-lite` |
| Inno Setup 6 | `winget install JRSoftware.InnoSetup` |
| GitHub CLI, con la sesión iniciada | `winget install GitHub.cli` y `gh auth login` |
| GStreamer MSVC x86_64 | Ver abajo |

También `.env.local` en la raíz del repositorio, con `MIDULIVE_TWITCH_CLIENT_ID`, `MIDULIVE_KICK_CLIENT_ID` y `MIDULIVE_KICK_TOKEN_URL`. Sin él la app compila, pero nadie puede conectar Twitch o Kick con un clic. Los valores los pone el dueño. Si lo creas después de haber compilado, toca `build.rs` para que se lean.

### GStreamer

Hacen falta dos partes:

- **runtime**: las DLL, los plugins y `libexec`, que van dentro del paquete. Se indica con `GST_ROOT`.
- **devel**: las cabeceras, los `.lib` y los `.pc` para compilar. Se indica con `PKG_CONFIG_PATH`.

En el equipo del proyecto ya están preparadas, fuera del repositorio: `C:\src\streamlet-gstreamer\runtime` (1.26.9) y `C:\src\streamlet-gstreamer\devel` (1.24.9). Es la combinación con la que se han hecho las versiones hasta la 0.8.4: se compila con las cabeceras de una versión anterior y se reparte un runtime más nuevo. No lo hagas al revés: con cabeceras más nuevas que el runtime, a la app le pueden faltar funciones al arrancar.

Si esa carpeta no está, se rehace así:

- **runtime**: descomprime el ZIP de la última release de Streamlet. Su carpeta `Streamlet` (con `bin`, `lib` y `libexec`) sirve como `GST_ROOT`; el script sólo toma de ella GStreamer.
- **devel**: descarga `gstreamer-1.0-devel-msvc-x86_64-1.24.9.msi` de [gstreamer.freedesktop.org](https://gstreamer.freedesktop.org/data/pkg/windows/1.24.9/msvc/) y extráelo sin instalar, con rutas absolutas. Ocupa unos 2 GB:

  ```powershell
  Start-Process msiexec -Wait -ArgumentList '/a', 'C:\ruta\gstreamer-1.0-devel-msvc-x86_64-1.24.9.msi', '/qn', 'TARGETDIR=C:\ruta\gst-devel'
  ```

  Los `.pc` quedan en `C:\ruta\gst-devel\gstreamer\1.0\msvc_x86_64\lib\pkgconfig`.

### Compilar

En PowerShell, desde la raíz del repositorio:

```powershell
$gst = "C:\src\streamlet-gstreamer"
$pkg = (Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet\Packages\bloodrock.pkg-config-lite*" -Recurse -Filter pkg-config.exe | Select-Object -First 1).DirectoryName
$env:GST_ROOT = "$gst\runtime"
$env:PKG_CONFIG_PATH = "$gst\devel\lib\pkgconfig"
$env:PATH = "$env:USERPROFILE\.cargo\bin;$gst\runtime\bin;$pkg;$env:PATH"
$env:REQUIRE_INSTALLER = "1"
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\package-windows.ps1
```

- `REQUIRE_INSTALLER=1` convierte en error que falte Inno Setup. Sin él, el script sólo avisa y no crea el instalador.
- Las mismas variables sirven para `cargo test`. Sin `runtime\bin` en el `PATH`, las pruebas no encuentran las DLL.

Para una prueba local de Windows, añade `-LocalTrial` al final de la orden de empaquetado. El instalador y el ZIP se llaman `Streamlet Prueba-X.Y.Z-windows-x86_64-setup.exe` y `Streamlet Prueba-X.Y.Z-windows-x86_64.zip`. El instalador actualiza la copia de prueba de la 0.8.8 si existe. La versión estable conserva su carpeta y su desinstalador. Ambas leen y guardan las mismas escenas y cuentas, así que hay que cerrar una antes de abrir la otra. Estos archivos son sólo para pruebas locales. Para publicar, empaqueta de nuevo sin el indicador.

### Comprobar

Los `.sha256` tienen que dar `True`:

```powershell
Get-ChildItem dist\*X.Y.Z*.sha256 | ForEach-Object { $hash, $name = (Get-Content $_).Trim() -split '\s+', 2; "$name $((Get-FileHash "dist\$name" -Algorithm SHA256).Hash -eq $hash)" }
```

Y la app empaquetada tiene que arrancar, decir la versión nueva y grabar. Usa carpetas aparte para no tocar la configuración del usuario, y un `PATH` limpio para comprobar que no le falta ninguna DLL. Hazlo en una ventana de PowerShell nueva:

```powershell
$env:MIDULIVE_CONFIG_DIR = "$env:TEMP\streamlet-prueba\config"
$env:MIDULIVE_LOG_DIR = "$env:TEMP\streamlet-prueba\log"
$env:PATH = "C:\Windows\System32;C:\Windows"
Start-Process dist\Streamlet\bin\streamlet.exe -ArgumentList "--selftest", "--secs", "8" -Wait
Get-ChildItem $env:MIDULIVE_LOG_DIR -Recurse -File | Get-Content -Encoding UTF8
```

El registro debe empezar por «Streamlet X.Y.Z». **No ejecutes `streamlet.exe` sin `--selftest` para probar**: abre la app entera.

## 3. Paquete de Ubuntu

Lo hace `scripts/package-deb.sh`: compila en `release` y deja en `dist/` el `.deb` y su `.sha256`. Tarda unos 11 minutos.

**Compílalo en Ubuntu 24.04.** El paquete sólo funciona en la versión de Ubuntu donde se compila y en las posteriores, porque depende de su glibc. Si se compila en una más nueva, deja fuera a los usuarios de la 24.04.

### Qué hace falta

```sh
sudo apt install build-essential pkg-config git curl rsync dpkg-dev python3-pil \
  libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libfontconfig-dev libfreetype-dev \
  libwayland-dev libvulkan-dev libasound2-dev libdbus-1-dev libpipewire-0.3-dev libclang-dev libssl-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev \
  gstreamer1.0-plugins-good gstreamer1.0-plugins-ugly gstreamer1.0-plugins-bad gstreamer1.0-libav gstreamer1.0-pipewire
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Además:

- `git config user.name` y `user.email`: el script los pone como responsable del paquete. También vale `MIDULIVE_DEB_MAINTAINER="Nombre <correo>"`. **Ese correo queda visible en el paquete publicado.**
- `.env.local` en la raíz, igual que en Windows.

### Compilar en un Ubuntu normal

```sh
git clone -b linux-port-phase0 https://github.com/waar19/streamlet && cd streamlet
# copia aquí .env.local
sh scripts/package-deb.sh
```

### Compilar desde Windows con WSL

En el equipo del proyecto hay una distribución `Ubuntu-24.04` con todo instalado para `root`, y una copia del repositorio en `/root/streamlet` cuyo `origin` es `/mnt/c/src/streamlet`. Toma el commit de ahí, así que no hace falta haber hecho push.

Guarda esto como un archivo `.sh` con finales de línea LF, y cambia `COMMIT`:

```sh
export PATH=/root/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
set -e
cd /root/streamlet
git fetch -q origin linux-port-phase0
git reset -q --hard COMMIT      # descarta los cambios de ESTA copia, no los de Windows
git log --oneline -1
sh scripts/package-deb.sh
cp dist/streamlet_X.Y.Z_amd64.deb dist/streamlet_X.Y.Z_amd64.deb.sha256 /mnt/c/src/streamlet/dist/
```

Y ejecútalo desde PowerShell:

```powershell
wsl.exe -d Ubuntu-24.04 -u root -- bash /mnt/c/ruta/al/archivo.sh
```

- **No copies el repositorio de Windows con `cp` o `rsync`.** Sus archivos tienen finales de línea CRLF y el script falla con `set: Illegal option -`. Con git llegan bien.
- Compila dentro de Linux (`/root/…`), no en `/mnt/c`, que es mucho más lento.
- Desde Git Bash, pon `MSYS_NO_PATHCONV=1` delante para que no cambie la ruta `/mnt/c/…`.

### Comprobar

```sh
cd dist
sha256sum -c streamlet_X.Y.Z_amd64.deb.sha256
sudo apt install ./streamlet_X.Y.Z_amd64.deb
dpkg -s streamlet | grep Version
MIDULIVE_CONFIG_DIR=/tmp/streamlet-prueba streamlet --selftest --secs 5
```

### Otras distribuciones

Sólo se publica el `.deb`. En otras (Fedora, Arch…) habría que instalar los paquetes equivalentes y usar `cargo build --release`, que deja el ejecutable en `target/release/midulive`. **No está probado.** En Linux la app no avisa de versiones nuevas.

## 4. Publicar

1. Pide al dueño que haga push del commit `Streamlet X.Y.Z` y comprueba que llegó. Las dos líneas tienen que ser iguales:

   ```powershell
   git fetch origin linux-port-phase0
   git rev-parse HEAD origin/linux-port-phase0
   ```

2. Escribe las notas en un archivo: «Arreglos» o «Novedades», «Descargas», y el aviso de que el instalador no está firmado. Sirve de modelo `gh release view streamlet-v0.8.4 --repo waar19/streamlet`.

3. Crea la release con los seis archivos. `--target` crea la etiqueta en ese commit; no la crees antes a mano. Usa el hash **completo**:

   ```powershell
   cd dist
   gh release create streamlet-vX.Y.Z --repo waar19/streamlet --target HASH_COMPLETO --title "Streamlet X.Y.Z" --notes-file C:\ruta\notas.md --latest Streamlet-X.Y.Z-windows-x86_64-setup.exe Streamlet-X.Y.Z-windows-x86_64-setup.exe.sha256 Streamlet-X.Y.Z-windows-x86_64.zip Streamlet-X.Y.Z-windows-x86_64.zip.sha256 streamlet_X.Y.Z_amd64.deb streamlet_X.Y.Z_amd64.deb.sha256
   ```

   La subida puede tardar 10 minutos. Si se ejecuta con límite de tiempo, dale margen.

4. Comprueba lo publicado. Deben salir la etiqueta correcta, `false`, `false` y seis archivos; el `sha256:` del instalador, el ZIP y el `.deb` tiene que ser el de su `.sha256`:

   ```powershell
   gh release view streamlet-vX.Y.Z --repo waar19/streamlet --json tagName,isDraft,isPrerelease,assets --jq '.tagName,.isDraft,.isPrerelease,(.assets[]|.name,.digest)'
   ```

5. Comprueba la actualización en un Streamlet ya instalado: cerrarlo, abrirlo, esperar 20 segundos, «Actualizar» y «Reiniciar y actualizar». GitHub puede tardar un minuto en mostrar la release nueva.

## La comprobación de GitHub

`.github/workflows/windows.yml` compila en los pull requests hacia `main` y en cada push a `main` o `linux-port-phase0`: pasa las pruebas de `midulive-platform`, crea los paquetes de Windows, arranca la app, y la instala y desinstala. Tarda unos 27 minutos. No compila Linux ni pasa las pruebas de `midulive`.

**No publica nada.** Crear la etiqueta tampoco la lanza. Si se lanza **a mano sobre una etiqueta**, sustituye los archivos de Windows de esa release por los suyos, que no son los que se probaron: no lo hagas.

Usa GStreamer 1.26.9 (runtime y devel), fijado en `scripts/ci-gstreamer.ps1` con su SHA-256 y guardado en la caché de GitHub. Si la caché está vacía y gstreamer.freedesktop.org no responde, falla en «Descargar GStreamer»: basta con repetirla cuando vuelva.

## Si algo falla

| Síntoma | Causa y arreglo |
| --- | --- |
| La app no avisa de la versión nueva | Repasa la etiqueta, los nombres, el `.sha256` y que no sea borrador ni pre-release. Espera un minuto y reabre la app. En su registro debe salir «Hay una versión nueva» |
| Etiqueta equivocada | Pide permiso para corregir la release y que apunte a `streamlet-vX.Y.Z`. En el repositorio queda una etiqueta `v0.8.3` de un error así; la app la ignora |
| «El instalador descargado no coincide con el publicado» | El `.exe` y su `.sha256` son de compilaciones distintas. Sube la pareja correcta |
| «Falta GST_ROOT con el runtime de GStreamer» | `GST_ROOT` debe ser la carpeta que contiene `bin` |
| No encuentra `gstreamer-1.0.pc` | Falta `PKG_CONFIG_PATH`, o `pkg-config` no está en el `PATH` |
| Windows avisa de una app desconocida | El instalador no está firmado: «Más información → Ejecutar de todas formas» |
| `set: Illegal option -` en Linux | El script tiene finales de línea CRLF: usa git, no una copia de los archivos de Windows |

## Lista para copiar

- [ ] Permiso para publicar, y nadie en directo
- [ ] Versión en `Cargo.toml`, `Cargo.lock` y `whats_new.rs`
- [ ] Pruebas: sólo los fallos conocidos
- [ ] Commit `Streamlet X.Y.Z`
- [ ] Paquete de Windows hecho y comprobado
- [ ] Paquete de Ubuntu hecho en 24.04 y comprobado
- [ ] Push del dueño comprobado
- [ ] Release `streamlet-vX.Y.Z` con los seis archivos
- [ ] Sumas publicadas comprobadas
- [ ] Actualización probada en una app instalada
