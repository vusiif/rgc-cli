<#
.SYNOPSIS
    Benchmarks rgc-cli against wgccli (when available) for live Windows window listing and single-window capture.

.DESCRIPTION
    Auto-detects the rgc-cli release binary (falling back to debug/PATH) and wgccli on PATH.
    When wgccli is absent or -SkipWgc is specified, runs an rgc-cli-only baseline cleanly.
    Measures warmup + N runs and reports min/median/avg/max latency, file size, output dimensions,
    and captureMethod (when exposed by rgc-cli).

.EXAMPLE
    .\scripts\bench_compare.ps1

.EXAMPLE
    .\scripts\bench_compare.ps1 -Warmup 1 -Runs 5 -Window "PotPlayer"

.EXAMPLE
    .\scripts\bench_compare.ps1 -SkipWgc -Runs 10 -JsonOut .\bench-result.json
#>
[CmdletBinding()]
param(
    [string]$RgcPath = "",
    [string]$WgcPath = "",
    [switch]$SkipWgc,
    [string]$Window = "",
    [ValidateRange(0, 50)]
    [int]$Warmup = 1,
    [ValidateRange(1, 200)]
    [int]$Runs = 5,
    [ValidateSet("png", "webp", "jpg")]
    [string]$Format = "png",
    [switch]$SkipListBench,
    [switch]$NoFallback,
    [switch]$KeepOutputs,
    [string]$JsonOut = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Format-Win32Arg {
    param([string]$Arg)
    if ($null -eq $Arg -or $Arg.Length -eq 0) {
        return '""'
    }
    if ($Arg -notmatch '[\s"]') {
        return $Arg
    }
    # Escape backslashes before quotes and double any trailing backslashes
    $escaped = [System.Text.RegularExpressions.Regex]::Replace($Arg, '(\\*)"', '$1$1\"')
    $escaped = [System.Text.RegularExpressions.Regex]::Replace($escaped, '(\\+)$', '$1$1')
    return '"' + $escaped + '"'
}

function Invoke-NativeTimed {
    param(
        [Parameter(Mandatory = $true)]
        [string]$FilePath,
        [string[]]$Arguments = @()
    )

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $FilePath
    $psi.Arguments = (($Arguments | ForEach-Object { Format-Win32Arg $_ }) -join " ")
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8

    $proc = New-Object System.Diagnostics.Process
    $proc.StartInfo = $psi

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    [void]$proc.Start()
    $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
    $stderrTask = $proc.StandardError.ReadToEndAsync()
    $proc.WaitForExit()
    $sw.Stop()

    $stdout = $stdoutTask.GetAwaiter().GetResult()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    $exitCode = $proc.ExitCode
    $proc.Dispose()

    return [PSCustomObject]@{
        ExitCode  = $exitCode
        ElapsedMs = [Math]::Round($sw.Elapsed.TotalMilliseconds, 2)
        Stdout    = $stdout
        Stderr    = $stderr
    }
}

function Resolve-RgcBinary {
    param([string]$ExplicitPath)

    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        if (-not (Test-Path -LiteralPath $ExplicitPath)) {
            throw "Specified -RgcPath does not exist: $ExplicitPath"
        }
        return [PSCustomObject]@{
            Path    = (Resolve-Path -LiteralPath $ExplicitPath).Path
            Profile = "custom"
        }
    }

    $repoRoot = Split-Path -Parent $PSScriptRoot
    $releaseExe = Join-Path $repoRoot "target\release\rgc-cli.exe"
    if (Test-Path -LiteralPath $releaseExe) {
        return [PSCustomObject]@{
            Path    = $releaseExe
            Profile = "release"
        }
    }

    $debugExe = Join-Path $repoRoot "target\debug\rgc-cli.exe"
    if (Test-Path -LiteralPath $debugExe) {
        Write-Warning "Release binary not found at '$releaseExe'. Falling back to debug binary '$debugExe' (run 'cargo build --release' for accurate benchmarks)."
        return [PSCustomObject]@{
            Path    = $debugExe
            Profile = "debug"
        }
    }

    $cmd = Get-Command "rgc-cli" -ErrorAction SilentlyContinue
    if ($cmd) {
        return [PSCustomObject]@{
            Path    = $cmd.Source
            Profile = "path"
        }
    }

    throw "Could not find rgc-cli binary. Build with 'cargo build --release' or pass -RgcPath."
}

function Resolve-WgcBinary {
    param(
        [string]$ExplicitPath,
        [switch]$Skip
    )

    if ($Skip) {
        return $null
    }

    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        if (-not (Test-Path -LiteralPath $ExplicitPath)) {
            Write-Warning "Specified -WgcPath does not exist: $ExplicitPath. Falling back to rgc-cli-only baseline."
            return $null
        }
        return (Resolve-Path -LiteralPath $ExplicitPath).Path
    }

    $cmd = Get-Command "wgccli" -ErrorAction SilentlyContinue
    if ($cmd) {
        return $cmd.Source
    }

    return $null
}

function Get-PngDimensions {
    param([string]$Path)

    if (-not (Test-Path -LiteralPath $Path)) {
        return $null
    }

    $fs = [System.IO.File]::OpenRead($Path)
    try {
        if ($fs.Length -lt 24) {
            return $null
        }
        $buf = New-Object byte[] 24
        $read = $fs.Read($buf, 0, 24)
        if ($read -lt 24) {
            return $null
        }
        # PNG signature: 89 50 4E 47 0D 0A 1A 0A
        if ($buf[0] -ne 0x89 -or $buf[1] -ne 0x50 -or $buf[2] -ne 0x4E -or $buf[3] -ne 0x47) {
            return $null
        }
        $w = ([uint32]$buf[16] -shl 24) -bor ([uint32]$buf[17] -shl 16) -bor ([uint32]$buf[18] -shl 8) -bor [uint32]$buf[19]
        $h = ([uint32]$buf[20] -shl 24) -bor ([uint32]$buf[21] -shl 16) -bor ([uint32]$buf[22] -shl 8) -bor [uint32]$buf[23]
        return [PSCustomObject]@{
            Width  = [int]$w
            Height = [int]$h
        }
    }
    finally {
        $fs.Dispose()
    }
}

function Get-LatencyStats {
    param([double[]]$Samples)

    if ($null -eq $Samples -or $Samples.Count -eq 0) {
        return [PSCustomObject]@{
            Count    = 0
            MinMs    = $null
            MedianMs = $null
            AvgMs    = $null
            MaxMs    = $null
        }
    }

    $sorted = @($Samples | Sort-Object)
    $n = $sorted.Count
    if (($n % 2) -eq 1) {
        $median = $sorted[[int][Math]::Floor($n / 2)]
    }
    else {
        $median = ($sorted[($n / 2) - 1] + $sorted[$n / 2]) / 2.0
    }

    $sum = 0.0
    foreach ($v in $sorted) {
        $sum += $v
    }

    return [PSCustomObject]@{
        Count    = $n
        MinMs    = [Math]::Round($sorted[0], 2)
        MedianMs = [Math]::Round($median, 2)
        AvgMs    = [Math]::Round($sum / $n, 2)
        MaxMs    = [Math]::Round($sorted[$n - 1], 2)
    }
}

function Convert-HwndToDecimalId {
    param([string]$HwndHex)
    if ([string]::IsNullOrWhiteSpace($HwndHex)) {
        return $null
    }
    $clean = $HwndHex.Trim()
    if ($clean.StartsWith("0x") -or $clean.StartsWith("0X")) {
        return [uint64][Convert]::ToUInt64($clean.Substring(2), 16)
    }
    $parsed = [uint64]0
    if ([uint64]::TryParse($clean, [ref]$parsed)) {
        return $parsed
    }
    return $null
}

function Select-TargetWindow {
    param(
        [array]$RgcWindows,
        [array]$WgcWindows,
        [string]$Query
    )

    $wgcIdSet = @{}
    if ($null -ne $WgcWindows) {
        foreach ($ww in $WgcWindows) {
            if ($ww.state -ne "minimized") {
                $dec = Convert-HwndToDecimalId $ww.hwnd
                if ($null -ne $dec) {
                    $wgcIdSet[[string]$dec] = $ww
                }
            }
        }
    }

    if (-not [string]::IsNullOrWhiteSpace($Query)) {
        $trimmed = $Query.Trim()
        $queryId = Convert-HwndToDecimalId $trimmed
        if ($null -ne $queryId) {
            $byId = $RgcWindows | Where-Object { [uint64]$_.id -eq $queryId } | Select-Object -First 1
            if ($byId) { return $byId }
        }

        $qLower = $trimmed.ToLowerInvariant()
        $byText = $RgcWindows | Where-Object {
            (-not $_.isMinimized) -and (
                ($_.title -and $_.title.ToLowerInvariant().Contains($qLower)) -or
                ($_.appName -and $_.appName.ToLowerInvariant().Contains($qLower))
            )
        } | Select-Object -First 1
        if ($byText) { return $byText }

        throw "No visible window matched -Window '$Query'."
    }

    $ignoredTitles = @(
        "program manager",
        "windows input experience",
        "microsoft text input application",
        "default ime",
        "msctfime ui",
        "nvidia geforce overlay",
        "task switching"
    )

    $eligible = @($RgcWindows | Where-Object {
        (-not $_.isMinimized) -and
        ($_.width -ge 200) -and
        ($_.height -ge 200) -and
        (-not [string]::IsNullOrWhiteSpace($_.title)) -and
        ($ignoredTitles -notcontains $_.title.Trim().ToLowerInvariant())
    })

    if ($eligible.Count -eq 0) {
        $eligible = @($RgcWindows | Where-Object {
            (-not $_.isMinimized) -and ($_.width -ge 100) -and ($_.height -ge 100)
        })
    }

    if ($eligible.Count -eq 0) {
        throw "No eligible visible non-minimized window found on desktop."
    }

    # Prefer a window present in both rgc-cli and wgccli lists for fair comparison.
    if ($wgcIdSet.Count -gt 0) {
        $shared = @($eligible | Where-Object { $wgcIdSet.ContainsKey([string]([uint64]$_.id)) })
        if ($shared.Count -gt 0) {
            return ($shared | Sort-Object { [int64]$_.width * [int64]$_.height } -Descending | Select-Object -First 1)
        }
    }

    return ($eligible | Sort-Object { [int64]$_.width * [int64]$_.height } -Descending | Select-Object -First 1)
}

function Test-RgcSupportsFlag {
    param(
        [string]$RgcExe,
        [string]$FlagName
    )
    $helpRes = Invoke-NativeTimed -FilePath $RgcExe -Arguments @("--help")
    return ($helpRes.ExitCode -eq 0 -and $helpRes.Stdout.Contains($FlagName))
}

function Format-FileSize {
    param([Nullable[long]]$Bytes)
    if ($null -eq $Bytes) { return "n/a" }
    if ($Bytes -ge 1MB) {
        return ("{0:N2} MB" -f ($Bytes / 1MB))
    }
    return ("{0:N1} KB" -f ($Bytes / 1KB))
}

# ----------------------------------------------------------------------------
# 1. Resolve binaries and gather environment info
# ----------------------------------------------------------------------------
$rgcInfo = Resolve-RgcBinary -ExplicitPath $RgcPath
$rgcExe = $rgcInfo.Path
$wgcExe = Resolve-WgcBinary -ExplicitPath $WgcPath -Skip:$SkipWgc

$rgcVersionRes = Invoke-NativeTimed -FilePath $rgcExe -Arguments @("--version")
$rgcVersion = ($rgcVersionRes.Stdout -replace "`r|`n", " ").Trim()
$rgcBinSize = (Get-Item -LiteralPath $rgcExe).Length

$wgcVersion = $null
$wgcBinSize = $null
if ($wgcExe) {
    $wgcVersionRes = Invoke-NativeTimed -FilePath $wgcExe -Arguments @("--version")
    $wgcVersion = ($wgcVersionRes.Stdout -replace "`r|`n", " ").Trim()
    $wgcBinSize = (Get-Item -LiteralPath $wgcExe).Length
}

$useNoFallback = $false
if ($NoFallback) {
    if (Test-RgcSupportsFlag -RgcExe $rgcExe -FlagName "--no-fallback") {
        $useNoFallback = $true
    }
    else {
        Write-Warning "rgc-cli binary does not expose '--no-fallback' yet; running without it."
    }
}

Write-Host ""
Write-Host "=== rgc-cli vs wgccli Live Benchmark ===" -ForegroundColor Cyan
Write-Host ("OS:        {0}" -f [System.Environment]::OSVersion.VersionString)
Write-Host ("rgc-cli:   {0} ({1}, {2}, {3})" -f $rgcVersion, $rgcInfo.Profile, (Format-FileSize $rgcBinSize), $rgcExe)
if ($wgcExe) {
    Write-Host ("wgccli:    {0} ({1}, {2})" -f $wgcVersion, (Format-FileSize $wgcBinSize), $wgcExe)
}
elseif ($SkipWgc) {
    Write-Host "wgccli:    skipped via -SkipWgc (running rgc-cli-only baseline)" -ForegroundColor Yellow
}
else {
    Write-Host "wgccli:    not detected (running rgc-cli-only baseline)" -ForegroundColor Yellow
}
Write-Host ("Config:    warmup={0}, runs={1}, format={2}, noFallback={3}" -f $Warmup, $Runs, $Format, $useNoFallback)

# ----------------------------------------------------------------------------
# 2. Discover target window
# ----------------------------------------------------------------------------
$rgcListProbe = Invoke-NativeTimed -FilePath $rgcExe -Arguments @("--list-windows", "--json")
if ($rgcListProbe.ExitCode -ne 0) {
    throw "rgc-cli --list-windows --json failed (exit $($rgcListProbe.ExitCode)): $($rgcListProbe.Stderr)"
}
$rgcListJson = $rgcListProbe.Stdout | ConvertFrom-Json
if (-not $rgcListJson.ok) {
    throw "rgc-cli --list-windows --json returned ok=false: $($rgcListProbe.Stdout)"
}
$rgcWindows = @($rgcListJson.data)

$wgcWindows = @()
if ($wgcExe) {
    $wgcListProbe = Invoke-NativeTimed -FilePath $wgcExe -Arguments @("--list", "--json")
    if ($wgcListProbe.ExitCode -eq 0) {
        try {
            $wgcListJson = $wgcListProbe.Stdout | ConvertFrom-Json
            if ($wgcListJson.ok -and $wgcListJson.windows) {
                $wgcWindows = @($wgcListJson.windows)
            }
        }
        catch {
            Write-Warning "Failed to parse wgccli --list --json output; proceeding with rgc-cli window list."
        }
    }
}

$target = Select-TargetWindow -RgcWindows $rgcWindows -WgcWindows $wgcWindows -Query $Window
$targetId = [uint64]$target.id
$targetHwndHex = ("0x{0:X8}" -f $targetId)

Write-Host ("Target:    ID={0} ({1}) | {2}x{3} at ({4},{5}) | App='{6}' | Title='{7}'" -f `
    $targetId, $targetHwndHex, $target.width, $target.height, $target.x, $target.y, $target.appName, $target.title)
Write-Host ""

# ----------------------------------------------------------------------------
# 3. Run benchmarks in an isolated temp directory
# ----------------------------------------------------------------------------
$tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("rgc_bench_" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
[void](New-Item -ItemType Directory -Path $tempDir -Force)

$listSummary = @()
$captureSummary = @()

try {
    # --- 3a. Window listing benchmark ---
    if (-not $SkipListBench) {
        for ($i = 0; $i -lt $Warmup; $i++) {
            [void](Invoke-NativeTimed -FilePath $rgcExe -Arguments @("--list-windows", "--json"))
        }
        $rgcListSamples = @()
        $rgcListCount = $null
        for ($i = 0; $i -lt $Runs; $i++) {
            $res = Invoke-NativeTimed -FilePath $rgcExe -Arguments @("--list-windows", "--json")
            if ($res.ExitCode -eq 0) {
                $rgcListSamples += [double]$res.ElapsedMs
                $parsed = $res.Stdout | ConvertFrom-Json
                if ($parsed.ok -and $null -ne $parsed.data) {
                    $rgcListCount = @($parsed.data).Count
                }
            }
        }
        $rgcListStats = Get-LatencyStats -Samples $rgcListSamples
        $listSummary += [PSCustomObject]@{
            Tool        = "rgc-cli"
            RunsOk      = ("{0}/{1}" -f $rgcListStats.Count, $Runs)
            MinMs       = $rgcListStats.MinMs
            MedianMs    = $rgcListStats.MedianMs
            AvgMs       = $rgcListStats.AvgMs
            MaxMs       = $rgcListStats.MaxMs
            WindowCount = $rgcListCount
        }

        if ($wgcExe) {
            for ($i = 0; $i -lt $Warmup; $i++) {
                [void](Invoke-NativeTimed -FilePath $wgcExe -Arguments @("--list", "--json"))
            }
            $wgcListSamples = @()
            $wgcListCount = $null
            for ($i = 0; $i -lt $Runs; $i++) {
                $res = Invoke-NativeTimed -FilePath $wgcExe -Arguments @("--list", "--json")
                if ($res.ExitCode -eq 0) {
                    $wgcListSamples += [double]$res.ElapsedMs
                    $parsed = $res.Stdout | ConvertFrom-Json
                    if ($parsed.ok -and $null -ne $parsed.windows) {
                        $wgcListCount = @($parsed.windows).Count
                    }
                }
            }
            $wgcListStats = Get-LatencyStats -Samples $wgcListSamples
            $listSummary += [PSCustomObject]@{
                Tool        = "wgccli"
                RunsOk      = ("{0}/{1}" -f $wgcListStats.Count, $Runs)
                MinMs       = $wgcListStats.MinMs
                MedianMs    = $wgcListStats.MedianMs
                AvgMs       = $wgcListStats.AvgMs
                MaxMs       = $wgcListStats.MaxMs
                WindowCount = $wgcListCount
            }
        }
    }

    # --- 3b. Single-window capture benchmark: rgc-cli ---
    $rgcCaptureSamples = @()
    $rgcLastDims = "n/a"
    $rgcLastBytes = $null
    $rgcMethods = @()
    $rgcWarnings = @()

    $totalRgcIter = $Warmup + $Runs
    for ($i = 0; $i -lt $totalRgcIter; $i++) {
        $isWarmup = ($i -lt $Warmup)
        $outFile = Join-Path $tempDir ("rgc_run_{0}.{1}" -f $i, $Format)
        $rgcArgs = @("-w", [string]$targetId, "--json", "-o", $outFile)
        if ($useNoFallback) {
            $rgcArgs += "--no-fallback"
        }

        $res = Invoke-NativeTimed -FilePath $rgcExe -Arguments $rgcArgs
        if ($isWarmup) {
            continue
        }

        if ($res.ExitCode -ne 0) {
            Write-Warning ("rgc-cli run {0} failed (exit {1}): {2}" -f ($i - $Warmup + 1), $res.ExitCode, $res.Stderr.Trim())
            continue
        }

        $parsed = $null
        try {
            $parsed = $res.Stdout | ConvertFrom-Json
        }
        catch {
            Write-Warning ("rgc-cli run {0} emitted invalid JSON" -f ($i - $Warmup + 1))
            continue
        }

        if (-not $parsed.ok) {
            Write-Warning ("rgc-cli run {0} returned ok=false: {1}" -f ($i - $Warmup + 1), $res.Stdout.Trim())
            continue
        }

        $rgcCaptureSamples += [double]$res.ElapsedMs

        if (Test-Path -LiteralPath $outFile) {
            $rgcLastBytes = (Get-Item -LiteralPath $outFile).Length
            if ($Format -eq "png") {
                $pngDims = Get-PngDimensions -Path $outFile
                if ($null -ne $pngDims) {
                    $rgcLastDims = ("{0}x{1}" -f $pngDims.Width, $pngDims.Height)
                }
            }
        }
        if ($rgcLastDims -eq "n/a" -and $parsed.data -and $parsed.data.width -and $parsed.data.height) {
            $rgcLastDims = ("{0}x{1}" -f $parsed.data.width, $parsed.data.height)
        }

        $methodProp = $parsed.data.PSObject.Properties["captureMethod"]
        if ($null -ne $methodProp -and -not [string]::IsNullOrWhiteSpace([string]$methodProp.Value)) {
            $rgcMethods += [string]$methodProp.Value
        }
        $warnProp = $parsed.data.PSObject.Properties["warnings"]
        if ($null -ne $warnProp -and $null -ne $warnProp.Value) {
            foreach ($w in @($warnProp.Value)) {
                $rgcWarnings += [string]$w
            }
        }
    }

    $rgcCapStats = Get-LatencyStats -Samples $rgcCaptureSamples
    $uniqueMethods = @($rgcMethods | Select-Object -Unique)
    $rgcMethodSummary = if ($uniqueMethods.Count -gt 0) { $uniqueMethods -join "," } else { "n/a" }

    $captureSummary += [PSCustomObject]@{
        Tool          = "rgc-cli"
        RunsOk        = ("{0}/{1}" -f $rgcCapStats.Count, $Runs)
        MinMs         = $rgcCapStats.MinMs
        MedianMs      = $rgcCapStats.MedianMs
        AvgMs         = $rgcCapStats.AvgMs
        MaxMs         = $rgcCapStats.MaxMs
        Dimensions    = $rgcLastDims
        FileSizeBytes = $rgcLastBytes
        FileSize      = (Format-FileSize $rgcLastBytes)
        CaptureMethod = $rgcMethodSummary
    }

    # --- 3c. Single-window capture benchmark: wgccli (optional) ---
    if ($wgcExe) {
        if ($Format -eq "webp") {
            Write-Warning "wgccli does not support 'webp' output format; skipping wgccli capture comparison for format=webp."
        }
        else {
            $wgcCaptureSamples = @()
            $wgcLastDims = "n/a"
            $wgcLastBytes = $null

            $totalWgcIter = $Warmup + $Runs
            for ($i = 0; $i -lt $totalWgcIter; $i++) {
                $isWarmup = ($i -lt $Warmup)
                $outFile = Join-Path $tempDir ("wgc_run_{0}.{1}" -f $i, $Format)
                $wgcArgs = @("--hwnd", $targetHwndHex, "--out", $outFile, "--format", $Format, "--no-restore", "--json")

                $res = Invoke-NativeTimed -FilePath $wgcExe -Arguments $wgcArgs
                if ($isWarmup) {
                    continue
                }

                if ($res.ExitCode -ne 0) {
                    Write-Warning ("wgccli run {0} failed (exit {1}): {2}" -f ($i - $Warmup + 1), $res.ExitCode, $res.Stderr.Trim())
                    continue
                }

                $parsed = $null
                try {
                    $parsed = $res.Stdout | ConvertFrom-Json
                }
                catch {
                    Write-Warning ("wgccli run {0} emitted invalid JSON" -f ($i - $Warmup + 1))
                    continue
                }

                if (-not $parsed.ok) {
                    Write-Warning ("wgccli run {0} returned ok=false: {1}" -f ($i - $Warmup + 1), $res.Stdout.Trim())
                    continue
                }

                $wgcCaptureSamples += [double]$res.ElapsedMs

                if (Test-Path -LiteralPath $outFile) {
                    $wgcLastBytes = (Get-Item -LiteralPath $outFile).Length
                    if ($Format -eq "png") {
                        $pngDims = Get-PngDimensions -Path $outFile
                        if ($null -ne $pngDims) {
                            $wgcLastDims = ("{0}x{1}" -f $pngDims.Width, $pngDims.Height)
                        }
                    }
                }
                $mwProp = $parsed.PSObject.Properties["matchedWindow"]
                if ($wgcLastDims -eq "n/a" -and $null -ne $mwProp -and $null -ne $mwProp.Value) {
                    $wgcLastDims = ("{0}x{1}" -f $mwProp.Value.width, $mwProp.Value.height)
                }
            }

            $wgcCapStats = Get-LatencyStats -Samples $wgcCaptureSamples
            $captureSummary += [PSCustomObject]@{
                Tool          = "wgccli"
                RunsOk        = ("{0}/{1}" -f $wgcCapStats.Count, $Runs)
                MinMs         = $wgcCapStats.MinMs
                MedianMs      = $wgcCapStats.MedianMs
                AvgMs         = $wgcCapStats.AvgMs
                MaxMs         = $wgcCapStats.MaxMs
                Dimensions    = $wgcLastDims
                FileSizeBytes = $wgcLastBytes
                FileSize      = (Format-FileSize $wgcLastBytes)
                CaptureMethod = "wgc_native"
            }
        }
    }

    # ------------------------------------------------------------------------
    # 4. Print results
    # ------------------------------------------------------------------------
    if ($listSummary.Count -gt 0) {
        Write-Host "--- Window Listing (--json) ---" -ForegroundColor Green
        $listSummary | Format-Table -AutoSize Tool, RunsOk, MinMs, MedianMs, AvgMs, MaxMs, WindowCount | Out-Host
    }

    Write-Host ("--- Single-Window Capture ({0}) ---" -f $Format.ToUpperInvariant()) -ForegroundColor Green
    $captureSummary | Format-Table -AutoSize Tool, RunsOk, MinMs, MedianMs, AvgMs, MaxMs, Dimensions, FileSize, CaptureMethod | Out-Host

    if ($rgcWarnings.Count -gt 0) {
        Write-Host "rgc-cli warnings observed:" -ForegroundColor Yellow
        foreach ($w in ($rgcWarnings | Select-Object -Unique)) {
            Write-Host ("  - {0}" -f $w) -ForegroundColor Yellow
        }
        Write-Host ""
    }

    if ($captureSummary.Count -eq 2 -and $null -ne $captureSummary[0].MedianMs -and $null -ne $captureSummary[1].MedianMs -and $captureSummary[1].MedianMs -gt 0) {
        $ratio = [Math]::Round($captureSummary[0].MedianMs / $captureSummary[1].MedianMs, 2)
        $delta = [Math]::Round($captureSummary[0].MedianMs - $captureSummary[1].MedianMs, 2)
        $sign = if ($delta -ge 0) { "+" } else { "" }
        Write-Host ("Comparison: rgc-cli median is {0}x of wgccli ({1}{2} ms)" -f $ratio, $sign, $delta) -ForegroundColor Cyan
    }

    if ($KeepOutputs) {
        Write-Host ("Captured outputs preserved in: {0}" -f $tempDir) -ForegroundColor DarkGray
    }

    if (-not [string]::IsNullOrWhiteSpace($JsonOut)) {
        $report = [PSCustomObject]@{
            timestampUtc = [DateTime]::UtcNow.ToString("o")
            os           = [System.Environment]::OSVersion.VersionString
            config       = [PSCustomObject]@{
                warmup     = $Warmup
                runs       = $Runs
                format     = $Format
                noFallback = $useNoFallback
            }
            binaries     = [PSCustomObject]@{
                rgcCli = [PSCustomObject]@{
                    path      = $rgcExe
                    profile   = $rgcInfo.Profile
                    version   = $rgcVersion
                    sizeBytes = $rgcBinSize
                }
                wgccli = if ($wgcExe) {
                    [PSCustomObject]@{
                        path      = $wgcExe
                        version   = $wgcVersion
                        sizeBytes = $wgcBinSize
                    }
                }
                else { $null }
            }
            targetWindow = [PSCustomObject]@{
                id      = $targetId
                hwnd    = $targetHwndHex
                title   = $target.title
                appName = $target.appName
                x       = $target.x
                y       = $target.y
                width   = $target.width
                height  = $target.height
            }
            windowList   = $listSummary
            capture      = $captureSummary
            rgcWarnings  = @($rgcWarnings | Select-Object -Unique)
        }
        $jsonDir = Split-Path -Parent $JsonOut
        if (-not [string]::IsNullOrWhiteSpace($jsonDir) -and -not (Test-Path -LiteralPath $jsonDir)) {
            [void](New-Item -ItemType Directory -Path $jsonDir -Force)
        }
        $report | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $JsonOut -Encoding UTF8
        Write-Host ("Benchmark JSON written to: {0}" -f $JsonOut) -ForegroundColor DarkGray
    }
}
finally {
    if (-not $KeepOutputs -and (Test-Path -LiteralPath $tempDir)) {
        Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
