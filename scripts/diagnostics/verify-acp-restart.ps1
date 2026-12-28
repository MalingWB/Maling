# Manual Windows release integration. Run with pwsh after the release desktop
# build and a release desktop test build (Tauri's empty test Context is needed).
# -CheckAdmission places a probe between Cleaning and cleanup startup.
# -StallCleanup blocks the normal cleanup indefinitely in the first host.
# Uses local dependencies only. No installed desktop or updater is invoked.
[CmdletBinding()]
param([switch]$StallCleanup, [switch]$CheckAdmission)
$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'Windows and PowerShell 7 are required' }
. (Join-Path $PSScriptRoot 'isolated-desktop.ps1')
$release = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../../target/release')).Path
$deps = Join-Path $release deps
$metadata = Join-Path $release .fingerprint
$base = (Resolve-Path -LiteralPath $env:TEMP).Path
$name = 'acp-restart-' + [guid]::NewGuid().ToString('N')
$dir = (New-Item -ItemType Directory -Path (Join-Path $base $name)).FullName
$previous = $env:ACP_RESTART_FIXTURE
$previousPackage = $env:CARGO_PKG_NAME
$job = $null
$awaitingJobExit = $false

function Get-ReleaseArtifact([string]$Crate, $Graph) {
    $expected = ($Graph.deps | Where-Object { $_[1] -eq $Crate })[3]
    $prefix = $Crate.Replace('_','?')
    foreach ($folder in Get-ChildItem -LiteralPath $metadata -Directory -Filter "$prefix-*") {
        $checksum = Join-Path $folder.FullName "lib-$Crate"
        if (!(Test-Path -LiteralPath $checksum -PathType Leaf)) { continue }
        $bytes = [Convert]::FromHexString((Get-Content -Raw -LiteralPath $checksum).Trim())
        if ([BitConverter]::ToUInt64($bytes) -ne $expected) { continue }
        $path = Join-Path $deps ("lib$Crate-" + $folder.Name.Split('-')[-1] + '.rlib')
        if (Test-Path -LiteralPath $path) { return $path }
    }
    throw "Missing cached release artifact for $Crate"
}

try {
    $env:ACP_RESTART_FIXTURE = $dir
    $env:CARGO_PKG_NAME = 'acp-restart-fixture'
    $null = New-Item -ItemType Directory -Path (Join-Path $dir workspace)
    if ($StallCleanup) { New-Item -ItemType File -Path (Join-Path $dir stall) | Out-Null }
    if ($CheckAdmission) { New-Item -ItemType File -Path (Join-Path $dir check-admission) | Out-Null }
    $info = New-FixtureDesktopInfo $dir
    $desktop = Get-ChildItem -LiteralPath $metadata -Directory -Filter 'gold-band-desktop-*' |
        ForEach-Object { Get-ChildItem -LiteralPath $_.FullName -File -Filter 'test-bin-gold-band-desktop.json' } |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    $core = Get-ChildItem -LiteralPath $deps -Filter 'libgold_band-*.rlib' |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (!$desktop -or !$core) { throw 'Build the Windows release desktop and release desktop tests first.' }
    $testGraph = Get-Content -Raw -LiteralPath $desktop.FullName | ConvertFrom-Json
    $coreName = $core.BaseName.Substring(3).Replace('gold_band','gold-band')
    $coreGraph = Get-Content -Raw -LiteralPath "$metadata/$coreName/lib-gold_band.json" | ConvertFrom-Json
    $argsForCompiler = @('--edition','2024','-C','opt-level=3','-C','debuginfo=0','-L',"dependency=$deps")
    foreach ($crate in 'tauri','tokio','anyhow','serde','serde_json','uuid') {
        $argsForCompiler += @('--extern', "$crate=$(Get-ReleaseArtifact $crate $testGraph)")
    }
    foreach ($crate in 'tracing','tracing_subscriber') {
        $argsForCompiler += @('--extern', "$crate=$(Get-ReleaseArtifact $crate $coreGraph)")
    }
    $argsForCompiler += @('--extern', "gold_band=$($core.FullName)")
    $cache = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    foreach ($lib in Get-ChildItem -Directory -Path "$cache/registry/src/*/windows_x86_64_msvc-*/lib") {
        $argsForCompiler += @('-L', "native=$($lib.FullName)")
    }
    $manifest = Join-Path $dir 'fixture.manifest'
    Set-Content -LiteralPath $manifest -Value @'
<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
<dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
</assembly>
'@
    $argsForCompiler += @('-C','link-arg=/MANIFEST:EMBED','-C',"link-arg=/MANIFESTINPUT:$manifest")
    $source = Join-Path $PSScriptRoot 'acp-restart.rs'
    rustc @argsForCompiler -o $info.FileName $source
    if ($LASTEXITCODE) { throw 'Restart fixture compilation failed' }

    $started = [Diagnostics.Stopwatch]::StartNew()
    $job = [AcpFixtureJob]::new($info)
    $awaitingJobExit = $true
    if (!$job.Child.WaitForExit(40000)) { throw 'First host did not complete' }
    $first = $started.ElapsedMilliseconds
    $exitCode = $job.Child.ExitCode
    $original = $job.Child.Id
    $closing = [Diagnostics.Stopwatch]::StartNew()
    try { Confirm-FixtureJobExit $job $closing } finally { $job = $null }
    $awaitingJobExit = $false
    if ($exitCode -or (Test-Path -LiteralPath (Join-Path $dir expired))) { throw 'Host failure or fixture timeout' }
    if (Test-Path -LiteralPath (Join-Path $dir duplicate)) { throw 'A second restart was requested' }
    if ($CheckAdmission) {
        $outcome = Get-Content -Raw -LiteralPath (Join-Path $dir 'late-result')
        if ($outcome -ne 'denied') { throw "Late process was $outcome between the Cleaning transition and spawn_cleanup" }
        if ((Get-Content -Raw -LiteralPath (Join-Path $dir 'git-denied')) -ne 'true') {
            throw 'Git identity query missed the Cleaning admission boundary'
        }
    }
    if (Test-Path -LiteralPath (Join-Path $dir late-signal)) { throw 'A late probe executed after Cleaning' }
    foreach ($action in 'restart','exit') {
        $complete = [int](Get-Content -Raw -LiteralPath (Join-Path $dir "$action.complete"))
        if ($complete -le 0 -or (($action -eq 'restart') -ne ($complete -eq $original))) {
            throw "Unexpected $action host"
        }
        $lines = Get-Content -LiteralPath (Join-Path $dir "$action.log")
        $starts = @($lines | Where-Object { $_ -match 'desktop cleanup started' })
        if ($starts.Count -ne 1) { throw "Missing unique $action cleanup: $lines" }
        $decisions = @($lines | Where-Object { $_ -match 'desktop exit decision' })
        if ($decisions.Count -ne 1 -or $decisions[0] -notmatch "action=$action\b.*elapsed_ms=(\d+).*confirmed=true") {
            throw "Missing unique confirmed $action decision: $lines"
        }
        $ms = [long]$Matches[1]
        if ($ms -gt 15000 -or ($action -eq 'restart' -and $StallCleanup -and $ms -lt 13000)) {
            throw "Invalid $action decision time: $ms"
        }
        [PSCustomObject]@{
            Action=$action; Host=$complete; Confirmed=$true
            Stall=($action -eq 'restart' -and $StallCleanup)
            AdmissionChecked=($action -eq 'restart' -and $CheckAdmission)
            CleaningToDecisionMs=$ms; StartupThroughRestartMs=$first; BothHostsAndTreeMs=$started.ElapsedMilliseconds
        }
    }
} catch {
    if ($started) {
        Write-Warning "Restart fixture failed after $($started.ElapsedMilliseconds) ms. First host status $exitCode"
        $artifacts = Get-ChildItem -LiteralPath $dir -File | Where-Object { $_.Extension -ne '.exe' }
        Write-Warning ("Fixture artifacts: " + ($artifacts.Name -join ', '))
        foreach ($artifact in $artifacts | Where-Object { $_.Extension -eq '.log' }) {
            Write-Warning (Get-Content -LiteralPath $artifact.FullName -Tail 12 | Out-String)
        }
    }
    throw
} finally {
    $env:ACP_RESTART_FIXTURE = $previous
    $env:CARGO_PKG_NAME = $previousPackage
    if ($job) { $job.Dispose() }
    $actual = (Resolve-Path -LiteralPath $dir).Path
    if ($awaitingJobExit) {
        Write-Warning "Preserving fixture directory pending exit confirmation at $actual"
    } elseif ((Split-Path $actual -Parent) -eq $base -and (Split-Path $actual -Leaf) -eq $name) {
        Remove-Item -LiteralPath $actual -Recurse -Force
    }
}
