# Cruza el CSV de PresentMon 2 (--qpc_time) con --window-phases en el mismo equipo.
param(
    [Parameter(Mandatory)][string]$Csv,
    [Parameter(Mandatory)][string]$Log,
    [Parameter(Mandatory)][int]$GamePid
)
$ErrorActionPreference = 'Stop'
$frames = @(Import-Csv -LiteralPath $Csv | Where-Object { $_.ProcessID -eq $GamePid })
if (!$frames.Count) { throw 'Sin cuadros del PID solicitado.' }
$columns = $frames[0].PSObject.Properties.Name
if ('CPUStartQPC' -notin $columns -or 'DisplayedTime' -notin $columns -or 'SwapChainAddress' -notin $columns) {
    throw 'Se necesita PresentMon 2 con --qpc_time y seguimiento de pantalla.'
}
# Omitir cadenas auxiliares (por ejemplo, las de una interfaz superpuesta).
$main = $frames | Group-Object SwapChainAddress | Sort-Object Count -Descending | Select-Object -First 1
$hz = [Diagnostics.Stopwatch]::Frequency
$ranges = [ordered]@{}
$last = 0L
$phase = ''
foreach ($line in Get-Content -LiteralPath $Log -Encoding UTF8) {
    if ($line -match 'FASE (\S+) qpc=(\d+)') {
        $phase = $Matches[1]
        $last = [long]$Matches[2]
    } elseif ($line -match 'MUESTRA (\S+) t=(\d+) qpc=(\d+) foco=(\d+)/10') {
        $end = [long]$Matches[3]
        # Dos segundos de margen al cambiar de fase. Excluir segundos sin foco.
        if ($Matches[1] -eq $phase -and [int]$Matches[2] -gt 2 -and $Matches[4] -eq '10' -and
            $end -gt $last -and $end - $last -le 1.5 * $hz) {
            if (!$ranges.Contains($phase)) { $ranges[$phase] = [Collections.Generic.List[object]]::new() }
            $ranges[$phase].Add(@($last, $end))
        }
        $last = $end
    }
}
if (!$ranges.Count) { throw 'Sin muestras estables con el juego en primer plano.' }
$shown = foreach ($f in $main.Group) {
    $ms = 0.0
    if ([double]::TryParse($f.DisplayedTime, [Globalization.NumberStyles]::Float,
        [Globalization.CultureInfo]::InvariantCulture, [ref]$ms) -and $ms -gt 0) {
        [pscustomobject]@{ Qpc=[long]$f.CPUStartQPC; Ms=$ms }
    }
}
foreach ($name in $ranges.Keys) {
    $periods = $ranges[$name]
    $index = 0
    $values = @(foreach ($frame in $shown) {
        while ($index -lt $periods.Count -and $frame.Qpc -ge $periods[$index][1]) { $index++ }
        if ($index -ge $periods.Count) { break }
        if ($frame.Qpc -ge $periods[$index][0]) { $frame.Ms }
    })
    if (!$values.Count) { throw "Sin cuadros visibles para $name. Comprueba los QPC y el PID." }
    [array]::Sort($values)
    $sum = ($values | Measure-Object -Sum).Sum
    $duration = ($periods | ForEach-Object { ($_[1] - $_[0]) / $hz } | Measure-Object -Sum).Sum
    [pscustomobject]@{
        Fase = $name
        Segundos = [math]::Round($duration, 2)
        Cuadros = $values.Count
        FPS = [math]::Round(1000 * $values.Count / $sum, 2)
        P99ms = $values[[math]::Ceiling(0.99 * $values.Count) - 1]
        Mayor33ms = @($values | Where-Object { $_ -gt (1000 / 30) }).Count
        Mayor50ms = @($values | Where-Object { $_ -gt 50 }).Count
        CoberturaPct = [math]::Round($sum / (10 * $duration), 1)
    }
}
