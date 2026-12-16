// Observation-only private Job. Windows can put newly launched input-method
// helpers in this Job. Never signal members or kill them on handle release.
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Collections.Generic;
using System.Text;
using System.Threading;
using Microsoft.Win32.SafeHandles;

public sealed class AcpFixtureJob : IDisposable {
    [StructLayout(LayoutKind.Sequential)] struct Startup {
        public int size;
        public IntPtr reserved, desktop, title;
        public int x, y, width, height, columns, rows, fill, flags;
        public short show, reserved2;
        public IntPtr padding, input, output, error;
    }
    [StructLayout(LayoutKind.Sequential)] struct Created {
        public IntPtr process, thread;
        public int pid, tid;
    }
    [StructLayout(LayoutKind.Sequential)] struct Accounting {
        public long user, kernel, periodUser, periodKernel;
        public uint faults, total, active, terminated;
    }
    [DllImport("kernel32.dll", SetLastError=true)] static extern SafeFileHandle CreateJobObject(IntPtr attributes, IntPtr name);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool QueryInformationJobObject(SafeFileHandle job, int kind, out Accounting stats, int size, IntPtr used);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool QueryInformationJobObject(SafeFileHandle job, int kind, IntPtr data, int size, IntPtr used);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool IsProcessInJob(IntPtr process, SafeFileHandle job, out bool inJob);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool AssignProcessToJobObject(SafeFileHandle job, IntPtr child);
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool CreateProcess(string path, StringBuilder command, IntPtr process, IntPtr thread,
        bool inherit, uint options, IntPtr environment, string cwd, ref Startup startup, out Created created);
    [DllImport("kernel32.dll", SetLastError=true)] static extern uint ResumeThread(IntPtr thread);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool TerminateProcess(IntPtr process, int status);
    readonly SafeFileHandle job = CreateJobObject(IntPtr.Zero, IntPtr.Zero);
    public readonly Process Child;
    public AcpFixtureJob(ProcessStartInfo info) {
        if (job.IsInvalid) throw new Win32Exception();
        var env = new List<string>();
        foreach (string key in info.EnvironmentVariables.Keys) env.Add(key + "=" + info.EnvironmentVariables[key]);
        env.Sort(StringComparer.OrdinalIgnoreCase);
        var environment = Marshal.StringToHGlobalUni(String.Join("\0", env) + "\0");
        var startup = new Startup { size = Marshal.SizeOf(typeof(Startup)), flags = 1, show = 0 };
        Created child;
        try {
            // CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED
            if (!CreateProcess(info.FileName, new StringBuilder("\"" + info.FileName + "\""), IntPtr.Zero,
                IntPtr.Zero, false, 0x08000404, environment, info.WorkingDirectory, ref startup, out child))
                throw new Win32Exception();
        } finally { Marshal.FreeHGlobal(environment); }
        try {
            if (!AssignProcessToJobObject(job, child.process)) throw new Win32Exception();
            Child = Process.GetProcessById(child.pid);
            GC.KeepAlive(Child.Handle);
            if (ResumeThread(child.thread) != 1) throw new Win32Exception();
        } catch {
            // Only the creation handle, while the test EXE is still suspended.
            TerminateProcess(child.process, 91);
            Dispose();
            throw;
        } finally {
            CloseHandle(child.thread);
            CloseHandle(child.process);
        }
    }
    public uint Active {
        get {
            Accounting stats;
            if (!QueryInformationJobObject(job, 1, out stats, Marshal.SizeOf(typeof(Accounting)), IntPtr.Zero))
                throw new Win32Exception();
            return stats.active;
        }
    }
    // Diagnostic names are sampled from retained members of this private Job.
    // IDs read here are never used for cleanup.
    public string[] DescribeActive() {
        const int JobObjectBasicProcessIdList = 3;
        int bytes = 8 + IntPtr.Size * 256;
        IntPtr buffer = Marshal.AllocHGlobal(bytes);
        var lines = new List<string>();
        try {
            if (!QueryInformationJobObject(job, JobObjectBasicProcessIdList, buffer, bytes, IntPtr.Zero))
                throw new Win32Exception();
            int count = Marshal.ReadInt32(buffer, 4);
            for (int i = 0; i < count; i++) {
                int pid = Marshal.ReadIntPtr(buffer, 8 + i * IntPtr.Size).ToInt32();
                try {
                    using (var p = Process.GetProcessById(pid)) {
                        bool member;
                        if (!IsProcessInJob(p.Handle, job, out member) || !member || p.HasExited) continue;
                        int suspended = 0;
                        foreach (ProcessThread t in p.Threads) {
                            if (t.ThreadState == System.Diagnostics.ThreadState.Wait &&
                                t.WaitReason == ThreadWaitReason.Suspended) suspended++;
                        }
                        lines.Add(String.Format("{0} handles={1} threads={2} suspended={3} cpu_ms={4} started={5:O}",
                            p.ProcessName, p.HandleCount, p.Threads.Count, suspended, p.TotalProcessorTime.TotalMilliseconds, p.StartTime));
                    }
                } catch (ArgumentException) { lines.Add("member exited before sample"); }
                  catch (InvalidOperationException) { lines.Add("member exited during sample"); }
                  catch (Win32Exception e) { lines.Add("member observation failed: " + e.NativeErrorCode); }
            }
            return lines.ToArray();
        } finally { Marshal.FreeHGlobal(buffer); }
    }
    public void Dispose() {
        job.Dispose();
        if (Child != null) Child.Dispose();
    }
}
