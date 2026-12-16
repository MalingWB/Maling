# Requires the disposable production build with a separate Tauri identifier.
# Runs on Windows, Node 22+ and the standard .NET Framework C# compiler.
param(
    [Parameter(Mandatory)][string] $Executable,
    [ValidateSet('cold','reuse','menu','review','all')][string] $Scenario = 'all',
    [ValidateRange(1,100)][int] $Samples = 20,
    [switch] $ProcessOnly,
    [ValidateSet('baseline','candidate')][string] $Build = 'candidate'
)
$ErrorActionPreference = 'Stop'
if ($Scenario -eq 'menu' -and $ProcessOnly) {
    throw 'The menu scenario requires WebView2 enabled'
}
if ($Scenario -eq 'review' -and ($ProcessOnly -or $Build -ne 'candidate')) {
    throw 'The review scenario requires the candidate with WebView2 enabled'
}
. (Join-Path $PSScriptRoot 'isolated-desktop.ps1')
$source = (Resolve-Path -LiteralPath $Executable).Path
$base = (Resolve-Path -LiteralPath $env:TEMP).Path
$driver = Join-Path $PSScriptRoot 'measure-acp-desktop.mjs'
$adapter = Join-Path $PSScriptRoot '../../tests/fixtures/acp-cold.cs'
$compiler = Join-Path $env:SystemRoot 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'

function Invoke-FixturePass([string]$Label) {
    node $driver prepare $root $Label $source
    if ($LASTEXITCODE) { throw 'Failed to prepare synthetic workspace' }
    $info = New-FixtureDesktopInfo $root
    $info.EnvironmentVariables['WEBVIEW2_USER_DATA_FOLDER'] = Join-Path $root "webview-$Label"
    if (!$ProcessOnly) {
        $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
        $listener.Start()
        $port = $listener.LocalEndpoint.Port
        $listener.Stop()
        $info.EnvironmentVariables['WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS'] = "--remote-debugging-port=$port --remote-debugging-address=127.0.0.1 --disable-backgrounding-occluded-windows --disable-background-timer-throttling --disable-renderer-backgrounding"
    }
    $log = Join-Path $root '.gold-band/logs/runtime.log'
    $priorLength = if (Test-Path -LiteralPath $log) { (Get-Item -LiteralPath $log).Length } else { 0 }
    $start = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $job = [AcpFixtureJob]::new($info)
    $script:awaitingJobExit = $true
    $child = $job.Child
    try {
        $clock = [System.Diagnostics.Stopwatch]::StartNew()
        do {
            if ($child.WaitForExit(20)) { throw 'Lost desktop process' }
            $initialized = (Test-Path -LiteralPath $log) -and ((Get-Item -LiteralPath $log).Length -gt $priorLength)
            if ($clock.ElapsedMilliseconds -gt 30000) { throw 'Desktop runtime did not initialize' }
        } until ($initialized)
        if ($ProcessOnly) {
            node $driver process $root $Label $start $Samples $Build
            if ($LASTEXITCODE) {
                Get-Content -LiteralPath $log |
                    Select-String -Pattern 'agent probe|WARN|ERROR' |
                    Select-Object -Last 45 |
                    ForEach-Object { $_.Line }
                throw "The $Label process measurement failed"
            }
            return
        }
        $endpoint = [System.Diagnostics.Stopwatch]::StartNew()
        do {
            if ($child.WaitForExit(20)) { throw 'Lost desktop process' }
            $listeners = @(Get-CimInstance -Namespace root/StandardCimv2 -ClassName MSFT_NetTCPConnection -Filter "LocalPort=$port AND State=2")
            if (!$listeners.Count -and $endpoint.ElapsedMilliseconds -gt 10000) {
                $views = Get-CimInstance -ClassName Win32_Process -Filter "ParentProcessId = $($child.Id) AND Name='msedgewebview2.exe'" |
                    Where-Object { $_.CommandLine.Contains($root) }
                foreach ($view in $views) {
                    "private WebView created=$($view.CreationDate)"
                    Get-CimInstance -Namespace root/StandardCimv2 -ClassName MSFT_NetTCPConnection -Filter "OwningProcess = $($view.ProcessId) AND State = 2" |
                        Select-Object LocalAddress,LocalPort | Out-String
                }
                if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log -Tail 4 }
                throw "No private WebView2 listener on loopback port $port"
            }
        } until ($listeners.Count)
        if ($listeners.Count -ne 1 -or $listeners[0].LocalAddress -ne '127.0.0.1') {
            throw 'WebView2 endpoint is not a private loopback listener'
        }
        $owned = Get-CimInstance -ClassName Win32_Process -Filter "ProcessId = $($listeners[0].OwningProcess) AND ParentProcessId = $($child.Id) AND Name='msedgewebview2.exe'"
        if (!$owned -or !$owned.CommandLine.Contains($root) -or !$owned.CommandLine.Contains("--remote-debugging-port=$port") -or $child.HasExited) {
            throw 'No matching isolated WebView2 process'
        }
        node $driver measure $root $Label $start $Samples $Build $port
        if ($LASTEXITCODE) {
            Get-Content -LiteralPath $log -Tail 5
            throw "The $Label measurement failed"
        }
    } finally {
        $closing = [System.Diagnostics.Stopwatch]::StartNew()
        try {
            if (Test-Path -LiteralPath (Join-Path $root 'hold')) {
                Remove-Item -LiteralPath (Join-Path $root 'hold')
            }
            if (!$child.HasExited -and (![AcpFixtureWindow]::Close($child) -or !$child.WaitForExit(20000))) {
                throw "Unable to close this isolated desktop at $root"
            }
            if ($child.ExitCode) { throw "The isolated client exited with code $($child.ExitCode)" }
        } finally {
            Confirm-FixtureJobExit $job $closing
            $script:awaitingJobExit = $false
        }
    }
}

# Response ordering tests deliberately delay IPC. Keep them out of the timings.
$suites = if ($Scenario -eq 'review') { 'review' } else { 'cold','menu' }
foreach ($suite in $suites) {
    if ($ProcessOnly -and $suite -ne 'cold') { continue }
    if ($Scenario -notin $suite,'all' -and !($Scenario -eq 'reuse' -and $suite -eq 'cold')) { continue }
    $name = 'acp-measure-' + [guid]::NewGuid().ToString('N')
    $root = Join-Path $base $name
    $script:awaitingJobExit = $false
    $null = New-Item -ItemType Directory -Path $root
    try {
        & $compiler /nologo /reference:System.Web.Extensions.dll /out:"$root/agent.exe" $adapter
        if ($LASTEXITCODE) { throw 'Failed to build synthetic Agent' }
        Copy-Item -LiteralPath $source -Destination (Join-Path $root fixture-desktop.exe)
        if ($suite -eq 'cold') {
            Invoke-FixturePass 'all'
            if ($Scenario -ne 'reuse') { Invoke-FixturePass 'partial' }
            Invoke-FixturePass 'none'
        } elseif ($suite -eq 'review') {
            Invoke-FixturePass 'seed'
            Invoke-FixturePass 'review'
        } else {
            foreach ($label in 'seed','100','500','1000') { Invoke-FixturePass $label }
        }
    } finally {
        $actual = (Resolve-Path -LiteralPath $root).Path
        if ($script:awaitingJobExit) {
            Write-Warning "Preserving fixture directory pending exit confirmation at $actual"
        } elseif ((Split-Path $actual -Parent) -eq $base -and (Split-Path $actual -Leaf) -eq $name) {
            Remove-Item -LiteralPath $actual -Recurse -Force
        }
    }
}
