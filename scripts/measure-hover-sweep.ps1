param(
    [Parameter(Mandatory)][ValidateSet('nak', 'chrome', 'firefox')][string]$Target,
    [string]$Nak = '',
    [string]$Pack = '',
    [ValidateSet('interpreter', 'jit')][string]$Engine = 'jit',
    [ValidateSet('', 'fifo', 'mailbox', 'immediate')][string]$Present = '',
    [string]$Dist = '',
    [ValidateSet('plain', 'content-visibility', 'virtual')][string]$Mode = 'plain',
    [string]$BrowserPath = '',
    [ValidateSet('grid', 'masonry')][string]$Layout = 'grid',
    [int]$Buttons = 5,
    [int]$Sweeps = 10,
    [double]$IntervalMs = 16,
    [int]$StepPixels = 8,
    [double]$SettleSeconds = 3
)

$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'dashboard\DashboardTarget.psm1') -Force

$launch = @{
    Target = $Target; Nak = $Nak; Pack = $Pack; Engine = $Engine; Present = $Present
    Dist = $Dist; Mode = $Mode; BrowserPath = $BrowserPath; Layout = $Layout
}

Invoke-Scenario 'hover-sweep' $launch {
    param($opened, $rows)
    Start-Sleep -Seconds $SettleSeconds
    Assert-InputReaches $opened
    $centers = @(Find-OpenButtons $opened $Buttons | Sort-Object X | ForEach-Object {
            , @(($_.X + [int]($_.Width / 2)), ($_.Y + [int]($_.Height / 2)))
        })
    $xs = [Collections.Generic.List[int]]::new()
    $ys = [Collections.Generic.List[int]]::new()
    for ($sweep = 0; $sweep -lt $Sweeps; $sweep++) {
        $stops = if ($sweep % 2 -eq 0) { $centers } else { $centers[($centers.Count - 1)..0] }
        for ($leg = 0; $leg + 1 -lt $stops.Count; $leg++) {
            $from = $stops[$leg]
            $to = $stops[$leg + 1]
            $distance = [Math]::Sqrt([Math]::Pow($to[0] - $from[0], 2) + [Math]::Pow($to[1] - $from[1], 2))
            $moves = [Math]::Max(1, [int][Math]::Ceiling($distance / $StepPixels))
            for ($move = 0; $move -lt $moves; $move++) {
                $xs.Add($from[0] + [int](($to[0] - $from[0]) * $move / $moves))
                $ys.Add($from[1] + [int](($to[1] - $from[1]) * $move / $moves))
            }
        }
    }
    $isPage = $opened.Kind -ne 'nak'
    if ($isPage) {
        Install-PageProbe $opened 'page-frame-probe.js'
        Invoke-PageScript $opened 'window.dashboardFrameProbe.reset()' | Out-Null
    }
    $before = Read-ProcessTree $opened
    $run = [DashboardMeasure.Desktop]::RunCursorPath($opened.Window, $xs.ToArray(), $ys.ToArray(), $IntervalMs)
    $probe = if ($isPage) { Invoke-PageJson $opened 'window.dashboardFrameProbe.read()' }
    $after = Read-ProcessTree $opened
    Assert-RunCompleted $run

    $cpuMs = Measure-CpuBetween $before $after
    Add-Row $rows 'open_buttons_swept' $centers.Count
    Add-Row $rows 'sweeps' $Sweeps "each one enters and leaves every button once"
    Add-Row $rows 'cursor_interval_asked' $IntervalMs 'ms'
    Add-Row $rows 'cursor_moves' $run.Sent
    Add-Row $rows 'elapsed' ($run.ElapsedMs / 1000.0) 's'
    Add-Row $rows 'cpu_time' $cpuMs 'ms, all processes of the target, through the two process snapshots'
    Add-Row $rows 'cpu_time_per_cursor_move' ($cpuMs / [Math]::Max(1, $run.Sent)) 'ms'
    if ($isPage) {
        Add-Row $rows 'page_pointer_moves' $probe.pointerMoves
        Add-FrameProbeRows $rows $probe
    }
}
