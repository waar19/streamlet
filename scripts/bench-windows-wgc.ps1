# Compara las dos fuentes D3D11 con la misma ventana local y sin audio ni red.
param(
    [Parameter(Mandatory=$true)][string]$Executable,
    [Parameter(Mandatory=$true)][uint32]$Window,
    [Parameter(Mandatory=$true)][string]$OutDir,
    [ValidateSet('normal','native','eco','eco-p2','eco-clock','eco-clock-p2','eco-amf')][string[]]$Routes = @('normal','native'),
    [ValidateSet('1080p60','720p60','scaled-480p')][string]$Profile = '1080p60',
    [ValidateRange(5,60)][int]$Seconds = 6,
    [ValidateRange(5,300)][int]$RecordSeconds = $Seconds,
    [switch]$RamFallback,
    [switch]$AdaptiveWgc
)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $Executable).Path
$out = (New-Item -ItemType Directory -Path $OutDir).FullName
$saved = @{}
foreach ($key in 'TEMP','TMP','MIDULIVE_CONFIG_DIR','MIDULIVE_LOG_DIR','STREAMLET_DIRECT_VIDEO','STREAMLET_NATIVE_WGC','STREAMLET_GPU_ECO','STREAMLET_NVENC_P2','STREAMLET_WGC_ARRIVAL','STREAMLET_DIRECT_ENCODER','STREAMLET_ADAPTIVE_WGC') {
    $saved[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
}
try {
    $index = 0
    foreach ($route in $Routes) {
        if (Get-Process streamlet*,midulive*,obs64 -ErrorAction SilentlyContinue) {
            throw 'Cierra las aplicaciones de emisión antes de ejecutar el banco local.'
        }
        $index++
        $path = (New-Item -ItemType Directory -Path (Join-Path $out "$index-$route")).FullName
        $env:TMP = $env:TEMP = $path
        $env:MIDULIVE_LOG_DIR = $path
        $env:MIDULIVE_CONFIG_DIR = Join-Path $path 'config'
        $env:STREAMLET_DIRECT_VIDEO = '1'
        $env:STREAMLET_NATIVE_WGC = if ($route -ne 'normal') {'1'} else {'0'}
        $useArrival = $route -in 'eco-clock','eco-clock-p2','eco-amf'
        $useP2 = $route -in 'eco-p2','eco-clock-p2'
        $env:STREAMLET_GPU_ECO = if ($route -eq 'eco' -or $useP2 -or $useArrival) {'1'} else {'0'}
        $env:STREAMLET_WGC_ARRIVAL = if ($useArrival) {'1'} else {'0'}
        $env:STREAMLET_ADAPTIVE_WGC = if ($AdaptiveWgc -and $useArrival -and $Profile -ne 'scaled-480p') {'1'} else {'0'}
        $encoder = if ($route -eq 'eco-amf') {'AMF'} else {'NVENC'}
        $env:STREAMLET_DIRECT_ENCODER = $encoder.ToLowerInvariant()
        $env:STREAMLET_NVENC_P2 = if ($useP2) {'1'} else {'0'}
        $options = @('--selftest','--window-phases','--window',$Window,'--secs',$Seconds,"--$Profile",'--timing-tsv')
        if ($RecordSeconds -ne $Seconds) { $options += @('--record-secs',$RecordSeconds) }
        if ($RamFallback) { $options += '--ram-fallback' }
        $app = Start-Process -FilePath $exe -ArgumentList $options -WindowStyle Hidden -PassThru -Wait -RedirectStandardOutput "$path/out.txt" -RedirectStandardError "$path/err.txt"
        if ($app.ExitCode -ne 0) { throw "Falló $route. Ver $path/err.txt" }
        $log = Get-Content -LiteralPath "$path/midulive.log" -Encoding UTF8
        if ($env:STREAMLET_ADAPTIVE_WGC -eq '1') {
            $changes = @($log -match 'WGC adaptativa')
            $changes | ForEach-Object { Write-Host $_ }
            if (!$changes.Count) { Write-Warning 'WGC no cambió el intervalo en esta toma.' }
        }
        if ($route -ne 'normal' -and (!($log -match 'WGC nativa iniciada') -or ($log -match 'Reintentando con la captura'))) {
            throw "La toma no usó la fuente nativa durante toda la prueba. Ver $path/midulive.log"
        }
        if ($useP2 -and (!($log -match 'NVENC preset=p2$') -or !($log -match 'NVENC multi-pass=disabled$'))) {
            throw 'El codificador no confirmó P2 con multi-pass desactivado'
        }
        if ($route -eq 'eco-clock' -and !($log -match 'NVENC preset=p4$')) {
            throw 'El codificador no confirmó el preset P4'
        }
        if ($useArrival -and !($log -match 'WGC nativa iniciada.*reloj_llegada=true')) {
            throw 'No se activó el reloj de llegada'
        }
        if (!($log -match "D3D11 directo: WGC .* $encoder en el adaptador ") -or
            (!$RamFallback -and ($log -match 'se pasa de D3D11 directo a la ruta por RAM'))) {
            throw "No se mantuvo la ruta directa con $encoder. Ver $path/midulive.log"
        }
        # Los porcentajes de motor son del PID. Potencia y temperatura son
        # del adaptador completo. Los sensores ausentes quedan en blanco.
        $samples = foreach ($line in $log) {
            if ($line -match 'GPU_PROCESO (\S+) t=(\d+) id=(\S+) render=([\d.]+) encode=([\d.]+) copy=([\d.]+) W_totales=(?:Some\(([\d.]+)\)|None) temperatura=(?:Some\(([\d.]+)\)|None) estado=(\S+)') {
                [pscustomobject]@{
                    Phase = $Matches[1]
                    Second = $Matches[2]
                    Adapter = $Matches[3]
                    Process3D = $Matches[4]
                    ProcessEncode = $Matches[5]
                    ProcessCopy = $Matches[6]
                    BoardWatts = $Matches[7]
                    BoardCelsius = $Matches[8]
                    Thermal = $Matches[9]
                }
            }
        }
        if ($samples) {
            $csvOptions = @{}
            if ($PSVersionTable.PSVersion.Major -lt 6) { $csvOptions.NoTypeInformation = $true }
            $samples | Export-Csv -LiteralPath "$path/gpu.csv" @csvOptions
        }
        $file = Get-ChildItem -Path "$path/midulive-selftest/*.timing.tsv" | Select-Object -First 1
        $rows = Import-Csv -LiteralPath $file.FullName -Delimiter "`t"
        foreach ($stage in 'WGC-ref','WGC-filter','WGC','NV12',$encoder,'salida','MP4') {
            $frames = @($rows | Where-Object stage -eq $stage)
            if (!$frames.Count -and $stage -in 'WGC-ref','WGC-filter','NV12','salida') { continue }
            if ($frames.Count -lt 2) { throw "Falta la traza de $stage" }
            $elapsed = ([long]$frames[-1].qpc - [long]$frames[0].qpc) / [double]$frames[0].hz
            $ptsSpanMs = [long]$frames[-1].pts_ms - [long]$frames[0].pts_ms
            $gaps = for ($i=1; $i -lt $frames.Count; $i++) {
                [long]$frames[$i].pts_ms - [long]$frames[$i-1].pts_ms
            }
            $sorted = @($gaps | Sort-Object)
            # El MP4 puede conservar PTS regulares aunque el hilo quede
            # bloqueado. Medir también la llegada real con el reloj de Windows.
            $hz = [double]$frames[0].hz
            $arrivals = [double[]]::new($frames.Count - 1)
            for ($i=1; $i -lt $frames.Count; $i++) {
                $arrivals[$i-1] = ([long]$frames[$i].qpc - [long]$frames[$i-1].qpc) * 1000.0 / $hz
            }
            [array]::Sort($arrivals)
            [pscustomobject]@{
                Route = $route
                Stage = $stage
                Frames = $frames.Count
                # FPS mide las llegadas al proceso. PtsFPS mide el tiempo del vídeo.
                FPS = [Math]::Round(($frames.Count-1)/$elapsed,3)
                PtsFPS = if ($ptsSpanMs -gt 0) { [Math]::Round(1000.0*($frames.Count-1)/$ptsSpanMs,3) }
                P99ms = $sorted[[Math]::Ceiling(0.99*$sorted.Count)-1]
                Over25ms = @($gaps | Where-Object { $_ -gt 25 }).Count
                Over50ms = @($gaps | Where-Object { $_ -gt 50 }).Count
                Invalid = @($gaps | Where-Object { $_ -le 0 }).Count
                ArrivalP99ms = [Math]::Round($arrivals[[Math]::Ceiling(0.99*$arrivals.Length)-1],2)
                ArrivalMaxMs = [Math]::Round($arrivals[-1],2)
                ArrivalOver50ms = @($arrivals | Where-Object { $_ -gt 50 }).Count
            }
        }
    }
} finally {
    foreach ($key in $saved.Keys) {
        [Environment]::SetEnvironmentVariable($key, $saved[$key], 'Process')
    }
}
