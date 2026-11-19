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
    [double]$RestSeconds = 15,
    [double]$CpuWindowSeconds = 5
)

$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'dashboard\DashboardTarget.psm1') -Force

$launch = @{
    Target = $Target; Nak = $Nak; Pack = $Pack; Engine = $Engine; Present = $Present
    Dist = $Dist; Mode = $Mode; BrowserPath = $BrowserPath; Layout = $Layout
}

Invoke-Scenario 'memory-at-rest' $launch {
    param($opened, $rows)
    Start-Sleep -Seconds ($RestSeconds - $CpuWindowSeconds)
    $before = Read-ProcessTree $opened
    Start-Sleep -Seconds $CpuWindowSeconds
    $after = Read-ProcessTree $opened

    Add-Row $rows 'rest_before_reading' $RestSeconds 's'
    Add-MemoryRows $rows $opened $after
    Add-Row $rows 'cpu_time_at_rest' (Measure-CpuBetween $before $after) "ms in the last $CpuWindowSeconds s, all processes of the target"
}
