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
    [switch]$Live,
    [double]$Seconds = 20,
    [double]$IntervalMs = 16,
    [int]$MinWidth = 800,
    [int]$MaxWidth = 1280,
    [int]$MinHeight = 500,
    [int]$MaxHeight = 800,
    [int]$StepsPerSweep = 60,
    [double]$SettleSeconds = 3,
    [double]$ScreenSampleMs = 50
)

$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'dashboard\DashboardTarget.psm1') -Force

$launch = @{
    Target = $Target; Nak = $Nak; Pack = $Pack; Engine = $Engine; Present = $Present
    Dist = $Dist; Mode = $Mode; BrowserPath = $BrowserPath; Layout = $Layout; Live = $Live
}

Invoke-Scenario 'resize' $launch {
    param($opened, $rows)
    Start-Sleep -Seconds $SettleSeconds
    $isPage = $opened.Kind -ne 'nak'
    $sampler = $null
    if ($isPage) {
        Install-PageProbe $opened 'page-frame-probe.js'
        Invoke-PageScript $opened 'window.dashboardFrameProbe.reset()' | Out-Null
    } elseif ($Live) {
        $sampler = Start-NakLiveSampler $opened $ScreenSampleMs
    }
    $outer = [DashboardMeasure.Desktop]::ReadWindowRect($opened.Window)
    $before = Read-ProcessTree $opened
    $run = [DashboardMeasure.Desktop]::RunResizeSweep($opened.Window, $outer.X, $outer.Y, $opened.FrameWidth, $opened.FrameHeight,
        $MinWidth, $MaxWidth, $MinHeight, $MaxHeight, $StepsPerSweep, $IntervalMs, $Seconds)
    $probe = if ($isPage) { Invoke-PageJson $opened 'window.dashboardFrameProbe.read()' }
    $sampled = if ($sampler) { Stop-NakLiveSampler $sampler }
    $after = Read-ProcessTree $opened
    Assert-RunCompleted $run

    $cpuMs = Measure-CpuBetween $before $after
    Add-Row $rows 'page_width_swept' "$MinWidth to $MaxWidth" 'px'
    Add-Row $rows 'page_height_swept' "$MinHeight to $MaxHeight" 'px'
    Add-Row $rows 'resize_interval_asked' $IntervalMs 'ms'
    Add-Row $rows 'foreground_at_end' ([DashboardMeasure.Desktop]::IsForeground($opened.Window))
    Add-Row $rows 'resizes' $run.Sent
    Add-Row $rows 'elapsed' ($run.ElapsedMs / 1000.0) 's'
    Add-Row $rows 'resizes_per_second' ($run.Sent * 1000.0 / $run.ElapsedMs)
    Add-StatRows $rows 'move_window_call' $run.CallMs 'ms'
    Add-Row $rows 'cpu_time' $cpuMs 'ms, all processes of the target, through the two process snapshots'
    Add-Row $rows 'cpu_time_per_resize' ($cpuMs / [Math]::Max(1, $run.Sent)) 'ms'
    if ($isPage) {
        Add-Row $rows 'page_resize_events' $probe.resizeEvents
        Add-Row $rows 'page_frames_with_a_new_size' $probe.framesWithNewSize
        Add-FrameProbeRows $rows $probe
    }
    if ($sampled) {
        Add-NakLiveRows $rows $sampled
    }
}
