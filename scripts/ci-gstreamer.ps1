# Descarga los MSI de GStreamer (runtime y devel, MSVC x86_64) para la CI de
# Windows y comprueba su SHA-256. Con -Install, además los instala.
#
# Chocolatey los baja del mismo sitio en un solo intento: si está caído, la CI
# falla. Aquí se reintenta y lo ya descargado (la caché de GitHub) se aprovecha
# sin tocar la red. Para cambiar de versión: $version y las dos sumas.
param(
    [Parameter(Mandatory)][string]$Dir,
    [switch]$Install,
    [string]$BaseUrl = "https://gstreamer.freedesktop.org/data/pkg/windows",
    [int]$Retries = 6,
    [int]$RetryDelay = 20
)
$ErrorActionPreference = "Stop"

$version = "1.26.9"
$packages = [ordered]@{
    "gstreamer-1.0-msvc-x86_64-$version.msi"       = "ef56a1e9077c6cadcf8384369d1e435a0f3bc0d5a26594773256cffe79f40ecb"
    "gstreamer-1.0-devel-msvc-x86_64-$version.msi" = "79c7ca2a5013181d94a2c823ef1c8a575f3e036e813633dc3e5ac3d393581a15"
}

function Test-Package($path, $sha) {
    (Test-Path $path) -and ((Get-FileHash -Algorithm SHA256 $path).Hash -eq $sha)
}

New-Item -ItemType Directory -Force $Dir | Out-Null
$Dir = (Resolve-Path $Dir).Path

foreach ($name in $packages.Keys) {
    $path = Join-Path $Dir $name
    if (Test-Package $path $packages[$name]) { Write-Output "Ya descargado: $name"; continue }
    $url = "$BaseUrl/$version/msvc/$name"
    Write-Output "Descargando $url"
    # Con --retry-all-errors también se reintentan los 404: el servidor los ha
    # devuelto durante una caída con el archivo publicado.
    curl.exe --fail --location --silent --show-error --connect-timeout 20 --max-time 900 `
        --retry $Retries --retry-delay $RetryDelay --retry-all-errors --output "$path.part" $url
    if ($LASTEXITCODE -ne 0) { throw "No se pudo descargar $url (curl $LASTEXITCODE). Si el sitio de GStreamer no responde, repite la CI más tarde" }
    if (-not (Test-Package "$path.part" $packages[$name])) { throw "La suma SHA-256 de $name no coincide" }
    Move-Item -Force "$path.part" $path
}

if ($Install) {
    foreach ($name in $packages.Keys) {
        $log = Join-Path $Dir "$name.log"
        $msi = Join-Path $Dir $name
        $p = Start-Process msiexec -Wait -PassThru -ArgumentList "/i `"$msi`" ADDLOCAL=ALL /qn /norestart /l*v `"$log`""
        if ($p.ExitCode -ne 0) { Get-Content $log -Tail 60; throw "No se pudo instalar $name (msiexec $($p.ExitCode))" }
        Write-Output "Instalado: $name"
    }
}
