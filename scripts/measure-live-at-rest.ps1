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
    [double]$SettleSeconds = 3,
    [double]$ScreenSampleMs = 50
)

$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'dashboard\DashboardTarget.psm1') -Force

$launch = @{
    Target = $Target; Nak = $Nak; Pack = $Pack; Engine = $Engine; Present = $Present
    Dist = $Dist; Mode = $Mode; BrowserPath = $BrowserPath; Layout = $Layout; Live = $true
}

Invoke-Scenario 'live-at-rest' $launch {
    param($opened, $rows)
    Start-Sleep -Seconds $SettleSeconds
    $isPage = $opened.Kind -ne 'nak'
    $sampler = $null
    if ($isPage) {
        Install-PageProbe $opened 'page-frame-probe.js'
        Invoke-PageScript $opened 'window.dashboardFrameProbe.reset()' | Out-Null
    } else {
        $sampler = Start-NakLiveSampler $opened $ScreenSampleMs
    }
    $before = Read-ProcessTree $opened
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Seconds $Seconds
    $probe = if ($isPage) { Invoke-PageJson $opened 'window.dashboardFrameProbe.read()' }
    $sampled = if ($sampler) { Stop-NakLiveSampler $sampler }
    $elapsedSeconds = $clock.Elapsed.TotalSeconds
    $after = Read-ProcessTree $opened

    $cpuMs = Measure-CpuBetween $before $after
    Add-Row $rows 'foreground_at_end' ([DashboardMeasure.Desktop]::IsForeground($opened.Window))
    Add-Row $rows 'elapsed' $elapsedSeconds 's'
    Add-Row $rows 'cpu_time' $cpuMs 'ms, all processes of the target, through the two process snapshots'
    Add-Row $rows 'cpu_time_per_second' ($cpuMs / $elapsedSeconds) 'ms'
    if ($isPage) {
        Add-FrameProbeRows $rows $probe
    } else {
        Add-NakLiveRows $rows $sampled
    }
}
