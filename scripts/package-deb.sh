#!/bin/sh
# Compila la versión de Cargo.toml y la empaqueta para Ubuntu/Debian:
#
#   dist/PAQUETE_X.Y.Z_ARCH.deb         el paquete
#   dist/PAQUETE_X.Y.Z_ARCH.deb.sha256  su suma
#
# Se instala con `sudo apt install ./dist/PAQUETE_X.Y.Z_ARCH.deb`, que trae
# también lo que falte de GStreamer y PipeWire. El paquete sirve para la versión
# de Ubuntu en la que se compila y las posteriores (depende de su glibc).
#
# Marca: la de brand.env, como en build.rs (sin él, Midulive). El paquete y el
# ejecutable se llaman como la app, en minúsculas. Lanzador y AppStream salen de
# packaging/linux/<APP_ID>.desktop y .metainfo.xml; el icono, de
# packaging/linux/<APP_ID>.png si existe y, si no, de resources/AppIcon.icns.
#
# Requiere dpkg-dev (dpkg-shlibdeps) y Pillow (python3-pil) para el icono.
set -eu
umask 022
cd "$(dirname "$0")/.."

# Un ajuste de marca: el del entorno, el de brand.env o el de Midulive.
brand() {
	value=$(printenv "$1" || true)
	[ -n "$value" ] || value=$(sed -n "s/^$1=//p" brand.env 2>/dev/null | tr -d '"' | tail -1)
	printf '%s' "${value:-$2}"
}
APP_NAME=$(brand MIDULIVE_APP_NAME Midulive)
APP_ID=$(brand MIDULIVE_APP_ID dev.midu.midulive)
APP_REPO=$(brand MIDULIVE_APP_REPO https://github.com/midudev/midulive)
PACKAGE=$(printf '%s' "$APP_NAME" | tr 'A-Z' 'a-z' | tr -c 'a-z0-9.+-' '-')
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=$(dpkg --print-architecture)
ROOT="dist/deb/${PACKAGE}_${VERSION}_${ARCH}"
DEB="dist/${PACKAGE}_${VERSION}_${ARCH}.deb"

for f in "$APP_ID.desktop" "$APP_ID.metainfo.xml"; do
	[ -f "packaging/linux/$f" ] || { echo "Error: falta packaging/linux/$f" >&2; exit 1; }
done
command -v dpkg-shlibdeps >/dev/null || { echo "Error: falta dpkg-shlibdeps (sudo apt install dpkg-dev)" >&2; exit 1; }
python3 -I -c 'import PIL' 2>/dev/null || { echo "Error: falta Pillow (sudo apt install python3-pil)" >&2; exit 1; }

# Sin Client ID de Twitch el paquete funciona, pero no puede iniciar sesión en
# Twitch (emitir con la clave de emisión sí).
if [ -z "${MIDULIVE_TWITCH_CLIENT_ID:-}" ] && ! grep -Eq '^MIDULIVE_TWITCH_CLIENT_ID=.+' .env.local 2>/dev/null; then
	echo "Aviso: sin MIDULIVE_TWITCH_CLIENT_ID (en el entorno o en .env.local) no se podrá iniciar sesión en Twitch" >&2
fi

# Quien firma el paquete: MIDULIVE_DEB_MAINTAINER o, si no, el autor de git.
MAINTAINER=${MIDULIVE_DEB_MAINTAINER:-"$(git config user.name) <$(git config user.email)>"}

cargo build --release

rm -rf "$ROOT" "$DEB" "$DEB.sha256"
install -Dm755 target/release/midulive "$ROOT/usr/bin/$PACKAGE"
install -Dm644 "packaging/linux/$APP_ID.desktop" "$ROOT/usr/share/applications/$APP_ID.desktop"
install -Dm644 "packaging/linux/$APP_ID.metainfo.xml" "$ROOT/usr/share/metainfo/$APP_ID.metainfo.xml"

# El icono, en los tamaños de hicolor.
python3 -I - "$ROOT/usr/share/icons/hicolor" "$APP_ID" <<'EOF'
import sys
from pathlib import Path
from PIL import Image

out, app_id = Path(sys.argv[1]), sys.argv[2]
own = Path(f"packaging/linux/{app_id}.png")
if own.is_file():
    icon = Image.open(own)
else:
    icon = Image.open("resources/AppIcon.icns")
    icon.size = (512, 512)
    icon.load(scale=2)  # la más grande: 1024 px
for size in (16, 24, 32, 48, 64, 128, 256, 512):
    path = out / f"{size}x{size}" / "apps" / f"{app_id}.png"
    path.parent.mkdir(parents=True, exist_ok=True)
    icon.resize((size, size), Image.LANCZOS).save(path, optimize=True)
EOF

DOC="$ROOT/usr/share/doc/$PACKAGE"
install -d "$DOC"
if [ "$APP_NAME" = Midulive ]; then
	COPYRIGHT="2026 Miguel Ángel Durán (midudev)"
	BASED=""
else
	COPYRIGHT="2026 Miguel Ángel Durán (midudev)
           2026 The $APP_NAME contributors"
	BASED="Based on Midulive by midudev (https://github.com/midudev/midulive)."
fi
cat > "$DOC/copyright" <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: $APP_NAME
Source: $APP_REPO
${BASED:+Comment: $APP_NAME is a modified version of Midulive. $BASED}

Files: *
Copyright: $COPYRIGHT
License: GPL-3.0-only
 On Debian systems, the full text of the GNU General Public License version 3
 is in /usr/share/common-licenses/GPL-3. Additional terms under section 7
 (attribution, trademarks) are in NOTICE.md; the licenses of the bundled Rust
 crates are in THIRD_PARTY_LICENSES.md.gz, both in this folder.
EOF
install -m644 NOTICE.md TRADEMARKS.md "$DOC/"
gzip -9n < THIRD_PARTY_LICENSES.md > "$DOC/THIRD_PARTY_LICENSES.md.gz"
chmod 644 "$DOC/copyright" "$DOC/THIRD_PARTY_LICENSES.md.gz"

# Bibliotecas enlazadas: las calcula dpkg-shlibdeps, que pide un debian/control.
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/debian"
printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$PACKAGE" "$PACKAGE" > "$WORK/debian/control"
BIN="$(pwd)/$ROOT/usr/bin/$PACKAGE"
SHLIBS=$(cd "$WORK" && dpkg-shlibdeps -O "$BIN" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')

# Lo que se carga en marcha (y dpkg-shlibdeps no ve):
#   plugins-base/good: decodebin3, appsink, conversiones, v4l2src, jpegdec, pulsesrc
#   pipewire: pantalla, ventanas y micrófono; libav: AAC; ugly: x264 sin GPU
#   libvulkan1: el compositor; xdg-desktop-portal: elegir pantalla o ventana
#   plugins-bad: NVENC; plugins-extra: VA-API (en Ubuntu < 25.04 va en plugins-bad)
#   pipewire-bin: pw-dump, para el audio de cada aplicación en el mezclador
DEPENDS="$SHLIBS, gstreamer1.0-plugins-base, gstreamer1.0-plugins-good, gstreamer1.0-pipewire, gstreamer1.0-libav, gstreamer1.0-plugins-ugly, libvulkan1, xdg-desktop-portal"
RECOMMENDS="gstreamer1.0-plugins-bad, gstreamer1.0-plugins-extra, pipewire-bin"

install -d "$ROOT/DEBIAN"
cat > "$ROOT/DEBIAN/control" <<EOF
Package: $PACKAGE
Version: $VERSION
Architecture: $ARCH
Maintainer: $MAINTAINER
Installed-Size: $(du -sk --exclude=DEBIAN "$ROOT" | cut -f1)
Depends: $DEPENDS
Recommends: $RECOMMENDS
Section: video
Priority: optional
Homepage: $APP_REPO
Description: Go live everywhere at once
 A native alternative to OBS, written in Rust. Streams to YouTube, Twitch,
 Kick and other platforms at the same time, with a horizontal and a vertical
 canvas, cameras, screen and window capture, text, images and video files.
EOF
[ -z "$BASED" ] || printf ' .\n %s\n' "$BASED" >> "$ROOT/DEBIAN/control"

dpkg-deb --root-owner-group --build "$ROOT" "$DEB" >/dev/null
(cd dist && sha256sum "$(basename "$DEB")" > "$(basename "$DEB").sha256")
echo "$DEB"
