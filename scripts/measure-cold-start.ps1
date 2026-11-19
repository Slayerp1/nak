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
    [ValidateSet('new', 'primed')][string]$Cache = 'new',
    [int]$Starts = 10,
    [int]$Warmups = 1,
    [double]$PauseSeconds = 0.5
)

$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'dashboard\DashboardTarget.psm1') -Force

$startTimeoutMs = 30000
$invariant = [Globalization.CultureInfo]::InvariantCulture
$unitOfSeries = @{ font_over_the_wire = 'bytes'; window_size_corrections_after_start = '' }

function Measure-NakStarts {
    $exe = (Resolve-Path -LiteralPath $Nak).Path
    $pack = (Resolve-Path -LiteralPath $Pack).Path
    $described = @{
        Kind = 'nak'; Version = ((& $exe --version | Out-String).Trim()); Exe = $exe; Pack = $pack
        Engine = $Engine; Present = $Present; Layout = 'grid'; Live = $false
    }
    $series = [ordered]@{}
    $hung = 0
    for ($start = 1; $start -le $Warmups + $Starts; $start++) {
        $dataDir = New-ProfileDir
        try {
            $info = [Diagnostics.ProcessStartInfo]::new($exe)
            $info.UseShellExecute = $false
            $info.RedirectStandardError = $true
            foreach ($argument in @($pack, '--engine', $Engine, '--measure-startup')) { $info.ArgumentList.Add($argument) }
            if ($Present) {
                $info.ArgumentList.Add('--present')
                $info.ArgumentList.Add($Present)
            }
            $info.Environment['NAK_DATA_DIR'] = $dataDir
            $process = [Diagnostics.Process]::Start($info)
            $reading = $process.StandardError.ReadToEndAsync()
            if (-not $process.WaitForExit($startTimeoutMs)) {
                $process.Kill()
                $hung++
                continue
            }
            if ($start -gt $Warmups) {
                Add-StartupLines $series $reading.GetAwaiter().GetResult()
            }
        } finally {
            Remove-FolderWithRetries $dataDir
        }
        Start-Sleep -Seconds $PauseSeconds
    }
    $rows = [Collections.ArrayList]::new()
    Add-Row $rows 'page_at_start' '1280x764' 'px, the default window, sized by nak itself'
    Add-Row $rows 'starts_kept' $Starts "after $Warmups left out"
    Add-Row $rows 'starts_hung' $hung
    Add-Row $rows 'stages_count_from' 'the birth of the process, as nak --measure-startup prints them'
    Add-SeriesRows $rows $series
    Write-ResultBlock 'cold-start' $described $rows
}

function Measure-BrowserStarts {
    $primed = $Cache -eq 'primed'
    $leftOut = if ($primed) { [Math]::Max(1, $Warmups) } else { $Warmups }
    $profileDir = if ($primed) { New-ProfileDir } else { '' }
    $port = if ($primed) { Find-FreePort } else { 0 }
    $series = [ordered]@{}
    $opened = $null
    try {
        for ($start = 1; $start -le $leftOut + $Starts; $start++) {
            $opened = Open-DashboardTarget -Target $Target -Dist $Dist -Mode $Mode -BrowserPath $BrowserPath -Layout $Layout -ProfileDir $profileDir -Port $port
            try {
                $load = Wait-FirstContentfulPaint $opened
                if ($start -gt $leftOut) {
                    $navigationStartAfterProcess = $load.timeOrigin - (Get-ProcessStartUnixMs $opened)
                    $font = $load.resources | Where-Object { $_.file -like '*.ttf' } | Select-Object -First 1
                    Add-Sample $series 'process_start_to_first_contentful_paint' ($navigationStartAfterProcess + $load.firstContentfulPaint)
                    Add-Sample $series 'process_start_to_navigation_start' $navigationStartAfterProcess
                    Add-Sample $series 'navigation_start_to_first_contentful_paint' $load.firstContentfulPaint
                    Add-Sample $series 'navigation_start_to_dom_content_loaded' $load.domContentLoaded
                    Add-Sample $series 'navigation_start_to_load_event_end' $load.loadEventEnd
                    Add-Sample $series 'font_over_the_wire' $font.transferSize
                    Add-Sample $series 'window_size_corrections_after_start' $opened.SizeCorrections
                }
            } finally {
                Close-DashboardTarget $opened
            }
            Start-Sleep -Seconds $PauseSeconds
        }
    } finally {
        if ($profileDir) { Remove-FolderWithRetries $profileDir }
    }
    $rows = [Collections.ArrayList]::new()
    Add-Row $rows 'cache' $Cache $(if ($primed) { 'one profile for every start, its cache filled by the starts left out' } else { 'a new profile for every start' })
    Add-Row $rows 'starts_kept' $Starts "after $leftOut left out"
    Add-SeriesRows $rows $series
    Write-ResultBlock 'cold-start' $opened $rows
}

function Wait-FirstContentfulPaint {
    param($Opened)
    $deadline = [DateTime]::UtcNow.AddMilliseconds($startTimeoutMs)
    while ([DateTime]::UtcNow -lt $deadline) {
        $load = Read-PageFile $Opened 'page-load-times.js'
        if ($null -ne $load.firstContentfulPaint) { return $load }
        Start-Sleep -Milliseconds 100
    }
    throw 'the page reported no first contentful paint'
}

function Add-StartupLines {
    param($Series, [string]$Text)
    $main = $null
    foreach ($line in $Text.Split("`n")) {
        $parts = $line.Trim().Split("`t")
        if ($parts.Count -eq 2) {
            $value = [double]::Parse($parts[1], $invariant)
            Add-Sample $Series $parts[0] $value
            if ($parts[0] -eq 'main') { $main = $value }
            if ($parts[0] -eq 'first_present' -and $null -ne $main) {
                Add-Sample $Series 'first_present_after_main' ($value - $main)
            }
        } elseif ($parts.Count -eq 3 -and $parts[0] -eq 'time') {
            Add-Sample $Series "time_$($parts[1])" ([double]::Parse($parts[2], $invariant))
        }
    }
}

function Add-Sample {
    param($Series, [string]$Name, [double]$Value)
    if (-not $Series.Contains($Name)) { $Series[$Name] = [Collections.Generic.List[double]]::new() }
    $Series[$Name].Add($Value)
}

function Add-SeriesRows {
    param($Rows, $Series)
    foreach ($name in $Series.Keys) {
        $unit = if ($unitOfSeries.ContainsKey($name)) { $unitOfSeries[$name] } else { 'ms' }
        $stats = Get-Stats ([double[]]$Series[$name])
        Add-Row $Rows "${name}_median" $stats.median $unit
        Add-Row $Rows "${name}_min" $stats.min $unit
        Add-Row $Rows "${name}_max" $stats.max $unit
    }
}

if ($Target -eq 'nak') {
    Measure-NakStarts
} else {
    Measure-BrowserStarts
}
