# Banco RTMP local para Windows. No lee la configuración real ni abre Twitch/Kick.
# Requiere ffmpeg en WSL y target/bench-windows-proxy.exe (ver .rs vecino).
# Uso: .\scripts\bench-windows-network.ps1 -Mode dynamic -Video C:\ruta\movimiento.mp4
param(
    [ValidateSet('fixed', 'dynamic')][string]$Mode = 'dynamic',
    [string]$OutDir = 'target/bench-windows-network',
    [Parameter(Mandatory = $true)][string]$Video
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$out = Join-Path $root $OutDir
New-Item -ItemType Directory -Force -Path $out | Out-Null
$exe = Join-Path $root 'dist/Streamlet/bin/streamlet.exe'
$proxyExe = Join-Path $root 'target/bench-windows-proxy.exe'
$video = (Resolve-Path -LiteralPath $Video).Path
foreach ($path in @($exe, $proxyExe, $video)) {
    if (-not (Test-Path -LiteralPath $path)) { throw "Falta $path" }
}
if (Get-Process streamlet, midulive -ErrorAction SilentlyContinue) {
    throw 'Streamlet está abierto: no iniciar el banco mientras pueda haber un directo.'
}
$tag = Get-Date -Format 'yyyyMMdd-HHmmss'
$prefix = Join-Path $out "$tag-$Mode"
$rx = $null
$proxy = $null
try {
    $rx = Start-Process -FilePath 'wsl.exe' -ArgumentList @(
        '--exec', 'timeout', '130s', 'ffmpeg', '-hide_banner', '-loglevel', 'error',
        '-listen', '1', '-i', 'rtmp://0.0.0.0:1936/live/selftest',
        '-c', 'copy', '-f', 'null', '-'
    ) -WindowStyle Hidden -PassThru -RedirectStandardOutput "$prefix-receiver.out" -RedirectStandardError "$prefix-receiver.err"
    Start-Sleep -Seconds 2
    $proxy = Start-Process -FilePath $proxyExe -WorkingDirectory $root -WindowStyle Hidden -PassThru -RedirectStandardOutput "$prefix-proxy.out" -RedirectStandardError "$prefix-proxy.err"
    Start-Sleep -Seconds 1
    $env:PATH = 'C:\src\streamlet-gstreamer\runtime\bin;' + $env:PATH
    $env:MIDULIVE_TCP_TRACE = '1'
    $env:MIDULIVE_LOG_DIR = "$prefix-log"
    $env:MIDULIVE_CONFIG_DIR = "$prefix-config"
    $args = @('--selftest', 'rtmp://127.0.0.1:1935/live', 'selftest', '--secs', '100', '--kbps', '2800', '--perf', '--video', ('"' + $video + '"'), '--video-full')
    if ($Mode -eq 'fixed') { $args += '--fixed-bitrate' }
    $app = Start-Process -FilePath $exe -ArgumentList $args -WorkingDirectory $root -WindowStyle Hidden -PassThru -Wait -RedirectStandardOutput "$prefix-app.out" -RedirectStandardError "$prefix-app.err"
    "modo=$Mode exit=$($app.ExitCode) archivos=$prefix"
    if ($app.ExitCode -ne 0) { throw "Selftest falló con exit $($app.ExitCode)" }
    if (-not $proxy.WaitForExit(10000)) { throw 'El proxy no terminó tras el selftest.' }
    $proxy.Refresh()
    if ($null -ne $proxy.ExitCode -and $proxy.ExitCode -ne 0) { throw "El proxy falló con exit $($proxy.ExitCode)" }
    if (-not $rx.WaitForExit(10000)) { throw 'El receptor RTMP no terminó tras el selftest.' }
    # ffmpeg puede informar un error de demux al cerrarse RTMP sin un trailer FLV.
    # La validez de la pasada se comprueba con el exit del selftest y los logs.
} finally {
    Remove-Item Env:MIDULIVE_TCP_TRACE -ErrorAction SilentlyContinue
    Remove-Item Env:MIDULIVE_LOG_DIR -ErrorAction SilentlyContinue
    Remove-Item Env:MIDULIVE_CONFIG_DIR -ErrorAction SilentlyContinue
    foreach ($p in @($proxy, $rx)) {
        if ($null -ne $p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
    }
}
