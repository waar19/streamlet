# Banco RTMP local para Windows. No lee la configuración real ni abre Twitch/Kick.
# Requiere target/bench-windows-proxy.exe y ffmpeg en WSL o -Receiver con
# el ejecutable de pruebas de cargo test --bin midulive --no-run.
# Uso: .\scripts\bench-windows-network.ps1 -Mode dynamic -Video C:\ruta\movimiento.mp4
param(
    [ValidateSet('fixed', 'dynamic')][string]$Mode = 'dynamic',
    [string]$OutDir = 'target/bench-windows-network',
    [string]$Receiver,
    [string]$Executable,
    [Parameter(Mandatory = $true)][string]$Video
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$out = Join-Path $root $OutDir
New-Item -ItemType Directory -Force -Path $out | Out-Null
$exe = if ($Executable) { (Resolve-Path -LiteralPath $Executable).Path } else { Join-Path $root 'dist/Streamlet/bin/streamlet.exe' }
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
$original = @{}
foreach ($name in 'PATH', 'MIDULIVE_TCP_TRACE', 'MIDULIVE_LOG_DIR', 'MIDULIVE_CONFIG_DIR', 'TEMP', 'TMP') {
    $original[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}
try {
    if ($Receiver) {
        $rxExe = (Resolve-Path -LiteralPath $Receiver).Path
        $env:PATH = (Split-Path -Parent $exe) + ';' + $env:PATH
        $rxArgs = @('--ignored', '--nocapture', 'local_rtmp_receiver')
    } else {
        $rxExe = 'wsl.exe'
        $rxArgs = @(
            '--exec', 'timeout', '130s', 'ffmpeg', '-hide_banner', '-loglevel', 'error',
            '-listen', '1', '-i', 'rtmp://0.0.0.0:1936/live/selftest',
            '-c', 'copy', '-f', 'null', '-'
        )
    }
    $rx = Start-Process -FilePath $rxExe -ArgumentList $rxArgs -WindowStyle Hidden -PassThru -RedirectStandardOutput "$prefix-receiver.out" -RedirectStandardError "$prefix-receiver.err"
    Start-Sleep -Seconds 2
    if ($rx.HasExited) { throw 'El receptor cerró antes de recibir la prueba.' }
    $proxy = Start-Process -FilePath $proxyExe -WorkingDirectory $root -WindowStyle Hidden -PassThru -RedirectStandardOutput "$prefix-proxy.out" -RedirectStandardError "$prefix-proxy.err"
    Start-Sleep -Seconds 1
    if ($proxy.HasExited) { throw 'El proxy cerró antes de recibir la prueba.' }
    $env:TEMP = (New-Item -ItemType Directory -Path "$prefix-temp").FullName
    $env:TMP = $env:TEMP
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
    if ($Receiver -and ($rx.ExitCode -ne 0 -or !(Select-String -LiteralPath "$prefix-receiver.out" -Pattern 'RTMP local H264=' -Quiet))) {
        throw 'El receptor local no validó la publicación. Revisa los registros del banco.'
    }
    # ffmpeg puede informar un error de demux al cerrarse RTMP sin un trailer FLV.
    # La validez de la pasada se comprueba con el exit del selftest y los logs.
} finally {
    foreach ($name in $original.Keys) { [Environment]::SetEnvironmentVariable($name, $original[$name], 'Process') }
    foreach ($p in @($proxy, $rx)) {
        if ($null -ne $p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
    }
}
