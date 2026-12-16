# Run the isolated Tauri production binary with two independent Git roots.
# Emit CSV on stdout, store no workspace or WebView data outside the fixture.
param(
    [Parameter(Mandatory)][string]$Executable,
    [ValidateSet('baseline','candidate')][string]$Build = 'candidate'
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'isolated-desktop.ps1')
$source = (Resolve-Path -LiteralPath $Executable).Path
$base = (Resolve-Path -LiteralPath $env:TEMP).Path
$name = 'acp-idle-' + [guid]::NewGuid().ToString('N')
$root = Join-Path $base $name
$null = New-Item -ItemType Directory -Path $root
$safeToRemove = $true
try {
    node (Join-Path $PSScriptRoot 'measure-acp-idle.mjs') $root $source
    if ($LASTEXITCODE) { throw 'Cannot seed isolated workspace' }
    foreach ($project in 'one','two') {
        git init --quiet (Join-Path $root $project)
        if ($LASTEXITCODE) { throw 'Cannot isolate project root' }
    }
    $info = New-FixtureDesktopInfo $root
    $info.WorkingDirectory = Join-Path $root 'one'
    Copy-Item -LiteralPath $source -Destination $info.FileName
    $counter = Join-Path $root 'counter.jsonl'
    $health = Join-Path $root '.gold-band/desktop/agent-diagnostics.json'
    $catalog = Join-Path $root '.gold-band/desktop/agent-command-catalogs.json'
    $idleStart = $null
    $job = [AcpFixtureJob]::new($info)
    $safeToRemove = $false
    $child = $job.Child
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        'elapsed_ms,handles,threads,working_set,spawns,new_sessions,job_active'
        do {
            $child.Refresh()
            $lines = if (Test-Path -LiteralPath $counter) { [System.IO.File]::ReadAllText($counter) } else { '' }
            $spawns = [regex]::Matches($lines,'spawn').Count
            $sessions = [regex]::Matches($lines,'session/new').Count
            '{0},{1},{2},{3},{4},{5},{6}' -f $watch.ElapsedMilliseconds,$child.HandleCount,$child.Threads.Count,$child.WorkingSet64,
                $spawns,$sessions,$job.Active
            if ($null -eq $idleStart) {
                if ($Build -eq 'baseline' -and $spawns -ge 5 -and $sessions -ge 2) {
                    $idleStart = $watch.ElapsedMilliseconds
                } elseif ($Build -eq 'candidate' -and $sessions -gt 0 -and (Test-Path -LiteralPath $catalog) -and (Test-Path -LiteralPath $health)) {
                    $observed = Get-Content -Raw -LiteralPath $health | ConvertFrom-Json
                    if ($observed.'fixture-empty'.available -and $observed.'fixture-failure'.available -eq $false) {
                        $idleStart = $watch.ElapsedMilliseconds
                        $catalogTime = [IO.File]::GetLastWriteTimeUtc($catalog)
                    }
                }
                if ($null -eq $idleStart -and $watch.Elapsed.TotalSeconds -gt 90) {
                    Get-Content -LiteralPath (Join-Path $root '.gold-band/logs/runtime.log') -Tail 10 | Write-Host
                    throw 'Cold diagnostics never completed, invalid measurement'
                }
            }
            if ($null -ne $idleStart) {
                if ($Build -eq 'candidate' -and ($spawns -ne 2 -or $sessions -ne 1 -or [IO.File]::GetLastWriteTimeUtc($catalog) -ne $catalogTime)) {
                    throw 'Unexpected adapter starts, sessions or catalog rewrite'
                }
                if ($watch.ElapsedMilliseconds - $idleStart -ge 1800000) {
                    Write-Host "steady_from_ms=$idleStart"
                    break
                }
            }
            if ($child.WaitForExit(1000)) { throw 'Desktop exited during idle measurement' }
        } while ($true)
        $projects = @(Get-ChildItem -LiteralPath (Join-Path $root '.gold-band/projects') -Directory)
        if ($projects.Count -ne 2) { throw "Observed $($projects.Count) project roots" }
    } finally {
        $closing = [System.Diagnostics.Stopwatch]::StartNew()
        try {
            if ($child.HasExited -or ![AcpFixtureWindow]::Close($child) -or !$child.WaitForExit(20000)) {
                throw 'Failed to shut down the isolated desktop'
            }
            Write-Host "exit=$($child.ExitCode) close_ms=$($closing.ElapsedMilliseconds)"
            if ($child.ExitCode) { throw 'Nonzero desktop exit' }
        } finally {
            Confirm-FixtureJobExit $job $closing | ForEach-Object { Write-Host $_ }
            $safeToRemove = $true
        }
    }
} finally {
    $actual = (Resolve-Path -LiteralPath $root).Path
    if (!$safeToRemove) {
        Write-Warning "Preserving fixture directory pending exit confirmation at $actual"
    } elseif ((Split-Path $actual -Parent) -eq $base -and (Split-Path $actual -Leaf) -eq $name) {
        Remove-Item -LiteralPath $actual -Recurse -Force
    }
}
