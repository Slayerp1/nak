Set-StrictMode -Version 1.0
$ErrorActionPreference = 'Stop'

$script:ContentWidth = 1280
$script:ContentHeight = 800
$script:WindowLeft = 100
$script:WindowTop = 60
$script:DeadProxy = '127.0.0.1:9'
$script:StartTimeoutSeconds = 60
$script:SocketTimeoutSeconds = 120
$script:CloseCommandTimeoutSeconds = 5
$script:OpenButtonsToLocate = 40
$script:ColorTolerance = 6
$script:ThemePrimary = 0x89b4fa
$script:ThemeSurfaceHover = 0x313244
$script:ThemeBorder = 0x585b70
$script:PillHeight = 32
$script:PillTopInPage = 19
$script:PillGap = 3
$script:ToggleTrackWidth = 40
$script:ToggleTrackHeight = 22
$script:OpenButtonHeight = 32
$script:OpenButtonMinWidth = 40
$script:OpenButtonMaxWidth = 90
$script:ToneColors = @(0xa6e3a1, 0xf9e2af, 0xf38ba8)
$script:FirstTrackLeft = 28
$script:FirstTrackProbeX = 219
$script:FirstTrackSearchFromY = 106
$script:FirstTrackSearchHeight = 340
$script:FirstTrackMaxWidth = 320
$script:TrackHeight = 8
$script:LiveSamplePeriodMs = 50
$script:StepsPerFullBar = 1001.0 / 37.0
$script:MaxStepsBetweenSamples = 24
$script:UnclearStepShare = 0.3
$script:Invariant = [Globalization.CultureInfo]::InvariantCulture
$script:ChromeFlags = @(
    '--no-first-run',
    '--no-default-browser-check',
    '--disable-extensions',
    '--disable-background-networking',
    '--disable-component-update',
    '--disable-sync',
    "--proxy-server=$script:DeadProxy",
    '--force-device-scale-factor=1',
    '--remote-debugging-port=0'
)
$script:ModeQuery = @{ 'plain' = $null; 'content-visibility' = 'cv=1'; 'virtual' = 'virtual=1' }
$script:DefaultBrowserPath = @{
    chrome  = 'C:\Program Files\Google\Chrome\Application\chrome.exe'
    firefox = 'C:\Program Files\Mozilla Firefox\firefox.exe'
}
$script:KnownStartSize = @{}

if (-not ('DashboardMeasure.Desktop' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'Desktop.cs')
}
[DashboardMeasure.Desktop]::EnablePerMonitorDpi()

function Invoke-Scenario {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][hashtable]$Launch,
        [Parameter(Mandatory)][scriptblock]$Measure
    )
    $opened = $null
    try {
        $opened = Open-DashboardTarget @Launch
        $rows = [Collections.ArrayList]::new()
        & $Measure $opened $rows
        Write-ResultBlock $Name $opened $rows
    } catch [DashboardMeasure.ScenarioStopException] {
        Write-NotRunBlock $Name $opened $_.Exception.Message
    } finally {
        if ($opened) { Close-DashboardTarget $opened }
    }
}

function Open-DashboardTarget {
    param(
        [Parameter(Mandatory)][ValidateSet('nak', 'chrome', 'firefox')][string]$Target,
        [string]$Nak,
        [string]$Pack,
        [ValidateSet('interpreter', 'jit')][string]$Engine = 'jit',
        [ValidateSet('', 'fifo', 'mailbox', 'immediate')][string]$Present = '',
        [string]$Dist,
        [ValidateSet('plain', 'content-visibility', 'virtual')][string]$Mode = 'plain',
        [string]$BrowserPath = '',
        [ValidateSet('grid', 'masonry')][string]$Layout = 'grid',
        [switch]$Live,
        [string]$ProfileDir = '',
        [int]$Port = 0
    )
    $opened = @{
        Kind        = $Target
        Layout      = $Layout
        Live        = [bool]$Live
        Mode        = $Mode
        Engine      = $Engine
        Present     = $Present
        NextId      = 0
        OwnsProfile = $false
        ProfileDir  = $ProfileDir
        Port        = $Port
        Server      = $null
        Socket      = $null
        Window      = [IntPtr]::Zero
    }
    try {
        if ($Target -eq 'nak') {
            Start-Nak $opened $Nak $Pack
        } else {
            Start-Browser $opened $Dist $BrowserPath
        }
        Set-ContentSize $opened $script:ContentWidth $script:ContentHeight
        if ($opened.StartSize) {
            $script:KnownStartSize[$Target] = @(
                ($opened.StartSize[0] + $script:ContentWidth - $opened.ContentAtStart.Width),
                ($opened.StartSize[1] + $script:ContentHeight - $opened.ContentAtStart.Height))
        }
        $opened.IsForeground = [DashboardMeasure.Desktop]::BringToForeground($opened.Window)
        if ($Target -eq 'nak') {
            Start-Sleep -Milliseconds 500
            if ($Layout -eq 'masonry') { Select-NakMasonry $opened }
            if ($Live) { Switch-NakLive $opened }
        }
    } catch {
        Close-DashboardTarget $opened
        throw
    }
    return $opened
}

function Close-DashboardTarget {
    param([Parameter(Mandatory)]$Opened)
    $processIds = @()
    try { $processIds = @(Read-ProcessTree $Opened | ForEach-Object { $_.pid }) } catch {}
    if ($Opened.Socket) {
        if ($Opened.Kind -eq 'firefox') {
            try { Send-SocketCommand $Opened 'browser.close' @{} $script:CloseCommandTimeoutSeconds | Out-Null } catch {}
        }
        try { $Opened.Socket.Dispose() } catch {}
        $Opened.Socket = $null
    }
    if ($Opened.Window -ne [IntPtr]::Zero) {
        [DashboardMeasure.Desktop]::RequestClose($Opened.Window)
    }
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    if ($processIds.Count -gt 0) {
        while ([DateTime]::UtcNow -lt $deadline -and (Get-Process -Id $processIds -ErrorAction SilentlyContinue)) {
            Start-Sleep -Milliseconds 100
        }
        Get-Process -Id $processIds -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    }
    if ($Opened.Server) {
        try { $Opened.Server.Kill() } catch {}
    }
    foreach ($folder in @($Opened.DataDir, $(if ($Opened.OwnsProfile) { $Opened.ProfileDir }))) {
        if ($folder) { Remove-FolderWithRetries $folder }
    }
}

function New-ProfileDir {
    $folder = Join-Path ([IO.Path]::GetTempPath()) ('dashboard-measure-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $folder | Out-Null
    return $folder
}

function Find-FreePort {
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = $listener.LocalEndpoint.Port
    $listener.Stop()
    return $port
}

function Remove-FolderWithRetries {
    param([string]$Folder)
    for ($attempt = 0; $attempt -lt 20 -and (Test-Path -LiteralPath $Folder); $attempt++) {
        try {
            Remove-Item -LiteralPath $Folder -Recurse -Force
        } catch {
            Start-Sleep -Milliseconds 250
        }
    }
}

function Invoke-PageScript {
    param([Parameter(Mandatory)]$Opened, [Parameter(Mandatory)][string]$Expression)
    if ($Opened.Kind -eq 'chrome') {
        $reply = Send-SocketCommand $Opened 'Runtime.evaluate' @{ expression = $Expression; returnByValue = $true; awaitPromise = $true }
        if ($reply.result.PSObject.Properties['exceptionDetails']) {
            throw "page script failed: $($reply.result.exceptionDetails | ConvertTo-Json -Depth 6 -Compress)"
        }
        return $reply.result.result.value
    }
    $reply = Send-SocketCommand $Opened 'script.evaluate' @{ expression = $Expression; target = @{ context = $Opened.Context }; awaitPromise = $true }
    if ($reply.result.type -ne 'success') {
        throw "page script failed: $($reply.result | ConvertTo-Json -Depth 6 -Compress)"
    }
    return $reply.result.result.value
}

function Invoke-PageJson {
    param([Parameter(Mandatory)]$Opened, [Parameter(Mandatory)][string]$Expression)
    return , (ConvertFrom-Json -InputObject (Invoke-PageScript $Opened $Expression) -NoEnumerate)
}

function Install-PageProbe {
    param([Parameter(Mandatory)]$Opened, [Parameter(Mandatory)][string]$FileName)
    $source = [IO.File]::ReadAllText((Join-Path $PSScriptRoot $FileName))
    Invoke-PageScript $Opened $source | Out-Null
}

function Read-PageFile {
    param([Parameter(Mandatory)]$Opened, [Parameter(Mandatory)][string]$FileName)
    $source = [IO.File]::ReadAllText((Join-Path $PSScriptRoot $FileName))
    return , (Invoke-PageJson $Opened $source)
}

function Get-ContentRect {
    param([Parameter(Mandatory)]$Opened)
    switch ($Opened.Kind) {
        'nak' {
            $client = [DashboardMeasure.Desktop]::ReadClientRect($Opened.Window)
            return [DashboardMeasure.ScreenRect]::new($client.X, $client.Y + $Opened.ShellBarHeight, $client.Width, $client.Height - $Opened.ShellBarHeight)
        }
        'chrome' {
            $widget = [DashboardMeasure.Desktop]::FindChildWindow($Opened.Window, 'Chrome_RenderWidgetHostHWND')
            if ($widget -eq [IntPtr]::Zero) { throw 'the Chrome window has no render widget child' }
            return [DashboardMeasure.Desktop]::ReadWindowRect($widget)
        }
        'firefox' {
            $view = Invoke-PageJson $Opened 'JSON.stringify([mozInnerScreenX, mozInnerScreenY, innerWidth, innerHeight, devicePixelRatio])'
            $scale = [double]$view[4]
            return [DashboardMeasure.ScreenRect]::new(
                [int][Math]::Round($view[0] * $scale), [int][Math]::Round($view[1] * $scale),
                [int][Math]::Round($view[2] * $scale), [int][Math]::Round($view[3] * $scale))
        }
    }
}

function Set-ContentSize {
    param([Parameter(Mandatory)]$Opened, [int]$Width, [int]$Height)
    $outer = [DashboardMeasure.Desktop]::ReadWindowRect($Opened.Window)
    [DashboardMeasure.Desktop]::MoveWindowTo($Opened.Window, $script:WindowLeft, $script:WindowTop, $outer.Width, $outer.Height) | Out-Null
    for ($attempt = 0; $attempt -lt 10; $attempt++) {
        Start-Sleep -Milliseconds 300
        $content = Get-ContentRect $Opened
        $outer = [DashboardMeasure.Desktop]::ReadWindowRect($Opened.Window)
        if ($attempt -eq 0) { $Opened.ContentAtStart = $content }
        if ($content.Width -eq $Width -and $content.Height -eq $Height) {
            $Opened.FrameWidth = $outer.Width - $content.Width
            $Opened.FrameHeight = $outer.Height - $content.Height
            $Opened.SizeCorrections = $attempt
            return
        }
        $nextWidth = $outer.Width + $Width - $content.Width
        $nextHeight = $outer.Height + $Height - $content.Height
        [DashboardMeasure.Desktop]::MoveWindowTo($Opened.Window, $script:WindowLeft, $script:WindowTop, $nextWidth, $nextHeight) | Out-Null
    }
    throw "the content area stayed at $($content.Width)x$($content.Height), wanted ${Width}x${Height}"
}

function Assert-InputReaches {
    param([Parameter(Mandatory)]$Opened)
    if (-not [DashboardMeasure.Desktop]::BringToForeground($Opened.Window)) {
        throw [DashboardMeasure.ScenarioStopException]::new('input cannot reach the window, the foreground window is ' + [DashboardMeasure.Desktop]::DescribeForeground())
    }
}

function Assert-RunCompleted {
    param([Parameter(Mandatory)]$Run)
    if ($Run.StopReason) {
        throw [DashboardMeasure.ScenarioStopException]::new($Run.StopReason)
    }
}

function Read-ProcessTree {
    param([Parameter(Mandatory)]$Opened)
    $helper = Join-Path $PSScriptRoot 'process-tree.py'
    if ($Opened.Kind -eq 'nak') {
        $json = & python $helper --pid $Opened.Process.Id
    } else {
        $json = & python $helper --pid $Opened.Process.Id --name "$($Opened.Kind).exe" --command-contains $Opened.ProfileDir
    }
    if ($LASTEXITCODE -ne 0) { throw 'process-tree.py failed' }
    $processes = @($json | ConvertFrom-Json)
    foreach ($process in $processes) {
        $process | Add-Member -NotePropertyName kind -NotePropertyValue (Get-ProcessKind $Opened.Kind $process.command)
    }
    $browsers = @($processes | Where-Object { $_.kind -eq 'browser' })
    foreach ($process in $browsers) {
        if ($browsers | Where-Object { $_.parent -eq $process.pid }) { $process.kind = 'launcher' }
    }
    return $processes
}

function Get-ProcessStartUnixMs {
    param([Parameter(Mandatory)]$Opened)
    return ($Opened.Process.StartTime.ToUniversalTime() - [DateTime]::UnixEpoch).TotalMilliseconds
}

function Add-MemoryRows {
    param([Parameter(Mandatory)][Collections.IList]$Rows, [Parameter(Mandatory)]$Opened, [Parameter(Mandatory)]$Processes)
    $megabyte = 1048576.0
    $total = ($Processes | Measure-Object private_working_set -Sum).Sum
    Add-Row $Rows 'processes' @($Processes).Count
    Add-Row $Rows 'private_working_set_total' ($total / $megabyte) 'MiB'
    Add-Row $Rows 'working_set_total' (($Processes | Measure-Object working_set -Sum).Sum / $megabyte) 'MiB'
    Add-Row $Rows 'private_commit_total' (($Processes | Measure-Object private_commit -Sum).Sum / $megabyte) 'MiB'
    if ($Opened.Kind -eq 'nak') { return }
    foreach ($group in ($Processes | Group-Object kind | Sort-Object Name)) {
        $sum = ($group.Group | Measure-Object private_working_set -Sum).Sum
        Add-Row $Rows "private_working_set_$($group.Name)" ($sum / $megabyte) "MiB in $($group.Count) processes"
    }
    $pageKind = if ($Opened.Kind -eq 'chrome') { 'renderer' } else { 'tab' }
    $page = $Processes | Where-Object { $_.kind -eq $pageKind } | Sort-Object private_working_set -Descending | Select-Object -First 1
    Add-Row $Rows 'private_working_set_page_process' ($page.private_working_set / $megabyte) "MiB, the largest $pageKind process"
}

function Measure-CpuBetween {
    param([Parameter(Mandatory)]$Before, [Parameter(Mandatory)]$After)
    $earlier = @{}
    foreach ($process in $Before) { $earlier[[int]$process.pid] = [double]$process.cpu_ms }
    $total = 0.0
    foreach ($process in $After) {
        $start = if ($earlier.ContainsKey([int]$process.pid)) { $earlier[[int]$process.pid] } else { 0.0 }
        $total += [double]$process.cpu_ms - $start
    }
    return $total
}

function Find-OpenButtons {
    param([Parameter(Mandatory)]$Opened, [int]$Count = 5)
    $content = Get-ContentRect $Opened
    if ($Opened.Kind -ne 'nak') {
        $rects = Invoke-PageJson $Opened (
            'JSON.stringify(Array.from(document.querySelectorAll("button"))' +
            '.filter((button) => button.textContent.trim() === "Open")' +
            ".slice(0, $script:OpenButtonsToLocate)" +
            '.map((button) => button.getBoundingClientRect())' +
            '.filter((rect) => rect.top >= 70 && rect.bottom <= innerHeight)' +
            '.map((rect) => [rect.left, rect.top, rect.width, rect.height]))')
        $boxes = foreach ($rect in $rects) {
            [DashboardMeasure.ScreenRect]::new(
                $content.X + [int][Math]::Round($rect[0]), $content.Y + [int][Math]::Round($rect[1]),
                [int][Math]::Round($rect[2]), [int][Math]::Round($rect[3]))
        }
    } else {
        $boxes = Find-NakOpenButtons $Opened
    }
    $boxes = @($boxes | Sort-Object Y, X | Select-Object -First $Count)
    if ($boxes.Count -lt $Count) {
        throw [DashboardMeasure.ScenarioStopException]::new("found $($boxes.Count) Open buttons on the screen, wanted $Count")
    }
    return $boxes
}

function Start-NakLiveSampler {
    param([Parameter(Mandatory)]$Opened, [double]$PeriodMs = $script:LiveSamplePeriodMs)
    $content = Get-ContentRect $Opened
    $band = [DashboardMeasure.Desktop]::CaptureScreen($content.X, $content.Y, $script:FirstTrackProbeX + 1, $script:FirstTrackSearchHeight)
    $barColors = [int[]](@($script:ThemeSurfaceHover) + $script:ToneColors)
    $trackTop = [DashboardMeasure.Desktop]::FindFirstRowOfColors($band, $script:FirstTrackProbeX, $script:FirstTrackSearchFromY, $barColors, $script:ColorTolerance)
    if ($trackTop -lt 0) {
        throw [DashboardMeasure.ScenarioStopException]::new('the progress bar of the first card of nak is not on the screen')
    }
    return [DashboardMeasure.FillShareSampler]::new(
        $content.X + $script:FirstTrackLeft, $content.Y + $trackTop + [int]($script:TrackHeight / 2), $script:FirstTrackMaxWidth,
        $PeriodMs, [int[]]$script:ToneColors, $script:ThemeSurfaceHover, $script:ColorTolerance)
}

function Stop-NakLiveSampler {
    param([Parameter(Mandatory)]$Sampler)
    $Sampler.Stop()
    $shares = $Sampler.Shares
    $takenAtMs = $Sampler.TakenAtMs
    $result = @{
        Samples = $shares.Count; Read = 0; Frames = 0; CoveredMs = 0.0; Unclear = 0; LargestStep = 0
        CaptureMs = $Sampler.CaptureMs; PeriodMs = $Sampler.PeriodMs; RatesEachSecond = [Collections.Generic.List[double]]::new()
    }
    $lastShare = -1.0
    $lastAtMs = 0.0
    $secondFrames = 0
    $secondMs = 0.0
    for ($index = 0; $index -lt $shares.Count; $index++) {
        if ($shares[$index] -lt 0) { continue }
        $result.Read++
        if ($lastShare -ge 0) {
            $advance = ((($shares[$index] - $lastShare) % 1.0) + 1.0) % 1.0 * $script:StepsPerFullBar
            $steps = [int][Math]::Round($advance)
            if ($steps -gt $script:MaxStepsBetweenSamples) {
                if ($script:StepsPerFullBar - $advance -gt $script:UnclearStepShare) { $result.Unclear++ }
                $steps = 0
            } elseif ([Math]::Abs($advance - $steps) -gt $script:UnclearStepShare) {
                $result.Unclear++
            }
            $elapsedMs = $takenAtMs[$index] - $lastAtMs
            $result.Frames += $steps
            $result.CoveredMs += $elapsedMs
            $result.LargestStep = [Math]::Max($result.LargestStep, $steps)
            $secondFrames += $steps
            $secondMs += $elapsedMs
            if ($secondMs -ge 1000.0) {
                $result.RatesEachSecond.Add($secondFrames * 1000.0 / $secondMs)
                $secondFrames = 0
                $secondMs = 0.0
            }
        }
        $lastShare = $shares[$index]
        $lastAtMs = $takenAtMs[$index]
    }
    return $result
}

function Add-NakLiveRows {
    param([Parameter(Mandatory)][Collections.IList]$Rows, [Parameter(Mandatory)]$Sampled)
    Add-Row $Rows 'guest_frames' $Sampled.Frames 'steps of the first progress bar, read off the screen'
    if ($Sampled.CoveredMs -gt 0) {
        Add-Row $Rows 'guest_frames_per_second' ($Sampled.Frames * 1000.0 / $Sampled.CoveredMs) 'fps'
    }
    Add-StatRows $Rows 'guest_frames_per_second_each_second' ([double[]]$Sampled.RatesEachSecond) 'fps'
    Add-Row $Rows 'screen_samples' $Sampled.Samples "one every $($Sampled.PeriodMs) ms"
    Add-Row $Rows 'screen_samples_read' $Sampled.Read
    Add-Row $Rows 'screen_samples_with_an_unclear_step' $Sampled.Unclear
    Add-Row $Rows 'largest_step_between_samples' $Sampled.LargestStep "frames, the method holds up to $($script:MaxStepsBetweenSamples)"
    Add-Row $Rows 'screen_sample_cost_median' (Get-Stats $Sampled.CaptureMs).median 'ms'
}

function Get-Stats {
    param([double[]]$Values)
    if ($null -eq $Values -or $Values.Count -eq 0) {
        return [ordered]@{ count = 0 }
    }
    $sorted = [double[]]($Values | Sort-Object)
    $sum = 0.0
    foreach ($value in $sorted) { $sum += $value }
    return [ordered]@{
        count  = $sorted.Count
        mean   = $sum / $sorted.Count
        median = Get-Percentile $sorted 50
        p95    = Get-Percentile $sorted 95
        p99    = Get-Percentile $sorted 99
        min    = $sorted[0]
        max    = $sorted[$sorted.Count - 1]
    }
}

function Add-Row {
    param([Parameter(Mandatory)][Collections.IList]$Rows, [string]$Name, $Value, [string]$Unit = '')
    $Rows.Add(@($Name, (Format-Value $Value), $Unit)) | Out-Null
}

function Add-StatRows {
    param([Parameter(Mandatory)][Collections.IList]$Rows, [string]$Name, [double[]]$Values, [string]$Unit)
    $stats = Get-Stats $Values
    foreach ($key in $stats.Keys) {
        $rowUnit = if ($key -eq 'count') { '' } else { $Unit }
        Add-Row $Rows "${Name}_$key" $stats[$key] $rowUnit
    }
}

function Add-FrameProbeRows {
    param([Parameter(Mandatory)][Collections.IList]$Rows, [Parameter(Mandatory)]$Probe)
    $intervals = [double[]]@($Probe.frameIntervals)
    $refreshMs = 1000.0 / [DashboardMeasure.Desktop]::ReadRefreshRate()
    Add-Row $Rows 'page_frames' $intervals.Count
    if ($Probe.elapsedMs -gt 0) {
        Add-Row $Rows 'page_frames_per_second' ($intervals.Count * 1000.0 / $Probe.elapsedMs) 'fps'
    }
    Add-StatRows $Rows 'frame_interval' $intervals 'ms'
    $late = @($intervals | Where-Object { $_ -gt 1.5 * $refreshMs }).Count
    Add-Row $Rows 'frame_intervals_over_one_and_a_half_refreshes' $late
    if ($Probe.hasLongAnimationFrames) {
        $long = @($Probe.longFrames)
        Add-Row $Rows 'long_animation_frames' $long.Count
        Add-StatRows $Rows 'long_frame_duration' ([double[]]@($long | ForEach-Object { $_.duration })) 'ms'
        Add-StatRows $Rows 'long_frame_script' ([double[]]@($long | ForEach-Object { $_.script })) 'ms'
        Add-StatRows $Rows 'long_frame_style_and_layout' ([double[]]@($long | ForEach-Object { $_.styleAndLayout })) 'ms'
    } else {
        Add-Row $Rows 'long_animation_frames' 'not supported by this browser'
    }
}

function Write-ResultBlock {
    param(
        [Parameter(Mandatory)][string]$Scenario,
        [Parameter(Mandatory)]$Opened,
        [Parameter(Mandatory)][Collections.IList]$Rows
    )
    $lines = [Collections.Generic.List[string]]::new()
    $lines.Add("BEGIN $Scenario")
    foreach ($row in (Get-TargetRows $Opened) + @($Rows)) {
        $lines.Add(($row -join "`t").TrimEnd("`t"))
    }
    $lines.Add("END $Scenario")
    $lines
}

function Write-NotRunBlock {
    param([Parameter(Mandatory)][string]$Scenario, $Opened, [Parameter(Mandatory)][string]$Reason)
    $rows = [Collections.ArrayList]::new()
    Add-Row $rows 'status' 'not run'
    Add-Row $rows 'reason' $Reason
    if ($Opened) {
        Write-ResultBlock $Scenario $Opened $rows
    } else {
        @("BEGIN $Scenario", "status`tnot run", "reason`t$Reason", "END $Scenario")
    }
}

function Format-Value {
    param($Value)
    if ($Value -is [double] -or $Value -is [single] -or $Value -is [decimal]) {
        return ([double]$Value).ToString('0.###', $script:Invariant)
    }
    return [string]$Value
}

function Get-TargetRows {
    param($Opened)
    $rows = [Collections.ArrayList]::new()
    Add-Row $rows 'target' $Opened.Kind
    Add-Row $rows 'version' $Opened.Version
    if ($Opened.Kind -eq 'nak') {
        Add-Row $rows 'exe' $Opened.Exe
        Add-Row $rows 'pack' $Opened.Pack
        Add-Row $rows 'engine' $Opened.Engine
        Add-Row $rows 'present' $(if ($Opened.Present) { $Opened.Present } else { 'default' })
    } else {
        Add-Row $rows 'dist' $Opened.Dist
        Add-Row $rows 'mode' $Opened.Mode
    }
    Add-Row $rows 'layout' $Opened.Layout
    Add-Row $rows 'live' $(if ($Opened.Live) { 'on' } else { 'off' })
    Add-Row $rows 'content' "$($script:ContentWidth)x$($script:ContentHeight)" 'px'
    Add-Row $rows 'refresh' ([DashboardMeasure.Desktop]::ReadRefreshRate()) 'Hz'
    Add-Row $rows 'scaling' ([DashboardMeasure.Desktop]::ReadSystemDpi() * 100 / 96) '%'
    return , $rows
}

function Get-Percentile {
    param([double[]]$Sorted, [double]$Percent)
    $rank = ($Percent / 100.0) * ($Sorted.Count - 1)
    $low = [int][Math]::Floor($rank)
    $high = [int][Math]::Ceiling($rank)
    return $Sorted[$low] + ($Sorted[$high] - $Sorted[$low]) * ($rank - $low)
}

function Get-ProcessKind {
    param([string]$TargetKind, $Command)
    $words = @($Command)
    switch ($TargetKind) {
        'nak' { return 'nak' }
        'chrome' {
            $type = $words | Where-Object { $_ -like '--type=*' } | Select-Object -First 1
            if ($type) { return $type.Substring(7) }
            return 'browser'
        }
        'firefox' {
            if ($words -contains '-contentproc') { return $words[$words.Count - 1] }
            return 'browser'
        }
    }
}

function Start-Nak {
    param($Opened, [string]$Nak, [string]$Pack)
    if (-not $Nak -or -not $Pack) { throw 'the nak target needs -Nak <nak.exe> and -Pack <dashboard.nak>' }
    $Opened.Exe = (Resolve-Path -LiteralPath $Nak).Path
    $Opened.Pack = (Resolve-Path -LiteralPath $Pack).Path
    $Opened.Version = ((& $Opened.Exe --version | Out-String).Trim())
    $Opened.DataDir = New-ProfileDir
    $start = [Diagnostics.ProcessStartInfo]::new($Opened.Exe)
    $start.UseShellExecute = $false
    foreach ($argument in @($Opened.Pack, '--engine', $Opened.Engine)) { $start.ArgumentList.Add($argument) }
    if ($Opened.Present) {
        $start.ArgumentList.Add('--present')
        $start.ArgumentList.Add($Opened.Present)
    }
    $start.Environment['NAK_DATA_DIR'] = $Opened.DataDir
    $Opened.Process = [Diagnostics.Process]::Start($start)
    $Opened.Window = Wait-TopWindow { @($Opened.Process.Id) } ''
    $Opened.ShellBarHeight = 0
    Wait-Until 'the first frame of nak' {
        $script:FoundPill = Find-NakBlobs $Opened $script:ThemePrimary | Where-Object { $_.Height -eq $script:PillHeight } | Select-Object -First 1
        return [bool]$script:FoundPill
    }
    $client = [DashboardMeasure.Desktop]::ReadClientRect($Opened.Window)
    $Opened.ShellBarHeight = $script:FoundPill.Y - $client.Y - $script:PillTopInPage
}

function Start-Browser {
    param($Opened, [string]$Dist, [string]$BrowserPath)
    if (-not $Dist) { throw "the $($Opened.Kind) target needs -Dist <folder with index.html>" }
    $Opened.Dist = (Resolve-Path -LiteralPath $Dist).Path
    $Opened.BrowserPath = if ($BrowserPath) { $BrowserPath } else { $script:DefaultBrowserPath[$Opened.Kind] }
    $Opened.Version = (Get-Item -LiteralPath $Opened.BrowserPath).VersionInfo.ProductVersion
    if (-not $Opened.ProfileDir) {
        $Opened.ProfileDir = New-ProfileDir
        $Opened.OwnsProfile = $true
    }
    Start-DistServer $Opened
    $query = @()
    if ($Opened.Layout -eq 'masonry') { $query += 'layout=masonry' }
    if ($Opened.Live) { $query += 'live=1' }
    if ($script:ModeQuery[$Opened.Mode]) { $query += $script:ModeQuery[$Opened.Mode] }
    $Opened.Url = "http://127.0.0.1:$($Opened.Port)/" + $(if ($query) { '?' + ($query -join '&') } else { '' })
    if ($Opened.Kind -eq 'chrome') {
        Start-Chrome $Opened
    } else {
        Start-Firefox $Opened
    }
    Wait-PageReady $Opened
}

function Start-DistServer {
    param($Opened)
    if ($Opened.Port -eq 0) { $Opened.Port = Find-FreePort }
    $start = [Diagnostics.ProcessStartInfo]::new('python')
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    foreach ($argument in @('-m', 'http.server', "$($Opened.Port)", '--bind', '127.0.0.1', '--directory', $Opened.Dist)) {
        $start.ArgumentList.Add($argument)
    }
    $Opened.Server = Start-QuietProcess $start
    Wait-Until "the file server on port $($Opened.Port)" {
        $client = [Net.Sockets.TcpClient]::new()
        try {
            $client.Connect('127.0.0.1', $Opened.Port)
            return $true
        } catch {
            return $false
        } finally {
            $client.Dispose()
        }
    }
}

function Start-Chrome {
    param($Opened)
    $start = [Diagnostics.ProcessStartInfo]::new($Opened.BrowserPath)
    $start.UseShellExecute = $false
    $Opened.StartSize = Get-StartSize 'chrome'
    $arguments = @("--user-data-dir=$($Opened.ProfileDir)") + $script:ChromeFlags + @(
        "--window-position=$($script:WindowLeft),$($script:WindowTop)",
        "--window-size=$($Opened.StartSize[0]),$($Opened.StartSize[1])",
        "--app=$($Opened.Url)")
    foreach ($argument in $arguments) { $start.ArgumentList.Add($argument) }
    $portFile = Join-Path $Opened.ProfileDir 'DevToolsActivePort'
    Remove-Item -LiteralPath $portFile -ErrorAction SilentlyContinue
    $Opened.Process = Start-QuietProcess $start
    Wait-Until 'the DevTools port of Chrome' { Test-Path -LiteralPath $portFile }
    $debugPort = ([IO.File]::ReadAllLines($portFile))[0]
    $page = $null
    Wait-Until 'the page target of Chrome' {
        $targets = Invoke-RestMethod -Uri "http://127.0.0.1:$debugPort/json/list" -NoProxy
        $script:FoundPage = $targets | Where-Object { $_.type -eq 'page' -and $_.url.StartsWith("http://127.0.0.1:$($Opened.Port)/") } | Select-Object -First 1
        return [bool]$script:FoundPage
    }
    $page = $script:FoundPage
    $Opened.Socket = Connect-Socket $page.webSocketDebuggerUrl
    $Opened.Window = Wait-TopWindow { @($Opened.Process.Id) } 'Chrome_WidgetWin_1'
}

function Start-Firefox {
    param($Opened)
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'firefox-user.js') -Destination (Join-Path $Opened.ProfileDir 'user.js') -Force
    $debugPort = Find-FreePort
    $start = [Diagnostics.ProcessStartInfo]::new($Opened.BrowserPath)
    $start.UseShellExecute = $false
    $start.Environment['MOZ_CRASHREPORTER_DISABLE'] = '1'
    $Opened.StartSize = Get-StartSize 'firefox'
    $arguments = @('-no-remote', '-profile', $Opened.ProfileDir, '--remote-debugging-port', "$debugPort",
        '-width', "$($Opened.StartSize[0])", '-height', "$($Opened.StartSize[1])", $Opened.Url)
    foreach ($argument in $arguments) { $start.ArgumentList.Add($argument) }
    $Opened.Process = Start-QuietProcess $start
    Wait-Until 'the WebDriver BiDi port of Firefox' {
        try {
            $Opened.Socket = Connect-Socket "ws://127.0.0.1:$debugPort/session"
            return $true
        } catch {
            return $false
        }
    }
    Send-SocketCommand $Opened 'session.new' @{ capabilities = @{} } | Out-Null
    Wait-Until 'the page of Firefox' {
        $tree = Send-SocketCommand $Opened 'browsingContext.getTree' @{}
        $context = $tree.result.contexts | Where-Object { $_.url.StartsWith("http://127.0.0.1:$($Opened.Port)/") } | Select-Object -First 1
        if ($context) { $Opened.Context = $context.context }
        return [bool]$context
    }
    $Opened.Window = Wait-TopWindow { @(Read-ProcessTree $Opened | ForEach-Object { [int]$_.pid }) } 'MozillaWindowClass'
}

function Get-StartSize {
    param([string]$Kind)
    if ($script:KnownStartSize.ContainsKey($Kind)) { return $script:KnownStartSize[$Kind] }
    return @($script:ContentWidth, $script:ContentHeight)
}

function Start-QuietProcess {
    param([Diagnostics.ProcessStartInfo]$Start)
    $Start.RedirectStandardError = $true
    $Start.RedirectStandardOutput = $true
    $process = [Diagnostics.Process]::Start($Start)
    $process.BeginErrorReadLine()
    $process.BeginOutputReadLine()
    return $process
}

function Wait-PageReady {
    param($Opened)
    Wait-Until 'the dashboard page' {
        (Invoke-PageScript $Opened 'String(document.readyState === "complete" && document.querySelectorAll("button").length > 5)') -eq 'true'
    }
}

function Wait-TopWindow {
    param([scriptblock]$ReadProcessIds, [string]$ClassName)
    $script:FoundWindow = [IntPtr]::Zero
    Wait-Until 'the window' {
        $script:FoundWindow = [DashboardMeasure.Desktop]::FindTopWindow([int[]](& $ReadProcessIds), $ClassName)
        return $script:FoundWindow -ne [IntPtr]::Zero
    }
    return $script:FoundWindow
}

function Wait-Until {
    param([string]$What, [scriptblock]$Test)
    $deadline = [DateTime]::UtcNow.AddSeconds($script:StartTimeoutSeconds)
    while ([DateTime]::UtcNow -lt $deadline) {
        if (& $Test) { return }
        Start-Sleep -Milliseconds 50
    }
    throw "timed out waiting for $What"
}

function Connect-Socket {
    param([string]$Url)
    $socket = [Net.WebSockets.ClientWebSocket]::new()
    $socket.Options.KeepAliveInterval = [TimeSpan]::Zero
    $timeout = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(5))
    try {
        $null = $socket.ConnectAsync([Uri]$Url, $timeout.Token).GetAwaiter().GetResult()
    } catch {
        $socket.Dispose()
        throw
    } finally {
        $timeout.Dispose()
    }
    return $socket
}

function Send-SocketCommand {
    param($Opened, [string]$Method, [hashtable]$Parameters, [double]$TimeoutSeconds = $script:SocketTimeoutSeconds)
    $Opened.NextId++
    $id = $Opened.NextId
    $json = @{ id = $id; method = $Method; params = $Parameters } | ConvertTo-Json -Depth 8 -Compress
    $timeout = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds($TimeoutSeconds))
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($json)
        $null = $Opened.Socket.SendAsync([ArraySegment[byte]]::new($bytes), [Net.WebSockets.WebSocketMessageType]::Text, $true, $timeout.Token).GetAwaiter().GetResult()
        while ($true) {
            $reply = (Receive-SocketMessage $Opened.Socket $timeout.Token) | ConvertFrom-Json
            if (-not $reply.PSObject.Properties['id'] -or $reply.id -ne $id) { continue }
            if ($reply.PSObject.Properties['error']) {
                throw "$Method failed: $($reply | ConvertTo-Json -Depth 6 -Compress)"
            }
            return $reply
        }
    } finally {
        $timeout.Dispose()
    }
}

function Receive-SocketMessage {
    param($Socket, $Token)
    $buffer = [byte[]]::new(65536)
    $message = [IO.MemoryStream]::new()
    do {
        $part = $Socket.ReceiveAsync([ArraySegment[byte]]::new($buffer), $Token).GetAwaiter().GetResult()
        $message.Write($buffer, 0, $part.Count)
    } while (-not $part.EndOfMessage)
    return [Text.Encoding]::UTF8.GetString($message.ToArray())
}

function Read-NakScreen {
    param($Opened)
    $content = Get-ContentRect $Opened
    return [DashboardMeasure.Desktop]::CaptureScreen($content.X, $content.Y, $content.Width, $content.Height)
}

function Find-NakBlobs {
    param($Opened, [int]$Color)
    return [DashboardMeasure.Desktop]::FindColorBlobs((Read-NakScreen $Opened), $Color, $script:ColorTolerance)
}

function Find-NakActivePill {
    param($Opened)
    $pill = Find-NakBlobs $Opened $script:ThemePrimary | Where-Object { $_.Height -eq $script:PillHeight } | Select-Object -First 1
    if (-not $pill) { throw [DashboardMeasure.ScenarioStopException]::new('the selected layout pill of the nak bar is not on the screen') }
    return $pill
}

function Select-NakMasonry {
    param($Opened)
    Assert-InputReaches $Opened
    $grid = Find-NakActivePill $Opened
    $x = $grid.X + $grid.Width + $script:PillGap + $script:PillHeight
    $y = $grid.Y + [int]($grid.Height / 2)
    Assert-RunCompleted ([DashboardMeasure.Desktop]::RunClicks($Opened.Window, $x, $y, 1, 150, 30, 400))
    $masonry = Find-NakActivePill $Opened
    if ($masonry.X -le $grid.X) { throw [DashboardMeasure.ScenarioStopException]::new('the click on the Masonry pill of nak changed nothing on the screen') }
}

function Switch-NakLive {
    param($Opened)
    Assert-InputReaches $Opened
    $track = Find-NakBlobs $Opened $script:ThemeSurfaceHover |
        Where-Object { $_.Width -eq $script:ToggleTrackWidth -and $_.Height -eq $script:ToggleTrackHeight } | Select-Object -First 1
    if (-not $track) { throw [DashboardMeasure.ScenarioStopException]::new('the Live toggle of the nak bar is not on the screen') }
    $x = $track.X + [int]($track.Width / 2)
    $y = $track.Y + [int]($track.Height / 2)
    Assert-RunCompleted ([DashboardMeasure.Desktop]::RunClicks($Opened.Window, $x, $y, 1, 150, 30, 400))
}

function Find-NakOpenButtons {
    param($Opened)
    $edges = @(Find-NakBlobs $Opened $script:ThemeBorder | Where-Object {
            $_.Height -eq 1 -and $_.Width -ge ($script:OpenButtonMinWidth - 14) -and $_.Width -le $script:OpenButtonMaxWidth
        })
    foreach ($top in $edges) {
        $bottom = $edges | Where-Object { $_.X -eq $top.X -and $_.Width -eq $top.Width -and $_.Y -eq $top.Y + $script:OpenButtonHeight - 1 } | Select-Object -First 1
        if ($bottom) {
            [DashboardMeasure.ScreenRect]::new($top.X, $top.Y, $top.Width, $script:OpenButtonHeight)
        }
    }
}

Export-ModuleMember -Function Invoke-Scenario, Open-DashboardTarget, Close-DashboardTarget, New-ProfileDir,
    Remove-FolderWithRetries, Invoke-PageScript, Invoke-PageJson, Install-PageProbe, Read-PageFile, Get-ContentRect,
    Set-ContentSize, Assert-InputReaches, Assert-RunCompleted, Read-ProcessTree, Get-ProcessStartUnixMs,
    Add-MemoryRows, Measure-CpuBetween, Find-OpenButtons, Find-FreePort, Start-NakLiveSampler, Stop-NakLiveSampler, Add-NakLiveRows, Get-Stats, Add-Row, Add-StatRows, Add-FrameProbeRows,
    Write-ResultBlock, Write-NotRunBlock
