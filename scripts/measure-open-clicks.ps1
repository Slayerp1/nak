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
    [double]$SettleSeconds = 3
)

$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'dashboard\DashboardTarget.psm1') -Force

$launch = @{
    Target = $Target; Nak = $Nak; Pack = $Pack; Engine = $Engine; Present = $Present
    Dist = $Dist; Mode = $Mode; BrowserPath = $BrowserPath; Layout = $Layout
}

Invoke-Scenario 'open-clicks' $launch {
    param($opened, $rows)
    Start-Sleep -Seconds $SettleSeconds
    Assert-InputReaches $opened
    $button = @(Find-OpenButtons $opened 1)[0]
    $x = $button.X + [int]($button.Width / 2)
    $y = $button.Y + [int]($button.Height / 2)
    $isPage = $opened.Kind -ne 'nak'
    if ($isPage) {
        Install-PageProbe $opened 'page-click-probe.js'
    }
    $before = Read-ProcessTree $opened
    $run = [DashboardMeasure.Desktop]::RunClicks($opened.Window, $x, $y, $Clicks, $HoverSettleMs, $HoldMs, $IntervalMs)
    $probe = if ($isPage) { Invoke-PageJson $opened 'window.dashboardClickProbe.read()' }
    $after = Read-ProcessTree $opened
    Assert-RunCompleted $run

    $cpuMs = Measure-CpuBetween $before $after
    Add-Row $rows 'click_interval_asked' $IntervalMs 'ms'
    Add-Row $rows 'clicks_sent' $run.Sent
    Add-Row $rows 'elapsed' ($run.ElapsedMs / 1000.0) 's'
    Add-Row $rows 'cpu_time' $cpuMs 'ms, all processes of the target, through the two process snapshots'
    Add-Row $rows 'cpu_time_per_click' ($cpuMs / [Math]::Max(1, $run.Sent)) 'ms'
    if ($isPage) {
        $seen = @($probe.clicks)
        Add-Row $rows 'page_counter_text' $probe.counterText
        Add-Row $rows 'page_clicks_seen' $seen.Count
        Add-StatRows $rows 'input_to_handlers' ([double[]]@($seen | ForEach-Object { $_.inputToHandlers })) 'ms'
        Add-StatRows $rows 'handlers' ([double[]]@($seen | ForEach-Object { $_.handlers })) 'ms'
        Add-StatRows $rows 'input_to_frame_end' ([double[]]@($seen | ForEach-Object { $_.inputToFrameEnd })) 'ms'
        if ($probe.hasEventTiming) {
            $entries = @($probe.eventEntries)
            Add-Row $rows 'event_timing_entries' $entries.Count 'click entries of 16 ms or more, the others stay under the threshold'
            Add-StatRows $rows 'event_timing_duration' ([double[]]@($entries | ForEach-Object { $_.duration })) 'ms, to the next paint, in steps of 8 ms'
        } else {
            Add-Row $rows 'event_timing_entries' 'not supported by this browser'
        }
    }
}
