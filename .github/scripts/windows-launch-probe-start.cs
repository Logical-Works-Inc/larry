// The other native half of windows-launch-probe.ps1: starting a child, and the test program's own
// commands. See windows-launch-probe.cs, which it is always compiled with, for the rules of both.
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Win32.SafeHandles;

namespace LarryProbe
{
    static class Native
    {
        [StructLayout(LayoutKind.Sequential)]
        public struct StartupInfoEx
        {
            public int Size;
            public IntPtr Reserved, Desktop, Title;
            public int X, Y, XSize, YSize, XCountChars, YCountChars, FillAttribute, Flags;
            public short ShowWindow, Reserved2Size;
            public IntPtr Reserved2, StdInput, StdOutput, StdError;
            public IntPtr AttributeList;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct ProcessInformation
        {
            public IntPtr Process, Thread;
            public uint ProcessId, ThreadId;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct SecurityAttributes
        {
            public int Size;
            public IntPtr Descriptor;
            public int Inherit;
        }

        // JOBOBJECT_EXTENDED_LIMIT_INFORMATION; the six I/O counters are unused.
        [StructLayout(LayoutKind.Sequential)]
        public struct JobLimits
        {
            public long ProcessTime, JobTime;
            public uint LimitFlags;
            public UIntPtr MinimumWorkingSet, MaximumWorkingSet;
            public uint ActiveProcesses;
            public UIntPtr Affinity;
            public uint PriorityClass, SchedulingClass;
            public ulong Io1, Io2, Io3, Io4, Io5, Io6;
            public UIntPtr ProcessMemory, JobMemory, PeakProcessMemory, PeakJobMemory;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct JobAccounting
        {
            public long UserTime, KernelTime, PeriodUserTime, PeriodKernelTime;
            public uint PageFaults, TotalProcesses, ActiveProcesses, TerminatedProcesses;
        }

        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode, ExactSpelling = true)]
        public static extern IntPtr LoadLibraryExW(string name, IntPtr reserved, uint flags);
        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Ansi, ExactSpelling = true)]
        public static extern IntPtr GetProcAddress(IntPtr module, string name);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool InitializeProcThreadAttributeList(IntPtr list, int count, uint flags, ref IntPtr size);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool UpdateProcThreadAttribute(IntPtr list, uint flags, IntPtr attribute, IntPtr value, IntPtr size, IntPtr previous, IntPtr returned);
        [DllImport("kernel32.dll", ExactSpelling = true)]
        public static extern void DeleteProcThreadAttributeList(IntPtr list);
        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode, ExactSpelling = true)]
        public static extern bool CreateProcessW(string exe, StringBuilder commandLine, IntPtr processSecurity, IntPtr threadSecurity,
            bool inherit, uint flags, IntPtr environment, string directory, ref StartupInfoEx startup, out ProcessInformation process);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern uint ResumeThread(IntPtr thread);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool GetExitCodeProcess(IntPtr process, out uint code);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool TerminateProcess(IntPtr process, uint code);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern IntPtr OpenProcess(uint access, bool inherit, uint id);
        [DllImport("kernel32.dll", ExactSpelling = true)]
        public static extern IntPtr GetCurrentProcess();
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool CloseHandle(IntPtr handle);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool CreatePipe(out IntPtr read, out IntPtr write, IntPtr security, uint size);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool SetHandleInformation(IntPtr handle, uint mask, uint flags);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool DuplicateHandle(IntPtr fromProcess, IntPtr handle, IntPtr toProcess, out IntPtr made, uint access, bool inherit, uint options);
        [DllImport("kernelbase.dll", ExactSpelling = true)]
        public static extern bool CompareObjectHandles(IntPtr one, IntPtr other);
        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode, ExactSpelling = true)]
        public static extern IntPtr CreateEventW(ref SecurityAttributes security, bool manual, bool initial, string name);
        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode, ExactSpelling = true)]
        public static extern IntPtr CreateJobObjectW(IntPtr security, string name);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool SetInformationJobObject(IntPtr job, int kind, ref JobLimits limits, int size);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool QueryInformationJobObject(IntPtr job, int kind, out JobAccounting accounting, int size, IntPtr returned);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool TerminateJobObject(IntPtr job, uint code);
        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool IsProcessInJob(IntPtr process, IntPtr job, out bool member);
        [DllImport("advapi32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
        [DllImport("advapi32.dll", SetLastError = true, ExactSpelling = true)]
        public static extern bool GetTokenInformation(IntPtr token, int kind, IntPtr buffer, int size, out int needed);
        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode, ExactSpelling = true)]
        public static extern IntPtr CreateFileW(string name, uint access, uint share, IntPtr security, uint disposition, uint flags, IntPtr template);

        public static void Check(bool good, string call)
        {
            if (!good) { throw new CallFailed(call, Marshal.GetLastWin32Error()); }
        }
    }

    // An attribute list. It owns the memory each attribute points at until the process is created.
    sealed class Attributes : IDisposable
    {
        public IntPtr List;
        readonly List<IntPtr> memory = new List<IntPtr>();

        public Attributes(int count)
        {
            IntPtr size = IntPtr.Zero;
            Native.InitializeProcThreadAttributeList(IntPtr.Zero, count, 0, ref size);
            IntPtr room = Marshal.AllocHGlobal(size);
            memory.Add(room);
            Native.Check(Native.InitializeProcThreadAttributeList(room, count, 0, ref size), "InitializeProcThreadAttributeList");
            List = room;
        }

        public void Add(string name, int attribute, params IntPtr[] handles)
        {
            int size = IntPtr.Size * handles.Length;
            IntPtr value = Marshal.AllocHGlobal(size);
            memory.Add(value);
            Marshal.Copy(handles, 0, value, handles.Length);
            Native.Check(Native.UpdateProcThreadAttribute(List, 0, new IntPtr(attribute), value, new IntPtr(size), IntPtr.Zero, IntPtr.Zero),
                "UpdateProcThreadAttribute(" + name + ")");
        }

        public void Dispose()
        {
            if (List != IntPtr.Zero) { Native.DeleteProcThreadAttributeList(List); }
            List = IntPtr.Zero;
            foreach (IntPtr block in memory) { Marshal.FreeHGlobal(block); }
            memory.Clear();
        }
    }

    // A started child and what was seen of it. When suspended, everything here was read before its
    // first instruction.
    public sealed class Child : IDisposable
    {
        // The AppContainer of every confined child, so that what they leave behind can be told apart.
        public static readonly HashSet<string> Containers = new HashSet<string>();

        public uint Id;
        public bool InJob;
        // Whether any job at all holds it, asked before it is assigned to ours.
        public bool InSomeJob;
        // TokenIsAppContainer: 1, 0, or -1 when the query failed.
        public int AppContainer = -1;
        public string Token = "";
        // Whether the unlisted handle is in the child: 1, 0, or -1 when nobody asked.
        public int StrayFound = -1;
        public double StartMs;
        public double TotalMs;
        public string Exit = "";
        public string Out = "";
        public string Err = "";
        public uint JobTotal;
        // Why there is no child at all; empty when there was one.
        public string Refused = "";

        Stopwatch clock;
        IntPtr process, thread, job;
        Task<string> output, error;
        readonly List<IntPtr> open = new List<IntPtr>();

        public static IntPtr NewJob(bool allowBreakaway)
        {
            IntPtr made = Native.CreateJobObjectW(IntPtr.Zero, null);
            Native.Check(made != IntPtr.Zero, "CreateJobObjectW");
            Native.JobLimits limits = new Native.JobLimits();
            // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_BREAKAWAY_OK
            limits.LimitFlags = 0x2000u | (allowBreakaway ? 0x800u : 0u);
            Native.Check(Native.SetInformationJobObject(made, 9, ref limits, Marshal.SizeOf(typeof(Native.JobLimits))), "SetInformationJobObject");
            return made;
        }

        // A pipe whose child end can be inherited. Neither end is before that.
        void Pipe(bool childReads, out IntPtr mine, out IntPtr theirs)
        {
            IntPtr read, write;
            Native.Check(Native.CreatePipe(out read, out write, IntPtr.Zero, 0), "CreatePipe");
            mine = childReads ? write : read;
            theirs = childReads ? read : write;
            open.Add(theirs);
            Native.Check(Native.SetHandleInformation(theirs, 1, 1), "SetHandleInformation");
        }

        static Task<string> Drain(IntPtr read)
        {
            SafeFileHandle handle = new SafeFileHandle(read, true);
            return Task.Factory.StartNew(delegate()
            {
                using (StreamReader reader = new StreamReader(new FileStream(handle, FileAccess.Read, 4096, false))) { return reader.ReadToEnd(); }
            }, TaskCreationOptions.LongRunning);
        }

        // Starts the child. Throws CallFailed when Windows refuses; no process is left then.
        public static Child Start(Spec spec)
        {
            Child child = new Child();
            try { child.Create(spec); }
            catch { child.Dispose(); throw; }
            return child;
        }

        void Create(Spec spec)
        {
            IntPtr input, outRead, errRead, childIn, childOut, childErr;
            Pipe(true, out input, out childIn);
            Native.CloseHandle(input);
            Pipe(false, out outRead, out childOut);
            output = Drain(outRead);
            Pipe(false, out errRead, out childErr);
            error = Drain(errRead);
            IntPtr stray = IntPtr.Zero;
            if (spec.Stray)
            {
                Native.SecurityAttributes inherit = new Native.SecurityAttributes();
                inherit.Size = Marshal.SizeOf(typeof(Native.SecurityAttributes));
                inherit.Inherit = 1;
                stray = Native.CreateEventW(ref inherit, true, false, null);
                Native.Check(stray != IntPtr.Zero, "CreateEventW");
                open.Add(stray);
            }
            if (spec.Job != JobMode.None) { job = NewJob(spec.AllowBreakaway); }
            using (Attributes attributes = new Attributes(3))
            {
                if (spec.ListHandles) { attributes.Add("HANDLE_LIST", 0x20002, childIn, childOut, childErr); }
                if (spec.Job == JobMode.Listed) { attributes.Add("JOB_LIST", 0x2000D, job); }
                if (spec.Environment != null) { attributes.Add("SECURITY_ENVIRONMENT", 0x20023, spec.Environment.Handle); }
                Launch(spec, attributes, childIn, childOut, childErr);
            }
            if (spec.Created != null) { spec.Created(Id); }
            Native.Check(Native.IsProcessInJob(process, IntPtr.Zero, out InSomeJob), "IsProcessInJob");
            if (spec.Job == JobMode.Assigned) { Native.Check(Native.AssignProcessToJobObject(job, process), "AssignProcessToJobObject"); }
            Look(stray);
            CloseOpen();
            if (spec.Job == JobMode.Assigned && !spec.Suspended) { Resume(); }
        }

        void Launch(Spec spec, Attributes attributes, IntPtr childIn, IntPtr childOut, IntPtr childErr)
        {
            Native.StartupInfoEx startup = new Native.StartupInfoEx();
            startup.Size = Marshal.SizeOf(typeof(Native.StartupInfoEx));
            startup.Flags = 0x100; // STARTF_USESTDHANDLES
            startup.StdInput = childIn;
            startup.StdOutput = childOut;
            startup.StdError = childErr;
            startup.AttributeList = attributes.List;
            string[] sorted = (string[])spec.Variables.Clone();
            Array.Sort(sorted, StringComparer.OrdinalIgnoreCase);
            IntPtr block = Marshal.StringToHGlobalUni(string.Join("\0", sorted) + "\0");
            // EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW, and CREATE_SUSPENDED
            uint flags = 0x80000u | 0x400u | 0x8000000u | (spec.Suspended || spec.Job == JobMode.Assigned ? 4u : 0u);
            try
            {
                Native.ProcessInformation made;
                StringBuilder line = new StringBuilder(spec.CommandLine, spec.CommandLine.Length + 1);
                clock = Stopwatch.StartNew();
                bool good = Native.CreateProcessW(spec.Exe, line, IntPtr.Zero, IntPtr.Zero, true, flags, block, spec.Directory, ref startup, out made);
                int code = Marshal.GetLastWin32Error();
                StartMs = clock.Elapsed.TotalMilliseconds;
                if (!good) { throw new CallFailed("CreateProcessW", code); }
                process = made.Process;
                thread = made.Thread;
                Id = made.ProcessId;
            }
            finally { Marshal.FreeHGlobal(block); }
        }

        // Asks the system, not the child, what the child is.
        void Look(IntPtr stray)
        {
            if (job != IntPtr.Zero) { Native.Check(Native.IsProcessInJob(process, job, out InJob), "IsProcessInJob"); }
            IntPtr token;
            Native.Check(Native.OpenProcessToken(process, 8, out token), "OpenProcessToken"); // TOKEN_QUERY
            try
            {
                AppContainer = Number(token, 29);
                string container = Sid(token, 31);
                if (container.StartsWith("S-1-15-2-", StringComparison.Ordinal)) { lock (Containers) { Containers.Add(container); } }
                Token = string.Format("TokenIsAppContainer {0}, TokenIsLessPrivilegedAppContainer {1}, TokenIsSandboxed {2}, TokenAppContainerSid {3}, integrity {4}",
                    AppContainer, Number(token, 46), Number(token, 47), container, Sid(token, 25));
            }
            finally { Native.CloseHandle(token); }
            if (stray == IntPtr.Zero) { return; }
            StrayFound = 0;
            IntPtr copy;
            if (Native.DuplicateHandle(process, stray, Native.GetCurrentProcess(), out copy, 0, false, 2))
            {
                if (Native.CompareObjectHandles(stray, copy)) { StrayFound = 1; }
                Native.CloseHandle(copy);
            }
        }

        static int Number(IntPtr token, int kind)
        {
            IntPtr value = Marshal.AllocHGlobal(4);
            int needed;
            try { return Native.GetTokenInformation(token, kind, value, 4, out needed) ? Marshal.ReadInt32(value) : -1; }
            finally { Marshal.FreeHGlobal(value); }
        }

        // Both classes asked for start with a pointer to a SID.
        static string Sid(IntPtr token, int kind)
        {
            int needed;
            Native.GetTokenInformation(token, kind, IntPtr.Zero, 0, out needed);
            if (needed < IntPtr.Size) { return "none"; }
            IntPtr buffer = Marshal.AllocHGlobal(needed);
            try
            {
                if (!Native.GetTokenInformation(token, kind, buffer, needed, out needed)) { return "none"; }
                IntPtr sid = Marshal.ReadIntPtr(buffer);
                return sid == IntPtr.Zero ? "none" : new SecurityIdentifier(sid).Value;
            }
            finally { Marshal.FreeHGlobal(buffer); }
        }

        // Whether a job holds another process: 1, 0, or -1 when it cannot be opened.
        static int Member(IntPtr job, IntPtr process)
        {
            bool member;
            if (process == IntPtr.Zero || !Native.IsProcessInJob(process, job, out member)) { return -1; }
            return member ? 1 : 0;
        }

        // Whether this child's job holds a process given by its id.
        public int Holds(uint id)
        {
            // PROCESS_QUERY_INFORMATION, or PROCESS_QUERY_LIMITED_INFORMATION where only that is given
            IntPtr other = Native.OpenProcess(0x400, false, id);
            if (other == IntPtr.Zero) { other = Native.OpenProcess(0x1000, false, id); }
            try { return Member(job, other); }
            finally { if (other != IntPtr.Zero) { Native.CloseHandle(other); } }
        }

        public int HeldBy(IntPtr otherJob) { return Member(otherJob, process); }

        public void Resume()
        {
            Native.Check(Native.ResumeThread(thread) != uint.MaxValue, "ResumeThread");
        }

        // Whether it is still there, for a suspended child that must not have run.
        public bool Alive() { return Native.WaitForSingleObject(process, 0) == 258; }

        // Waits for the child, ends what is left of its job and takes its output.
        public Child Finish(int milliseconds)
        {
            bool late = Native.WaitForSingleObject(process, (uint)milliseconds) != 0;
            TotalMs = clock.Elapsed.TotalMilliseconds;
            uint code;
            Native.Check(Native.GetExitCodeProcess(process, out code), "GetExitCodeProcess");
            Exit = late ? "timeout" : unchecked((int)code).ToString();
            Native.JobAccounting accounting;
            if (job != IntPtr.Zero && Native.QueryInformationJobObject(job, 1, out accounting, Marshal.SizeOf(typeof(Native.JobAccounting)), IntPtr.Zero))
            {
                JobTotal = accounting.TotalProcesses;
            }
            End();
            bool drained = Task.WaitAll(new Task[] { output, error }, 5000);
            Out = output.IsCompleted ? output.Result : "";
            Err = drained ? error.Result : "the output pipes stayed open";
            Dispose();
            return this;
        }

        public static Child Run(Spec spec, int milliseconds)
        {
            using (Child child = Start(spec))
            {
                if (spec.Suspended) { child.Resume(); }
                return child.Finish(milliseconds);
            }
        }

        // The same, but a refusal by Windows is an answer in Refused, not an exception.
        public static Child Try(Spec spec, int milliseconds)
        {
            try { return Run(spec, milliseconds); }
            catch (CallFailed error) { return Refusal(error.Message); }
        }

        public static Child Refusal(string why)
        {
            Child none = new Child();
            none.Refused = why;
            return none;
        }

        void End()
        {
            if (job != IntPtr.Zero) { Native.TerminateJobObject(job, 1); }
            if (process == IntPtr.Zero) { return; }
            Native.TerminateProcess(process, 1);
            Native.WaitForSingleObject(process, 5000);
        }

        void CloseOpen()
        {
            foreach (IntPtr handle in open) { Native.CloseHandle(handle); }
            open.Clear();
        }

        public void Dispose()
        {
            End();
            CloseOpen();
            foreach (IntPtr handle in new[] { process, thread, job }) { if (handle != IntPtr.Zero) { Native.CloseHandle(handle); } }
            process = thread = job = IntPtr.Zero;
        }
    }

    // One launcher that dies: by its own hand at a chosen point, or killed from outside.
    public sealed class Race
    {
        // The creation call returned and the launcher still lived to say so.
        public bool Made;
        // The launcher's line about its child after every check, or "" when it died before.
        public string Checked = "";
        public string Error = "";
        // From "ready", just before the creation call, to its return.
        public double MadeMs;

        // `after` is how long after "ready" to kill it, in milliseconds; below 0 it ends itself.
        public static Race Run(string exe, string arguments, double after)
        {
            Race race = new Race();
            ProcessStartInfo info = new ProcessStartInfo(exe, arguments);
            info.UseShellExecute = false;
            info.CreateNoWindow = true;
            info.RedirectStandardOutput = true;
            info.RedirectStandardError = true;
            using (Process launcher = Process.Start(info))
            {
                Task<string> error = launcher.StandardError.ReadToEndAsync();
                Task<string> first = launcher.StandardOutput.ReadLineAsync();
                bool ready = first.Wait(20000) && first.Result == "ready";
                Stopwatch clock = Stopwatch.StartNew();
                if (ready && after >= 0)
                {
                    while (clock.Elapsed.TotalMilliseconds < after) { Thread.SpinWait(50); }
                    try { launcher.Kill(); }
                    catch (InvalidOperationException) { }
                    catch (Win32Exception) { }
                }
                Task<string> rest = first.IsCompleted ? launcher.StandardOutput.ReadToEndAsync() : null;
                if (rest != null && rest.Wait(20000)) { race.Read(rest.Result); }
                if (!launcher.WaitForExit(20000)) { launcher.Kill(); race.Error = "the launcher did not end; "; }
                if (!ready) { race.Error += "the launcher was not ready; "; }
                if (error.Wait(5000)) { race.Error += error.Result.Trim(); }
            }
            return race;
        }

        void Read(string said)
        {
            foreach (string line in said.Split('\n'))
            {
                if (line.StartsWith("made ", StringComparison.Ordinal))
                {
                    Made = true;
                    MadeMs = double.Parse(line.Trim().Substring(5)) / 1000;
                }
                if (line.StartsWith("checked ", StringComparison.Ordinal)) { Checked = line.Trim(); }
            }
        }
    }

    // The program: `hold` is the launcher that dies; the others run inside the sandbox and outside it.
    public static class Program
    {
        static void Say(string line)
        {
            byte[] bytes = Encoding.ASCII.GetBytes(line + "\n");
            using (Stream output = Console.OpenStandardOutput()) { output.Write(bytes, 0, bytes.Length); output.Flush(); }
        }

        public static int Main(string[] arguments)
        {
            try
            {
                switch (arguments[0])
                {
                    case "hold": return Hold(arguments[1], arguments[2], arguments[3]);
                    // Waits with a name on its command line, to be found and counted.
                    case "sleep": Thread.Sleep(120000); return 0;
                    case "breakaway": Say("break-ran " + Break(arguments[1])); return 0;
                    case "dial": Say("net-ran " + Dial(arguments[1], arguments[2], int.Parse(arguments[3]))); return 0;
                    case "resolve": Say("net-ran " + Resolve(arguments[1])); return 0;
                    case "pipe": Say("pipe-ran " + Pipe(arguments[1])); return 0;
                    case "about": Say(string.Format("{0} bits, .NET {1}, {2}", 8 * IntPtr.Size, System.Environment.Version,
                        System.Environment.GetEnvironmentVariable("PROCESSOR_ARCHITECTURE"))); return 0;
                    default: return 2;
                }
            }
            catch (Exception error)
            {
                Console.Error.WriteLine(error.GetType().Name + ": " + error.Message);
                return 1;
            }
        }

        static void Die() { Native.TerminateProcess(Native.GetCurrentProcess(), 9); }

        // Starts a child, tied to this process in the way `tie` names, and dies.
        //   plain: no environment. env: confined and tied by nothing. flag: the environment ends its
        //   processes when its handle closes. assign: suspended, assigned to a job, checked, resumed.
        //   both: flag and assign. guard: this process enters a job first, and nothing is done to the child.
        // It ends itself right after the creation call returned ("created") or once the child, still
        // suspended, passed every check ("checked"); with "wait" it goes on until it is killed.
        static int Hold(string file, string tie, string moment)
        {
            Policy policy = new Policy();
            Spec spec = Spec.Load(file, policy);
            spec.Suspended = moment == "checked";
            spec.Job = tie == "assign" || tie == "both" ? JobMode.Assigned : JobMode.None;
            IntPtr guard = IntPtr.Zero;
            if (tie == "guard")
            {
                guard = Child.NewJob(false);
                Native.Check(Native.AssignProcessToJobObject(guard, Native.GetCurrentProcess()), "AssignProcessToJobObject(self)");
            }
            if (tie != "plain") { spec.Environment = Environment.Create(policy, tie == "flag" || tie == "both"); }
            Stopwatch clock = new Stopwatch();
            spec.Created = delegate
            {
                Say("made " + (long)(clock.Elapsed.TotalMilliseconds * 1000));
                if (moment == "created") { Die(); }
            };
            Say("ready");
            clock.Start();
            Child child = Child.Start(spec);
            bool held = guard == IntPtr.Zero ? child.InJob : child.HeldBy(guard) == 1;
            Say(string.Format("checked job={0} appcontainer={1}", held ? 1 : 0, child.AppContainer));
            if (moment == "checked") { Die(); }
            Thread.Sleep(30000);
            GC.KeepAlive(child);
            GC.KeepAlive(spec);
            return 3;
        }

        // Starts a process that asks to leave the job, and leaves it running.
        static string Break(string name)
        {
            Native.StartupInfoEx startup = new Native.StartupInfoEx();
            startup.Size = Marshal.SizeOf(typeof(Native.StartupInfoEx)) - IntPtr.Size;
            // STARTF_USESTDHANDLES with none given: the new process must not keep this one's output open.
            startup.Flags = 0x100;
            Native.ProcessInformation made;
            string self = Process.GetCurrentProcess().MainModule.FileName;
            // CREATE_BREAKAWAY_FROM_JOB | CREATE_NO_WINDOW
            if (!Native.CreateProcessW(self, new StringBuilder("\"" + self + "\" sleep " + name), IntPtr.Zero, IntPtr.Zero, false,
                0x01000000u | 0x08000000u, IntPtr.Zero, null, ref startup, out made))
            {
                return "refused: error " + Marshal.GetLastWin32Error();
            }
            Native.CloseHandle(made.Process);
            Native.CloseHandle(made.Thread);
            return "started a process";
        }

        static string Dial(string kind, string address, int port)
        {
            IPAddress to = IPAddress.Parse(address);
            bool tcp = kind == "tcp";
            try
            {
                using (Socket socket = new Socket(to.AddressFamily, tcp ? SocketType.Stream : SocketType.Dgram, tcp ? ProtocolType.Tcp : ProtocolType.Udp))
                {
                    if (tcp)
                    {
                        IAsyncResult waiting = socket.BeginConnect(new IPEndPoint(to, port), null, null);
                        if (!waiting.AsyncWaitHandle.WaitOne(5000)) { return "tcp timeout"; }
                        socket.EndConnect(waiting);
                        return "tcp connected";
                    }
                    socket.Connect(new IPEndPoint(to, port));
                    // A DNS question for example.com, which a resolver answers and a listener just counts.
                    byte[] question = { 0x4C, 0x59, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 7, 101, 120, 97, 109, 112, 108, 101, 3, 99, 111, 109, 0, 0, 1, 0, 1 };
                    socket.Send(question);
                    socket.ReceiveTimeout = 2000;
                    byte[] answer = new byte[1500];
                    try { return "udp send accepted, reply of " + socket.Receive(answer) + " bytes"; }
                    catch (SocketException error) { return "udp send accepted, no answer: error " + error.ErrorCode; }
                }
            }
            catch (SocketException error) { return kind + " refused: error " + error.ErrorCode; }
        }

        static string Resolve(string name)
        {
            try { return "resolved to " + Dns.GetHostAddresses(name).Length + " addresses"; }
            catch (SocketException error) { return "unresolved: error " + error.ErrorCode; }
        }

        static string Pipe(string name)
        {
            // GENERIC_READ | GENERIC_WRITE, OPEN_EXISTING
            IntPtr pipe = Native.CreateFileW("\\\\.\\pipe\\" + name, 0xC0000000, 0, IntPtr.Zero, 3, 0, IntPtr.Zero);
            int code = Marshal.GetLastWin32Error();
            if (pipe == new IntPtr(-1)) { return "refused: error " + code; }
            Native.CloseHandle(pipe);
            return "opened";
        }
    }
}
