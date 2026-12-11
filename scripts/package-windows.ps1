# Empaqueta la app para Windows como carpeta portable y ZIP:
#   dist\<Nombre>\bin\<nombre>.exe   la app, junto a las DLL de GStreamer
#   dist\<Nombre>\lib\gstreamer-1.0  los plugins
#   dist\<Nombre>\libexec\...        gst-plugin-scanner
# GStreamer es reubicable en Windows: busca sus plugins relativos a su DLL, así
# que la carpeta funciona en cualquier sitio sin instalar GStreamer.
#
# Necesita el runtime y el devel de GStreamer (MSVC, x86_64) y su ruta en
# GST_ROOT (la carpeta con bin\, lib\ y libexec\). Uso:
#   $env:GST_ROOT = "C:\gstreamer\1.0\msvc_x86_64"; .\scripts\package-windows.ps1
$ErrorActionPreference = "Stop"

function Brand($key, $default) {
    $value = [Environment]::GetEnvironmentVariable($key)
    if ($value) { return $value }
    if (Test-Path brand.env) {
        $line = Select-String -Path brand.env -Pattern "^$key=(.*)$" | Select-Object -First 1
        if ($line) { return $line.Matches[0].Groups[1].Value.Trim() }
    }
    return $default
}

$appName = Brand "MIDULIVE_APP_NAME" "Midulive"
$exeName = $appName.ToLower()
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $env:GST_ROOT -or -not (Test-Path "$env:GST_ROOT\bin")) { throw "Falta GST_ROOT con el runtime de GStreamer" }

cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build falló" }

$out = "dist\$appName"
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force "$out\bin", "$out\lib" | Out-Null

Copy-Item "target\release\midulive.exe" "$out\bin\$exeName.exe"
Copy-Item "$env:GST_ROOT\bin\*.dll" "$out\bin\"
Copy-Item -Recurse "$env:GST_ROOT\lib\gstreamer-1.0" "$out\lib\gstreamer-1.0"
# Sólo los plugins (DLL): fuera los .lib/.pdb/.pc del devel.
Get-ChildItem "$out\lib\gstreamer-1.0" -Recurse -Exclude *.dll | Where-Object { -not $_.PSIsContainer } | Remove-Item
# Plugins que necesitan un runtime propietario que la app no usa: NDI tarda
# segundos en arrancar su proveedor de dispositivos y retrasa la lista de micros.
foreach ($plugin in "gstndi.dll") {
    Remove-Item -ErrorAction SilentlyContinue "$out\lib\gstreamer-1.0\$plugin"
}
if (Test-Path "$env:GST_ROOT\libexec\gstreamer-1.0") {
    New-Item -ItemType Directory -Force "$out\libexec" | Out-Null
    Copy-Item -Recurse "$env:GST_ROOT\libexec\gstreamer-1.0" "$out\libexec\gstreamer-1.0"
}
foreach ($doc in "LICENSE", "NOTICE.md", "TRADEMARKS.md", "THIRD_PARTY_LICENSES.md") {
    if (Test-Path $doc) { Copy-Item $doc "$out\" }
}

$zip = "dist\$appName-$version-windows-x86_64.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive -Path $out -DestinationPath $zip
(Get-FileHash $zip -Algorithm SHA256).Hash.ToLower() + "  " + (Split-Path $zip -Leaf) | Out-File -Encoding ascii "$zip.sha256"
Write-Output $zip
