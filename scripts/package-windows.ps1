# Empaqueta la app para Windows como carpeta portable, ZIP e instalador:
#   dist\<Nombre>\bin\<nombre>.exe   la app, junto a las DLL de GStreamer
#   dist\<Nombre>\lib\gstreamer-1.0  los plugins
#   dist\<Nombre>\libexec\...        gst-plugin-scanner
# GStreamer es reubicable en Windows: busca sus plugins relativos a su DLL, así
# que la carpeta funciona en cualquier sitio sin instalar GStreamer.
#
# El instalador (dist\<Nombre>-<versión>-windows-x86_64-setup.exe) sale de
# packaging\windows\installer.iss con Inno Setup 6 (ISCC), si está instalado
# (`choco install innosetup`). Con REQUIRE_INSTALLER=1, que no esté es un error.
#
# Necesita el runtime y el devel de GStreamer (MSVC, x86_64) y su ruta en
# GST_ROOT (la carpeta con bin\, lib\ y libexec\). Uso:
#   $env:GST_ROOT = "C:\gstreamer\1.0\msvc_x86_64"; .\scripts\package-windows.ps1
# -LocalTrial conserva la instalación estable y actualiza sólo Streamlet Prueba.
param([switch]$LocalTrial)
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
$appId = Brand "MIDULIVE_APP_ID" "dev.midu.midulive"
$appRepo = Brand "MIDULIVE_APP_REPO" "https://github.com/midudev/midulive"
$exeName = $appName.ToLower()
$icon = "packaging\windows\$appId.ico"
if ($LocalTrial) {
    if ($appName -ne 'Streamlet') { throw 'La instalación de prueba requiere la marca Streamlet' }
    # La carpeta y el desinstalador van separados. El binario conserva el
    # nombre y las escenas de Streamlet, como en las pruebas de la 0.8.8.
    $appName = 'Streamlet Prueba'
    $appId = 'io.github.waar19.streamlet.bitrate-test'
}
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $env:GST_ROOT -or -not (Test-Path "$env:GST_ROOT\bin")) { throw "Falta GST_ROOT con el runtime de GStreamer" }

cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build falló" }

$out = "dist\$appName"
if ([IO.Path]::GetFileName($appName) -ne $appName -or $appName -in '.', '..' -or !$appName.Trim()) {
    throw 'Nombre de carpeta de distribución no válido'
}
if (Test-Path -LiteralPath $out) {
    $existing = Get-Item -LiteralPath $out -Force
    if (!$existing.PSIsContainer -or ($existing.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $existing.Parent.FullName -ne (Resolve-Path -LiteralPath 'dist').Path) {
        throw 'La carpeta de distribución no es un directorio local de dist'
    }
    Remove-Item -LiteralPath $existing.FullName -Recurse -Force
}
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
function Write-Sha256($file) {
    # Windows PowerShell sin el módulo Utility también debe poder empaquetar.
    $stream = [IO.File]::OpenRead((Resolve-Path $file).Path)
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $hex = [BitConverter]::ToString($sha.ComputeHash($stream)).Replace("-", "").ToLowerInvariant()
    } finally {
        $sha.Dispose()
        $stream.Dispose()
    }
    "$hex  $(Split-Path $file -Leaf)" | Out-File -Encoding ascii "$file.sha256"
}
Write-Sha256 $zip
Write-Output $zip

# Instalador.
$iscc = (Get-Command iscc -ErrorAction SilentlyContinue).Source
if (-not $iscc) {
    $iscc = @("${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe", "$env:ProgramFiles\Inno Setup 6\ISCC.exe", "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe") |
        Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $iscc -or -not (Test-Path $icon)) {
    $why = if (-not $iscc) { "no está Inno Setup 6 (ISCC)" } else { "falta $icon" }
    if ($env:REQUIRE_INSTALLER) { throw "Sin instalador: $why" }
    Write-Warning "Sin instalador: $why"
    return
}
& $iscc /Qp "/DAppName=$appName" "/DAppId=$appId" "/DAppVersion=$version" "/DAppRepo=$appRepo" "/DExeName=$exeName.exe" `
    "/DSourceDir=$((Resolve-Path $out).Path)" "/DIconFile=$((Resolve-Path $icon).Path)" "/DOutputDir=$((Resolve-Path dist).Path)" `
    packaging\windows\installer.iss
if ($LASTEXITCODE -ne 0) { throw "ISCC falló ($LASTEXITCODE)" }
$setup = "dist\$appName-$version-windows-x86_64-setup.exe"
Write-Sha256 $setup
Write-Output $setup
