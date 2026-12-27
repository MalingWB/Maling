# Run the Windows process module or its Job capability probe without linking
# the full desktop. Uses only cached sources and libraries from a local build.
param(
    [string]$Dependencies = (Join-Path $PSScriptRoot '..\..\target\debug\deps'),
    [string]$Filter = 'process::',
    [switch]$Stress,
    [switch]$JobAtCreation
)
$ErrorActionPreference = 'Stop'
$deps = (Resolve-Path -LiteralPath $Dependencies).Path
$sourceRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..\src')).Path
$root = (Resolve-Path -LiteralPath ([IO.Path]::GetTempPath())).Path.TrimEnd('\')
$prefix = if ($JobAtCreation) { 'gold-band-job-probe-' } else { 'gold-band-groups-' }
$name = $prefix + [Guid]::NewGuid().ToString('N')
$dir = (New-Item -ItemType Directory -Path (Join-Path $root $name)).FullName
$homeBefore = $env:GOLD_BAND_HOME
$stressBefore = $env:GOLD_BAND_GROUP_STRESS
try {
    $env:GOLD_BAND_HOME = $dir
    if ($Stress) { $env:GOLD_BAND_GROUP_STRESS = '100' }
    $exe = Join-Path $dir 'process_test.exe'
    $extra = @()
    $registry = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    foreach ($library in Get-ChildItem -Directory -Path (Join-Path $registry 'registry\src\*\windows_x86_64_msvc-*\lib')) {
        $extra += @('-L', "native=$($library.FullName)")
    }

    # Build just the binding crate so the probe also works with dependencies
    # cached before the rollout. Never invoke cargo, fetch or relock.
    $targets = Get-ChildItem -LiteralPath $deps -Filter 'libwindows_targets-*.rlib' |
        Where-Object {
            $depfile = Join-Path $deps ($_.BaseName.Substring(3) + '.d')
            (Test-Path -LiteralPath $depfile) -and
                ((Get-Content -LiteralPath $depfile -First 1) -match 'windows-targets-0\.52\.')
        } | Select-Object -First 1
    $sdk = Get-ChildItem -File -Path (Join-Path $registry 'registry\src\*\windows-sys-0.59.0\src\lib.rs') |
        Select-Object -First 1
    if (!$sdk -or !$targets) { throw 'Build the Windows debug target once or pass -Dependencies.' }
    $bindings = Join-Path $dir 'libwindows_sys.rlib'
    $response = Join-Path $dir 'sdk-flags.rsp'
    $flags = @(
        'Win32', 'Win32_Foundation', 'Win32_Storage', 'Win32_Storage_FileSystem',
        'Win32_Security', 'Win32_System', 'Win32_System_Diagnostics',
        'Win32_System_Diagnostics_ProcessSnapshotting', 'Win32_System_Diagnostics_Debug',
        'Win32_System_JobObjects', 'Win32_System_Kernel', 'Win32_System_Threading'
    )
    [IO.File]::WriteAllLines($response, [string[]]($flags | ForEach-Object { '--cfg=feature="' + $_ + '"' }))
    rustc --edition 2021 --crate-type rlib --crate-name windows_sys -C debuginfo=0 -L "dependency=$deps" --extern "windows_targets=$($targets.FullName)" "@$response" -o $bindings $sdk.FullName
    if ($LASTEXITCODE -ne 0) { throw 'Failed to compile Windows API bindings.' }
    $extra += @('--extern', "windows_sys=$bindings")

    if ($JobAtCreation) {
        $source = Join-Path $PSScriptRoot 'job_at_creation.rs'
    } else {
        foreach ($crate in @('winreg','dirs','dunce','tempfile','parking_lot','tracing')) {
            $lib = Get-ChildItem -LiteralPath $deps -Filter "lib$crate-*.rlib" |
                Sort-Object LastWriteTime -Descending | Select-Object -First 1
            if (!$lib) { throw "Missing $crate in $deps" }
            $extra += @('--extern', "$crate=$($lib.FullName)")
        }
        $source = Join-Path $dir 'suite.rs'
        Copy-Item -LiteralPath (Join-Path $sourceRoot 'process.rs') -Destination $dir
        Copy-Item -LiteralPath (Join-Path $sourceRoot 'process') -Destination $dir -Recurse
        [IO.File]::WriteAllText($source, 'mod process;')
        $extra += @('--test', '-A', 'dead_code')
    }
    rustc --edition 2024 -C debuginfo=0 -L "dependency=$deps" @extra -o $exe $source
    if ($LASTEXITCODE -ne 0) { throw 'Failed to compile process tests.' }
    Push-Location -LiteralPath $dir
    try {
        if ($JobAtCreation) { & $exe } else { & $exe $Filter --test-threads=1 --nocapture }
        if ($LASTEXITCODE -ne 0) { throw 'Process verification failed.' }
    } finally { Pop-Location }
} finally {
    $env:GOLD_BAND_HOME = $homeBefore
    $env:GOLD_BAND_GROUP_STRESS = $stressBefore
    $resolved = (Resolve-Path -LiteralPath $dir).Path
    if ([IO.Path]::GetDirectoryName($resolved) -eq $root -and [IO.Path]::GetFileName($resolved) -eq $name) {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
