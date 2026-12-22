#requires -Version 7.4
# Run from the checkout, or pass -RepoRoot when using the standalone copy.
# PowerShell 7.4+ preserves native stdout bytes when redirecting git show.
[CmdletBinding()]
param(
    [string]$RepoRoot = (Get-Location).Path,
    [string]$TempRoot = (Join-Path $env:LOCALAPPDATA 'Temp'),
    [switch]$Offline
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
if (-not $IsWindows) { throw 'This check requires Windows.' }
$root = (Resolve-Path -LiteralPath $RepoRoot).Path
$temp = (Resolve-Path -LiteralPath $TempRoot).Path
if (-not (Test-Path -LiteralPath "$root/tests/ai_dynamic_node.rs" -PathType Leaf)) {
    throw 'Pass -RepoRoot pointing to the Maling checkout.'
}
foreach ($key in 'GIT_DIR','GIT_WORK_TREE','GIT_COMMON_DIR','GIT_INDEX_FILE','GIT_OBJECT_DIRECTORY',
                 'GIT_CONFIG','GIT_CEILING_DIRECTORIES','GOLD_BAND_HOME') {
    if (Test-Path -LiteralPath "Env:$key") { throw "Unexpected override $key. Use a clean shell." }
}
$head = git -C $root rev-parse --verify HEAD
if ($LASTEXITCODE -ne 0) { throw 'Cannot identify checkout.' }
$changes = @(git -C $root status --porcelain=v1 -- src tests src-tauri/src Cargo.toml Cargo.lock src-tauri/Cargo.toml build.rs .cargo resources)
if ($LASTEXITCODE -ne 0) { throw 'Cannot identify local source changes.' }
$original = @{}
foreach ($key in 'TEMP','TMP','LC_ALL','RUST_TEST_THREADS','CARGO_INCREMENTAL','CARGO_PROFILE_TEST_DEBUG','CARGO_PROFILE_DEV_DEBUG') {
    $original[$key] = [Environment]::GetEnvironmentVariable($key)
}
$cases = @(
    'git::source_control::tests::merge_abort_restores_the_pre_merge_state'
    'git::source_control::tests::rebase_skip_discards_the_current_commit_and_continues'
    'git::source_control::tests::typed_discard_restores_only_selected_file_including_index_and_rename'
    'git::tests::nested_worktree_can_fork_from_parent_checkpoint'
    'ai_dynamic_dirty_workspace_reminder_commits_only_delivery_and_forks_one_baseline'
)
function Invoke-FixtureGit {
    & git -C $fixture @args
    if ($LASTEXITCODE -ne 0) { throw "git $($args[0]) failed in the synthetic repository" }
}
function Get-ByteCheck([string]$file, [byte[]]$expected) {
    $actual = [IO.File]::ReadAllBytes($file)
    [ordered]@{
        length = $actual.Length
        exact = [Linq.Enumerable]::SequenceEqual($expected, $actual)
        prefix = [Convert]::ToHexString($actual, 0, [Math]::Min(16, $actual.Length))
    }
}
function Get-ExactCaseResults([string]$output, [string[]]$names) {
    foreach ($case in $names) {
        $hits = [regex]::Matches($output, "(?m)^test $([regex]::Escape($case)) \.\.\. (ok|FAILED|ignored)(?:, [^\r\n]*)?\r?$")
        [ordered]@{
            name = $case
            result = if ($hits.Count -eq 1) { $hits[0].Groups[1].Value } else { 'unconfirmed' }
        }
    }
}
Push-Location -LiteralPath $root
try {
    $env:TEMP = $env:TMP = $temp
    $env:LC_ALL = 'C'
    $env:RUST_TEST_THREADS = '1'
    $env:CARGO_INCREMENTAL = $env:CARGO_PROFILE_TEST_DEBUG = $env:CARGO_PROFILE_DEV_DEBUG = '0'
    $discovery = git -C $temp rev-parse --git-dir 2>&1
    if ($LASTEXITCODE -ne 128 -or "$discovery" -notmatch 'not a git repository') {
        throw 'Use a short -TempRoot outside any repository.'
    }
    $log = New-Item -ItemType Directory -Path (Join-Path $temp ("git-check-" + [guid]::NewGuid().ToString('N')))
    Write-Host "Evidence directory $($log.FullName)"
    $summary = [ordered]@{
        head = $head
        sourceChanges = $changes
        scriptSha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $PSCommandPath).Hash
        windows = [Environment]::OSVersion.VersionString
        powershell = $PSVersionTable.PSVersion.ToString()
        offline = $Offline.IsPresent
        time = (Get-Date -Format o)
        git = (git --version)
        rustc = (rustc --version)
        cargo = (cargo --version)
        probe = @()
    }
    $fixture = (New-Item -ItemType Directory -Path (Join-Path $log.FullName 'fixture')).FullName
    try {
        Invoke-FixtureGit init --quiet
        $top = Invoke-FixtureGit rev-parse --show-toplevel
        if (-not (Test-Path -LiteralPath "$fixture/.git" -PathType Container) -or
            (Resolve-Path -LiteralPath $top).Path -ne $fixture) {
            throw 'Synthetic Git repository was not created in the fixture.'
        }
        Invoke-FixtureGit config --local core.autocrlf false
        $expected = [Text.Encoding]::UTF8.GetBytes("base`n")
        foreach ($name in 'tracked.txt','conflict.txt','parent.txt','foundation.txt','fixture') {
            $file = Join-Path $fixture $name
            $indexCopy = Join-Path $fixture 'index.bin'
            [IO.File]::WriteAllBytes($file, $expected)
            $written = Get-ByteCheck $file $expected
            Invoke-FixtureGit add -- $name
            git -C $fixture show ":$name" > $indexCopy
            if ($LASTEXITCODE -ne 0) { throw 'Cannot read index blob.' }
            $index = Get-ByteCheck $indexCopy $expected
            [IO.File]::WriteAllBytes($file, [Text.Encoding]::UTF8.GetBytes("changed`n"))
            Invoke-FixtureGit restore --worktree -- $name
            $restored = Get-ByteCheck $file $expected
            git -C $fixture diff --quiet -- $name
            $summary.probe += [ordered]@{
                name = $name
                written = $written
                index = $index
                restored = $restored
                diffExit = $LASTEXITCODE
            }
        }
    } catch {
        $summary.probeError = $_.Exception.Message
    } finally {
        if ((Resolve-Path -LiteralPath $fixture).Path -ne (Join-Path $log.FullName 'fixture') -or
            ((Get-Item -LiteralPath $fixture -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw 'Unexpected fixture path.'
        }
        Remove-Item -LiteralPath $fixture -Recurse -Force
    }
    $summary.probePassed = $summary.probe.Count -eq 5 -and -not $summary.probeError -and
        -not ($summary.probe | Where-Object { -not ($_.written.exact -and $_.index.exact -and $_.restored.exact) -or $_.diffExit -ne 0 })
    $summaryPath = Join-Path $log.FullName 'summary.json'
    $summary | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $summaryPath
    $cargoLog = Join-Path $log.FullName 'cargo.log'
    $flags = @('test','--locked','--workspace','--lib','--test','ai_dynamic_node','--no-fail-fast','-j','2','--color','never')
    if ($Offline) { $flags += '--offline' }
    & cargo @flags -- --exact --test-threads=1 @cases *> $cargoLog
    $summary.cargoExit = $LASTEXITCODE
    $output = Get-Content -LiteralPath $cargoLog -Raw
    $summary.cases = @(Get-ExactCaseResults $output $cases)
    $summary.passed = $summary.probePassed -and $summary.cargoExit -eq 0 -and
        @($summary.cases | Where-Object result -eq 'ok').Count -eq $cases.Count
    $summary | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $summaryPath
    $summary.cases | ForEach-Object { Write-Host "$($_.result) $($_.name)" }
    Write-Host "Git byte check $($summary.probePassed), Cargo exit $($summary.cargoExit), overall $($summary.passed)"
    if (-not $summary.passed) { throw "Verification incomplete or failed. See $summaryPath and $cargoLog" }
} finally {
    Pop-Location
    foreach ($item in $original.GetEnumerator()) {
        [Environment]::SetEnvironmentVariable($item.Key, $item.Value)
    }
}
