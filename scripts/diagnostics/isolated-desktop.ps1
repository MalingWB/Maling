# Only test executables built with a distinct Tauri identifier and this title
# may be controlled. Keep the original Process handle for the whole operation.
if (-not ('AcpFixtureJob' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'AcpFixtureJob.cs')
}
if (-not ('AcpFixtureWindow' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Diagnostics;
public static class AcpFixtureWindow {
    delegate bool Visitor(IntPtr window, IntPtr arg);
    [DllImport("user32.dll")] static extern bool EnumWindows(Visitor callback, IntPtr arg);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr hwnd, StringBuilder buf, int size);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr hwnd, StringBuilder buf, int size);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
    static bool Matches(IntPtr hwnd, Process child) {
        uint pid;
        GetWindowThreadProcessId(hwnd, out pid);
        if (child.HasExited || pid != child.Id) return false;
        var buf = new StringBuilder(512);
        GetClassName(hwnd, buf, buf.Capacity);
        if (buf.ToString() != "Tauri Window") return false;
        GetWindowText(hwnd, buf, buf.Capacity);
        return buf.ToString() == "ACP isolated validation";
    }
    static IntPtr OwnedWindow(Process child) {
        int count = 0;
        IntPtr match = IntPtr.Zero;
        EnumWindows((hwnd, arg) => {
            if (Matches(hwnd, child)) { count++; match = hwnd; }
            return true;
        }, IntPtr.Zero);
        return count == 1 && Matches(match, child) ? match : IntPtr.Zero;
    }
    public static bool Close(Process child) {
        var window = OwnedWindow(child);
        return window != IntPtr.Zero && Matches(window, child) && PostMessage(window, 0x10, IntPtr.Zero, IntPtr.Zero);
    }
}
'@
}

function New-FixtureDesktopInfo([string]$Root) {
    $info = [System.Diagnostics.ProcessStartInfo]::new()
    $info.FileName = Join-Path $Root 'fixture-desktop.exe'
    $info.WorkingDirectory = Join-Path $Root 'workspace'
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.WindowStyle = [System.Diagnostics.ProcessWindowStyle]::Hidden
    foreach ($key in 'GOLD_BAND_HOME','MALING_HOME','USERPROFILE','HOME','APPDATA','LOCALAPPDATA','TEMP','TMP') {
        $info.EnvironmentVariables[$key] = $Root
    }
    $info.EnvironmentVariables['WEBVIEW2_USER_DATA_FOLDER'] = Join-Path $Root webview
    return $info
}

function Confirm-FixtureJobExit([AcpFixtureJob]$Job, [System.Diagnostics.Stopwatch]$Closing) {
    try {
        # The process handle can signal before the kernel has removed that
        # process from Job accounting. Use the original WM_CLOSE budget.
        $remaining = $Job.Active
        $atExit = $remaining
        while ($remaining -and $Closing -and $Closing.ElapsedMilliseconds -lt 20000) {
            Start-Sleep -Milliseconds 10
            $remaining = $Job.Active
        }
        if ($Closing) {
            "job_active_at_sample=$atExit job_active_end=$remaining close_to_tree_observation_ms=$($Closing.ElapsedMilliseconds)"
        }
        if ($remaining -ne 0) {
            $Job.DescribeActive()
            throw "The disposable desktop left $remaining active processes. Observation only. No Job termination requested."
        }
    } finally { $Job.Dispose() }
}
