# Mide potencia de la tarjeta completa, incluida cualquier carga ajena al banco.
[CmdletBinding(DefaultParameterSetName='Run')]
param(
    [Parameter(Mandatory=$true)][string]$OutDir,
    [Parameter(Mandatory=$true,ParameterSetName='Run')][string]$Video,
    [Parameter(Mandatory=$true,ParameterSetName='Run')][ValidateRange(0,255)][int]$Adapter,
    [Parameter(ParameterSetName='Run')][string]$Probe = 'target/bench-wgc/debug/nvenc_probe.exe',
    [Parameter(Mandatory=$true,ParameterSetName='Analyze')][switch]$AnalyzeOnly
)
$ErrorActionPreference = 'Stop'
if (!$AnalyzeOnly) {
    if (Get-Process -Name streamlet*,midulive*,obs64,obs32,Streamlabs*,TikTokLiveStudio* -ErrorAction SilentlyContinue) {
        throw 'Cerrar las aplicaciones de emisión antes del banco local.'
    }
    $exe = (Resolve-Path -LiteralPath $Probe).Path
    $mp4 = (Resolve-Path -LiteralPath $Video).Path
    $devices = @(nvidia-smi --query-gpu=index --format=csv,noheader)
    if ($LASTEXITCODE -ne 0 -or $devices.Count -ne 1) {
        throw 'El banco requiere una sola GPU NVIDIA para asociar los sensores.'
    }
    $dir = (New-Item -ItemType Directory -Path $OutDir).FullName
    $app = Start-Process -FilePath $exe -ArgumentList @(('"' + $mp4 + '"'), $Adapter, 'power') -WindowStyle Hidden -PassThru -RedirectStandardOutput "$dir/phases.csv" -RedirectStandardError "$dir/err.txt"
    # El primer valor de potencia puede no estar estabilizado. Descartar
    # los primeros 4 s y el último segundo de cada tramo en el análisis.
    $timer = [Diagnostics.Stopwatch]::StartNew()
    nvidia-smi --query-gpu=timestamp,power.draw,temperature.gpu,utilization.gpu,utilization.encoder,clocks.gr,clocks_event_reasons.sw_thermal_slowdown --format=csv,noheader,nounits -l 1 |
        ForEach-Object {
            $ms = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
            "$ms,$_" | Add-Content -LiteralPath "$dir/sensors.csv" -Encoding UTF8
            if ($app.HasExited -or $timer.Elapsed.TotalSeconds -gt 260) { 'done' }
        } | Select-Object -First 1 | Out-Null
    if (!$app.WaitForExit(10000)) { throw "El banco no terminó. Revisar $dir/err.txt" }
    if ($app.ExitCode -ne 0) { throw "Falló el banco. Ver $dir/err.txt" }
}
$dir = (Resolve-Path -LiteralPath $OutDir).Path
$phases = @(Import-Csv -LiteralPath "$dir/phases.csv")
if ($phases.Count -ne 11) { throw 'Se esperaban tres controles y ocho tramos con NVENC.' }
$samples = Import-Csv -LiteralPath "$dir/sensors.csv" -Header ms,stamp,watts,temp,load,enc,mhz,thermal
$order = 0
$summary = foreach ($phase in $phases) {
    $order++
    if ([int]$phase.frames -ne 1080 -or [Math]::Abs([double]$phase.fps - 60) -gt 0.5) {
        throw "El tramo $order no completó las 1080 imágenes al ritmo previsto."
    }
    $start = [long]$phase.start_ms + 4000
    $stop = [long]$phase.end_ms - 1000
    $slice = @($samples | Where-Object { [long]$_.ms -ge $start -and [long]$_.ms -lt $stop })
    if ($slice.Count -lt 10) { throw "Pocas muestras en el tramo $order" }
    $mean = @{}
    foreach ($field in 'watts','temp','load','enc','mhz') {
        $values = $slice | ForEach-Object { [double]::Parse($_.$field, [Globalization.CultureInfo]::InvariantCulture) }
        $mean[$field] = [Math]::Round(($values | Measure-Object -Average).Average, 3)
        if ($field -eq 'watts') {
            $sorted = @($values | Sort-Object)
            $lo = [int][Math]::Floor(($sorted.Count - 1) / 2)
            $hi = [int][Math]::Floor($sorted.Count / 2)
            $medianPower = [Math]::Round(($sorted[$lo] + $sorted[$hi]) / 2, 3)
        }
    }
    [pscustomobject]@{
        Order = $order
        Preset = $phase.preset
        Pass = $phase.multi
        Frames = $phase.frames
        FPS = $phase.fps
        Samples = $slice.Count
        Watts = $mean.watts
        MedianW = $medianPower
        Celsius = $mean.temp
        GPU = $mean.load
        Encode = $mean.enc
        MHz = $mean.mhz
        Thermal = @($slice | Where-Object { $_.thermal.Trim() -eq 'Active' }).Count
    }
}
$csv = @{}
if ($PSVersionTable.PSVersion.Major -lt 6) { $csv.NoTypeInformation = $true }
# Usar punto decimal en los tres CSV incluso con la configuración regional de Windows en español.
$summary | ForEach-Object {
    $row = $_.PSObject.Copy()
    foreach ($field in 'Watts','MedianW','Celsius','GPU','Encode','MHz') {
        $row.$field = $row.$field.ToString([Globalization.CultureInfo]::InvariantCulture)
    }
    $row
} | Export-Csv -LiteralPath "$dir/summary.csv" -Encoding UTF8 @csv
$summary
