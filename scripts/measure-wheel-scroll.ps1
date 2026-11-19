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
    [double]$Seconds = 20,
    [double]$NotchesPerSecond = 20,
    [double]$SettleSeconds = 3,
    [double]$GlideSeconds = 1
)

$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'dashboard\DashboardTarget.psm1') -Force

$wheelNotchDown = -120
$launch = @{
    Target = $Target; Nak = $Nak; Pack = $Pack; Engine = $Engine; Present = $Present
    Dist = $Dist; Mode = $Mode; BrowserPath = $BrowserPath; Layout = $Layout
}

Invoke-Scenario 'wheel-scroll' $launch {
    param($opened, $rows)
    Start-Sleep -Seconds $SettleSeconds
    Assert-InputReaches $opened
    $isPage = $opened.Kind -ne 'nak'
    if ($isPage) {
        Install-PageProbe $opened 'page-frame-probe.js'
        Invoke-PageScript $opened 'window.dashboardFrameProbe.reset()' | Out-Null
    }
    $content = Get-ContentRect $opened
    $x = $content.X + [int]($content.Width / 2)
    $y = $content.Y + [int]($content.Height / 2)
    $before = Read-ProcessTree $opened
    $run = [DashboardMeasure.Desktop]::RunWheel($opened.Window, $x, $y, $wheelNotchDown, $NotchesPerSecond, $Seconds)
    Start-Sleep -Seconds $GlideSeconds
    $probe = if ($isPage) { Invoke-PageJson $opened 'window.dashboardFrameProbe.read()' }
    $after = Read-ProcessTree $opened
    Assert-RunCompleted $run

    $cpuMs = Measure-CpuBetween $before $after
    Add-Row $rows 'wheel_rate_asked' $NotchesPerSecond 'notches per second'
    Add-Row $rows 'wheel_notches' $run.Sent
    Add-Row $rows 'elapsed' ($run.ElapsedMs / 1000.0) "s, then $GlideSeconds s for the glide to end"
    Add-Row $rows 'cpu_time' $cpuMs 'ms, all processes of the target, through the two process snapshots'
    Add-Row $rows 'cpu_time_per_notch' ($cpuMs / [Math]::Max(1, $run.Sent)) 'ms'
    if ($isPage) {
        Add-Row $rows 'page_scrolled_to' $probe.scrollY 'px'
        Add-Row $rows 'page_scroll_events' $probe.scrollEvents
        Add-FrameProbeRows $rows $probe
    }
}
