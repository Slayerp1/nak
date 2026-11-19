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
    [int]$Clicks = 50,
    [double]$IntervalMs = 250,
    [double]$HoldMs = 30,
    [double]$HoverSettleMs = 500,
    [double]$LeadMs = 12,
    [double]$WatchMs = 80,
    [int]$BarHeight = 100,
    [int]$CounterGrowthPx = 40,
    [double]$SettleSeconds = 3
)

$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'dashboard\DashboardTarget.psm1') -Force

$counterMarginPx = 3
$invariant = [Globalization.CultureInfo]::InvariantCulture
$launch = @{
    Target = $Target; Nak = $Nak; Pack = $Pack; Engine = $Engine; Present = $Present
    Dist = $Dist; Mode = $Mode; BrowserPath = $BrowserPath; Layout = $Layout
}

function Format-EachClick {
    param([double[]]$Values, [bool[]]$Seen)
    $parts = for ($index = 0; $index -lt $Values.Count; $index++) {
        if ($Seen[$index]) { $Values[$index].ToString('0.00', $invariant) } else { '-' }
    }
    return $parts -join ','
}

Invoke-Scenario 'click-to-screen' $launch {
    param($opened, $rows)
    Start-Sleep -Seconds $SettleSeconds
    Assert-InputReaches $opened
    $button = @(Find-OpenButtons $opened 1)[0]
    $x = $button.X + [int]($button.Width / 2)
    $y = $button.Y + [int]($button.Height / 2)
    $content = Get-ContentRect $opened
    $bandHeight = [Math]::Min($BarHeight, $button.Y - $content.Y - $counterMarginPx)
    $band = [DashboardMeasure.ScreenRect]::new($content.X, $content.Y, $content.Width, $bandHeight)
    $search = [DashboardMeasure.Desktop]::FindChangeOfOneClick($opened.Window, $x, $y, $band, $HoverSettleMs, $HoldMs, 2 * $IntervalMs)
    Assert-RunCompleted $search
    $counter = $search.Changed
    if ($counter.Width -eq 0) {
        throw [DashboardMeasure.ScenarioStopException]::new('a click on the first Open button changed nothing in the bar above the cards')
    }
    $left = [Math]::Max($content.X, $counter.X - $counterMarginPx)
    $top = [Math]::Max($content.Y, $counter.Y - $counterMarginPx)
    $right = [Math]::Min($content.X + $content.Width, $counter.X + $counter.Width + $CounterGrowthPx)
    $bottom = [Math]::Min($content.Y + $bandHeight, $counter.Y + $counter.Height + $counterMarginPx)
    $watched = [DashboardMeasure.ScreenRect]::new($left, $top, $right - $left, $bottom - $top)

    $before = Read-ProcessTree $opened
    $run = [DashboardMeasure.Desktop]::RunClicksWatchingScreen($opened.Window, $x, $y, $Clicks, $HoverSettleMs, $HoldMs, $IntervalMs, $watched, $LeadMs, $WatchMs)
    $after = Read-ProcessTree $opened
    Assert-RunCompleted $run

    $refreshMs = 1000.0 / [DashboardMeasure.Desktop]::ReadRefreshRate()
    $actsOnPress = $opened.Kind -eq 'nak'
    $seen = [bool[]]::new($run.Sent)
    $fromPress = [double[]]::new($run.Sent)
    $fromRelease = [double[]]::new($run.Sent)
    $fromTrigger = [Collections.Generic.List[double]]::new()
    $periods = [Collections.Generic.List[double]]::new()
    $sampleGaps = [Collections.Generic.List[double]]::new()
    $beforeRelease = 0
    for ($index = 0; $index -lt $run.Sent; $index++) {
        if ($run.ChangeMs[$index] -lt 0) { continue }
        $seen[$index] = $true
        $fromPress[$index] = $run.ChangeMs[$index] - $run.PressMs[$index]
        $fromRelease[$index] = $run.ChangeMs[$index] - $run.ReleaseMs[$index]
        if ($fromRelease[$index] -lt 0) { $beforeRelease++ }
        $latency = if ($actsOnPress) { $fromPress[$index] } else { $fromRelease[$index] }
        $fromTrigger.Add($latency)
        $periods.Add($latency / $refreshMs)
        if ($run.BeforeChangeMs[$index] -ge 0) { $sampleGaps.Add($run.ChangeMs[$index] - $run.BeforeChangeMs[$index]) }
    }
    $seenPress = [double[]]@(for ($index = 0; $index -lt $run.Sent; $index++) { if ($seen[$index]) { $fromPress[$index] } })
    $seenRelease = [double[]]@(for ($index = 0; $index -lt $run.Sent; $index++) { if ($seen[$index]) { $fromRelease[$index] } })

    $cpuMs = Measure-CpuBetween $before $after
    Add-Row $rows 'counter_rect' "$($watched.X),$($watched.Y),$($watched.Width)x$($watched.Height)" 'px, screen'
    Add-Row $rows 'locate_clicks' 1 'click on the same button before the measured ones, to find the counter'
    Add-Row $rows 'click_interval_asked' $IntervalMs 'ms'
    Add-Row $rows 'hold' $HoldMs 'ms'
    Add-Row $rows 'watch_window' $WatchMs 'ms after each release'
    Add-Row $rows 'clicks_sent' $run.Sent
    Add-Row $rows 'clicks_with_a_change_seen' $fromTrigger.Count
    Add-Row $rows 'changes_seen_before_the_release' $beforeRelease
    Add-Row $rows 'trigger' $(if ($actsOnPress) { 'press' } else { 'release' })
    Add-Row $rows 'refresh_period' $refreshMs 'ms'
    Add-StatRows $rows 'trigger_to_change' ([double[]]$fromTrigger) 'ms'
    Add-StatRows $rows 'trigger_to_change_in_refresh_periods' ([double[]]$periods) 'refresh periods'
    Add-StatRows $rows 'press_to_change' $seenPress 'ms'
    Add-StatRows $rows 'release_to_change' $seenRelease 'ms'
    Add-StatRows $rows 'change_seen_within' ([double[]]$sampleGaps) 'ms between the sample before and the sample that saw it'
    Add-StatRows $rows 'sample_interval' $run.SampleIntervalMs 'ms'
    Add-StatRows $rows 'capture_cost' $run.CaptureMs 'ms'
    Add-Row $rows 'press_to_change_each_click' (Format-EachClick $fromPress $seen) 'ms, - for no change seen'
    Add-Row $rows 'release_to_change_each_click' (Format-EachClick $fromRelease $seen) 'ms, - for no change seen'
    Add-Row $rows 'cpu_time' $cpuMs 'ms, all processes of the target, through the two process snapshots'
}
