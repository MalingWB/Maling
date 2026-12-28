# Windows only. Supply the isolated production build, with a Tauri identifier
# distinct from the installed desktop app. Never use a user's settings directory.
param(
    [Parameter(Mandatory)][string] $Executable,
    [Parameter(Mandatory)][ValidateSet('normal','unresponsive','blocked-reply')][string] $Scenario,
    [ValidateSet(1,4)][int] $Groups = 1
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'isolated-desktop.ps1')
if ($env:OS -ne 'Windows_NT') { throw 'Windows file sharing and WM_CLOSE are required' }
$source = (Resolve-Path -LiteralPath $Executable).Path
$repository = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$base = (Resolve-Path -LiteralPath $env:TEMP).Path
$name = 'acp-shutdown-' + [guid]::NewGuid().ToString('N')
$root = Join-Path $base $name
$fixture = Join-Path $repository 'tests/fixtures/acp-shutdown.mjs'
node $fixture --prepare $root $Scenario $Groups $source
if ($LASTEXITCODE -ne 0) { throw 'Cannot seed isolated ACP home' }

function Test-FixtureLease([string]$Path) {
    try {
        $stream = [System.IO.File]::Open($Path, 'Open', 'Read', 'None')
        $stream.Dispose()
        return $false
    } catch [System.IO.IOException] {
        if (($_.Exception.HResult -band 65535) -eq 32) { return $true }
        throw
    }
}

$child = $null
$job = $null
$closing = $null
$requested = $false
try {
    $info = New-FixtureDesktopInfo $root
    Copy-Item -LiteralPath $source -Destination $info.FileName
    $job = [AcpFixtureJob]::new($info)
    $child = $job.Child
    $started = [System.Diagnostics.Stopwatch]::StartNew()
    $expected = switch ($Scenario) {
        'normal' { 'session/delete' }
        'blocked-reply' { 'reply-started' }
        'unresponsive' { 'initialize' }
    }
    do {
        if ($child.WaitForExit(50)) { throw 'The isolated client exited before the fixture barrier' }
        $child.Refresh()
        $markers = @(Get-ChildItem -LiteralPath $root -Filter '*.lease')
        $ready = @(Get-ChildItem -LiteralPath $root -Filter 'steps-*' |
            Where-Object { [System.IO.File]::ReadAllText($_.FullName).Contains($expected) })
        if ($started.Elapsed.TotalSeconds -gt 30) { throw 'Fixture did not reach the target state' }
    } until ($markers.Count -eq $Groups*3 -and $ready.Count -eq $Groups)
    $held = @($markers | Where-Object { Test-FixtureLease $_.FullName })
    if ($Scenario -ne 'normal' -and $held.Count -ne $markers.Count) {
        throw 'A fixture exited before the fault was observed'
    }
    $startup = $started.ElapsedMilliseconds
    $handles = $child.HandleCount
    $threads = $child.Threads.Count
    $closing = [System.Diagnostics.Stopwatch]::StartNew()
    $requested = [AcpFixtureWindow]::Close($child)
    if (!$requested -or !$child.WaitForExit(20000)) { throw 'The isolated client needs interactive exit' }
    $exitMs = $closing.ElapsedMilliseconds
    do {
        $remaining = @($markers | Where-Object { Test-FixtureLease $_.FullName })
        if (!$remaining.Count) { break }
        Start-Sleep -Milliseconds 20
    } while ($closing.ElapsedMilliseconds -lt 20000)
    $log = Join-Path $root '.gold-band/logs/runtime.log'
    $lines = @(if (Test-Path -LiteralPath $log) {
        Get-Content -LiteralPath $log | Select-String -Pattern 'application exit cleanup|acp_shutdown_summary|desktop cleanup started|desktop exit decision'
    })
    $lines | ForEach-Object { $_.Line }
    $cleanups = @($lines | Where-Object { $_.Line -match 'desktop cleanup started' })
    $decisions = @($lines | Where-Object { $_.Line -match 'desktop exit decision' })
    $elapsed = $null
    $action = $null
    $confirmed = $false
    if ($decisions.Count -eq 1) {
        $decision = $decisions[0].Line
        if ($decision -match '\belapsed_ms=(\d+)\b') { $elapsed = [long]$Matches[1] }
        if ($decision -match '\baction="?(Exit|Restart)\b') { $action = $Matches[1] }
        $confirmed = $decision -match '\bconfirmed=true\b'
    }
    [PSCustomObject]@{
        Scenario=$Scenario; Groups=$Groups; StartupMs=$startup; Handles=$handles; Threads=$threads
        HeldBefore=$held.Count; CloseToExitMs=$exitMs; Remaining=$remaining.Count; ExitCode=$child.ExitCode; JobActive=$job.Active
        CleanupStarts=$cleanups.Count; Decisions=$decisions.Count; Action=$action
        CleaningToDecisionMs=$elapsed; Confirmed=$confirmed
    }
    if ($remaining.Count -or $child.ExitCode -or (Get-ChildItem -LiteralPath $root -Filter '*.expired')) {
        throw 'Incomplete shutdown or fixture watchdog fired'
    }
    if ($cleanups.Count -ne 1 -or $decisions.Count -ne 1) {
        throw "Expected one cleanup and decision in the host INFO log, observed $($cleanups.Count) / $($decisions.Count)"
    }
    if ($action -ne 'Exit' -or !$confirmed -or $null -eq $elapsed -or $elapsed -gt 15000) {
        throw "Exit not confirmed within budget: action=$action elapsed_ms=$elapsed confirmed=$confirmed"
    }
} catch {
    # The outer Job can also time out. Report the earlier failure before the
    # final observation so both causes remain visible in the test log.
    Write-Warning "Scenario=$Scenario groups=$Groups markers=$($markers.Count) ready=$($ready.Count) requested=$requested failure=$($_.Exception.Message)"
    throw
} finally {
    if ($child -and !$child.HasExited -and !$requested) {
        $closing = [System.Diagnostics.Stopwatch]::StartNew()
        $null = [AcpFixtureWindow]::Close($child)
        $null = $child.WaitForExit(20000)
    }
    try {
        if ($job) { Confirm-FixtureJobExit $job $closing }
    } catch {
        Write-Warning "Preserving fixture directory pending exit confirmation at $root"
        throw
    }
    $actual = (Resolve-Path -LiteralPath $root).Path
    if ((Split-Path $actual -Parent) -eq $base -and (Split-Path $actual -Leaf) -eq $name) {
        Remove-Item -LiteralPath $actual -Recurse -Force
    }
}
