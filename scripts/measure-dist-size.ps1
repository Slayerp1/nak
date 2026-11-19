param(
    [Parameter(Mandatory)][string]$Dist,
    [string]$Pack = '',
    [string]$Nak = ''
)

$ErrorActionPreference = 'Stop'

$kindOfExtension = @{ '.js' = 'js'; '.css' = 'css'; '.ttf' = 'font'; '.woff2' = 'font'; '.html' = 'html' }
$gzipProgram = 'import gzip, sys; print(len(gzip.compress(open(sys.argv[1], "rb").read(), 9)))'

$root = (Resolve-Path -LiteralPath $Dist).Path
$sums = [ordered]@{}
$lines = [Collections.Generic.List[string]]::new()
$lines.Add('BEGIN dist-size')
$lines.Add("dist`t$root")
foreach ($file in (Get-ChildItem -LiteralPath $root -Recurse -File | Sort-Object FullName)) {
    $gzipped = [long](& python -c $gzipProgram $file.FullName)
    $kind = $kindOfExtension[$file.Extension.ToLowerInvariant()]
    if (-not $kind) { $kind = 'other' }
    if (-not $sums.Contains($kind)) { $sums[$kind] = @(0L, 0L) }
    $sums[$kind][0] += $file.Length
    $sums[$kind][1] += $gzipped
    $relative = $file.FullName.Substring($root.Length + 1).Replace('\', '/')
    $lines.Add("file`t$relative`t$($file.Length)`tbytes`t$gzipped`tbytes gzip -9")
}
$total = @(0L, 0L)
foreach ($kind in $sums.Keys) {
    $lines.Add("${kind}_bytes`t$($sums[$kind][0])`tbytes")
    $lines.Add("${kind}_gzip_bytes`t$($sums[$kind][1])`tbytes gzip -9")
    $total[0] += $sums[$kind][0]
    $total[1] += $sums[$kind][1]
}
$lines.Add("total_bytes`t$($total[0])`tbytes")
$lines.Add("total_gzip_bytes`t$($total[1])`tbytes gzip -9")
if ($Pack) { $lines.Add("nak_pack_bytes`t$((Get-Item -LiteralPath $Pack).Length)`tbytes") }
if ($Nak) { $lines.Add("nak_exe_bytes`t$((Get-Item -LiteralPath $Nak).Length)`tbytes") }
$lines.Add('END dist-size')
$lines
