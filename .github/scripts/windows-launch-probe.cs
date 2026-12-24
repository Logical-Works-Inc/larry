// The native half of windows-launch-probe.ps1 (larry#1068, ADR 0272): a test tool, shipped in nothing.
//
// The script loads this file with Add-Type, and also builds it as a small program with the C#
// compiler of the .NET Framework that Windows carries. That compiler reads C# 5, so nothing newer is
// used. The program is the launcher that gets killed, and the socket and pipe client inside the sandbox.
//
// Signatures and numbers: processmodel.h, WinBase.h and winnt.h of SDK 10.0.28000.3231. The request is
// a FlatBuffer; its field offsets are those of microsoft/mxc external/windows-sdk/
// ProcessSecurityEnvironment.fbs, version 1.1.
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
    // A native call that refused: its name and its error.
    public sealed class CallFailed : Exception
    {
        public CallFailed(string call, int code)
            : base(string.Format("{0} failed: 0x{1:X8} ({2})", call, code, Reason(code))) { }

        // An HRESULT that wraps a Win32 error reads as that error.
        static string Reason(int code)
        {
            return new Win32Exception(unchecked((uint)code) >> 16 == 0x8007 ? code & 0xFFFF : code).Message;
        }
    }

    // What a command may touch. The network has no setting here: it is always closed.
    public sealed class Policy
    {
        public string[] ReadWrite = new string[0];
        public string[] ReadOnly = new string[0];
        public string[] Deny = new string[0];
        public string[] Enumerate = new string[0];
    }

    // Policy to bytes and back. The reader shares no code with the writer and checks every bound.
    public static class Psec
    {
        // Every UI limit a job knows, which is what MXC sends for the request ADR 0272 measured.
        const ulong UiRestrictions = 0x3FF;

        static void Patch(List<byte> to, int at, long value)
        {
            byte[] bytes = BitConverter.GetBytes(checked((uint)value));
            for (int i = 0; i < 4; i++) { to[at + i] = bytes[i]; }
        }

        static void Align(List<byte> to, int size)
        {
            while (to.Count % size != 0) { to.Add(0); }
        }

        static void Shorts(List<byte> to, params int[] values)
        {
            foreach (int value in values) { to.AddRange(BitConverter.GetBytes(checked((ushort)value))); }
        }

        // Writes a vector of strings and points the offset at `slot` to it.
        static void Strings(List<byte> to, int slot, string[] values)
        {
            if (values.Length == 0) { return; }
            Align(to, 4);
            int start = to.Count;
            Patch(to, slot, start - slot);
            to.AddRange(BitConverter.GetBytes((uint)values.Length));
            to.AddRange(new byte[4 * values.Length]);
            for (int i = 0; i < values.Length; i++)
            {
                byte[] text = new UTF8Encoding(false, true).GetBytes(values[i]);
                Align(to, 4);
                int entry = start + 4 + 4 * i;
                Patch(to, entry, to.Count - entry);
                to.AddRange(BitConverter.GetBytes((uint)text.Length));
                to.AddRange(text);
                to.Add(0);
            }
        }

        public static byte[] Encode(Policy policy)
        {
            List<byte> to = new List<byte>(new byte[4]);
            to.AddRange(Encoding.ASCII.GetBytes("PSEC"));
            // The root's vtable: its size, the table's size, then where each field stands, 0 for absent.
            int fields = to.Count;
            Shorts(to, 22, 36, 4, 0, 0, 8, policy.ReadWrite.Length == 0 ? 0 : 16, policy.ReadOnly.Length == 0 ? 0 : 20,
                policy.Deny.Length == 0 ? 0 : 24, 28, policy.Enumerate.Length == 0 ? 0 : 32);
            Align(to, 8);
            int root = to.Count;
            Patch(to, 0, root);
            to.AddRange(BitConverter.GetBytes(root - fields));
            Shorts(to, 1, 1);
            to.AddRange(BitConverter.GetBytes(UiRestrictions));
            to.AddRange(new byte[20]);
            Strings(to, root + 16, policy.ReadWrite);
            Strings(to, root + 20, policy.ReadOnly);
            Strings(to, root + 24, policy.Deny);
            Strings(to, root + 32, policy.Enumerate);
            // The network: no proxy, no peer, no ingress, and an egress table that says nothing, so deny.
            Align(to, 4);
            fields = to.Count;
            Shorts(to, 8, 8, 0, 4);
            int network = to.Count;
            Patch(to, root + 28, network - (root + 28));
            to.AddRange(BitConverter.GetBytes(network - fields));
            to.AddRange(new byte[4]);
            fields = to.Count;
            Shorts(to, 4, 4);
            Patch(to, network + 4, to.Count - (network + 4));
            to.AddRange(BitConverter.GetBytes(to.Count - fields));
            return to.ToArray();
        }

        // Throws unless `bytes` say exactly `policy`, version 1.1, every UI limit and a closed network.
        public static void Verify(byte[] bytes, Policy policy)
        {
            Reader read = new Reader(bytes);
            if (Encoding.ASCII.GetString(bytes, 4, 4) != "PSEC") { throw new InvalidDataException("the identifier"); }
            int root = read.Follow(0);
            int version = read.Field(root, 4, 4, 2);
            if (version == 0 || read.U16(version) != 1 || read.U16(version + 2) != 1) { throw new InvalidDataException("the version"); }
            int ui = read.Field(root, 10, 8, 8);
            if (ui == 0 || read.U32(ui) != UiRestrictions || read.U32(ui + 4) != 0) { throw new InvalidDataException("the UI limits"); }
            if (read.Field(root, 6, 4, 4) != 0 || read.Field(root, 8, 1, 1) != 0 || read.Field(root, 22, 4, 4) != 0)
            {
                throw new InvalidDataException("a field nobody asked for");
            }
            Same("fs_read_write", policy.ReadWrite, read.Strings(read.Field(root, 12, 4, 4)));
            Same("fs_read_only", policy.ReadOnly, read.Strings(read.Field(root, 14, 4, 4)));
            Same("fs_deny", policy.Deny, read.Strings(read.Field(root, 16, 4, 4)));
            Same("fs_enumerate", policy.Enumerate, read.Strings(read.Field(root, 20, 4, 4)));
            int network = read.Follow(read.Field(root, 18, 4, 4));
            int egress = read.Follow(read.Field(network, 6, 4, 4));
            if (read.Field(network, 4, 4, 4) != 0 || read.Field(network, 8, 4, 4) != 0 || read.Field(network, 10, 4, 4) != 0 ||
                read.Field(egress, 4, 1, 1) != 0 || read.Field(egress, 6, 4, 4) != 0 || read.Field(egress, 8, 4, 4) != 0)
            {
                throw new InvalidDataException("the network is not closed");
            }
        }

        static void Same(string field, string[] wanted, string[] found)
        {
            if (string.Join("\n", wanted) != string.Join("\n", found) || wanted.Length != found.Length) { throw new InvalidDataException(field); }
        }

        // The reader refuses every shortened buffer; a check that cannot fail proves nothing.
        public static void SelfTest()
        {
            Policy policy = new Policy();
            policy.ReadWrite = new[] { "C:\\a", "C:\\\u00e9t\u00e9" };
            policy.Deny = new[] { "C:\\abc" };
            byte[] bytes = Encode(policy);
            Verify(bytes, policy);
            for (int length = 0; length < bytes.Length; length++)
            {
                byte[] cut = new byte[length];
                Array.Copy(bytes, cut, length);
                bool refused = false;
                try { Verify(cut, policy); }
                catch (InvalidDataException) { refused = true; }
                if (!refused) { throw new InvalidOperationException("the reader took a buffer cut at " + length); }
            }
        }

        sealed class Reader
        {
            readonly byte[] bytes;

            public Reader(byte[] bytes)
            {
                this.bytes = bytes;
                Need(0, 8, 4);
            }

            void Need(long at, long size, int align)
            {
                if (at < 0 || size < 0 || at + size > bytes.Length) { throw new InvalidDataException("out of bounds at " + at); }
                if (at % align != 0) { throw new InvalidDataException("not aligned at " + at); }
            }

            public ushort U16(long at) { Need(at, 2, 2); return BitConverter.ToUInt16(bytes, (int)at); }

            public uint U32(long at) { Need(at, 4, 4); return BitConverter.ToUInt32(bytes, (int)at); }

            public int Follow(int slot)
            {
                long at = (long)slot + U32(slot);
                if (at == slot) { throw new InvalidDataException("an empty offset at " + slot); }
                Need(at, 4, 4);
                return (int)at;
            }

            // Where a field stands, or 0 when the table does not hold it.
            public int Field(int table, int entry, int size, int align)
            {
                long fields = (long)table - (int)U32(table);
                int length = U16(fields);
                int inline = U16(fields + 2);
                Need(fields, length, 2);
                Need(table, inline, 4);
                if (length < 4 || length % 2 != 0) { throw new InvalidDataException("a vtable of " + length); }
                if (entry + 2 > length) { return 0; }
                int offset = U16(fields + entry);
                if (offset == 0) { return 0; }
                if (offset < 4 || offset + size > inline) { throw new InvalidDataException("a field outside its table"); }
                Need((long)table + offset, size, align);
                return table + offset;
            }

            public string[] Strings(int slot)
            {
                if (slot == 0) { return new string[0]; }
                int start = Follow(slot);
                uint count = U32(start);
                Need(start + 4L, 4L * count, 4);
                string[] found = new string[count];
                for (int i = 0; i < found.Length; i++)
                {
                    int text = Follow(start + 4 + 4 * i);
                    uint length = U32(text);
                    Need(text + 4L, length + 1L, 1);
                    if (bytes[text + 4 + length] != 0) { throw new InvalidDataException("a string with no end"); }
                    try { found[i] = new UTF8Encoding(false, true).GetString(bytes, text + 4, (int)length); }
                    catch (ArgumentException) { throw new InvalidDataException("a string that is not UTF-8"); }
                }
                return found;
            }
        }
    }

    // One process security environment.
    public sealed class Environment : IDisposable
    {
        const string Library = "processmodel.dll";
        delegate int CreateCall(IntPtr specification, uint size, uint flags, out IntPtr environment);
        delegate int VersionCall(uint major, out byte available, out uint minor);
        delegate int SupportCall(ref ulong flags);
        delegate void CloseCall(IntPtr environment);

        public IntPtr Handle;
        public double CreateMs;

        static IntPtr Export(string name)
        {
            // 0x800: System32 only.
            IntPtr module = Native.LoadLibraryExW(Library, IntPtr.Zero, 0x800);
            if (module == IntPtr.Zero) { throw new CallFailed("LoadLibraryExW(" + Library + ")", Marshal.GetLastWin32Error()); }
            IntPtr address = Native.GetProcAddress(module, name);
            if (address == IntPtr.Zero) { throw new CallFailed("GetProcAddress(" + name + ")", Marshal.GetLastWin32Error()); }
            return address;
        }

        static T Call<T>(string name) { return (T)(object)Marshal.GetDelegateForFunctionPointer(Export(name), typeof(T)); }

        public static bool Has(string name)
        {
            try { return Export(name) != IntPtr.Zero; }
            catch (CallFailed) { return false; }
        }

        // The minor version for major 1, or -1 when the system does not take it.
        public static int Minor()
        {
            byte available;
            uint minor;
            int result = Call<VersionCall>("IsProcessSecurityEnvironmentVersionSupported")(1, out available, out minor);
            if (result < 0) { throw new CallFailed("IsProcessSecurityEnvironmentVersionSupported", result); }
            return available == 0 ? -1 : (int)minor;
        }

        // The header's type is four bytes and MXC reads eight: an eight-byte slot is right for both.
        public static ulong Support()
        {
            ulong flags = 0;
            int result = Call<SupportCall>("QueryProcessSecurityEnvironmentSupport")(ref flags);
            if (result < 0) { throw new CallFailed("QueryProcessSecurityEnvironmentSupport", result); }
            return flags;
        }

        // With `endOnClose` Windows ends what runs inside when the last handle closes
        // (PROCESS_SECURITY_ENVIRONMENT_FLAG_TERMINATE_ON_CLOSE).
        public static Environment Create(Policy policy, bool endOnClose)
        {
            byte[] bytes = Psec.Encode(policy);
            Psec.Verify(bytes, policy);
            CreateCall create = Call<CreateCall>("CreateProcessSecurityEnvironment");
            Environment made = new Environment();
            IntPtr copy = Marshal.AllocHGlobal(bytes.Length);
            try
            {
                Marshal.Copy(bytes, 0, copy, bytes.Length);
                Stopwatch clock = Stopwatch.StartNew();
                int result = create(copy, (uint)bytes.Length, endOnClose ? 1u : 0u, out made.Handle);
                made.CreateMs = clock.Elapsed.TotalMilliseconds;
                if (result < 0) { made.Dispose(); throw new CallFailed("CreateProcessSecurityEnvironment", result); }
            }
            finally { Marshal.FreeHGlobal(copy); }
            if (made.Handle == IntPtr.Zero) { throw new CallFailed("CreateProcessSecurityEnvironment (no handle)", 0); }
            return made;
        }

        // Closes it and returns how long that took.
        public double Close()
        {
            Stopwatch clock = Stopwatch.StartNew();
            Dispose();
            return clock.Elapsed.TotalMilliseconds;
        }

        public void Dispose()
        {
            IntPtr handle = Handle;
            Handle = IntPtr.Zero;
            if (handle != IntPtr.Zero) { Call<CloseCall>("CloseProcessSecurityEnvironment")(handle); }
        }
    }

    // Which job the child gets, and how.
    public enum JobMode
    {
        None = 0,
        // Named in the creation call: PROC_THREAD_ATTRIBUTE_JOB_LIST.
        Listed = 1,
        // Assigned to the suspended child, checked, and only then resumed. Until the assignment the job
        // does not hold it.
        Assigned = 2,
    }

    public sealed class Spec
    {
        public string Exe;
        public string CommandLine;
        public string Directory;
        public string[] Variables = new string[0];
        public JobMode Job = JobMode.Listed;
        public Environment Environment;
        public bool Suspended;
        // Off only for the control that shows a stray handle getting through.
        public bool ListHandles = true;
        // Makes one more inheritable handle, left off the list, and looks for it in the child.
        public bool Stray;
        // Lets members leave the job, for the control of the break-away row.
        public bool AllowBreakaway;
        // Called with the process id as soon as the creation call returns, before any job assignment.
        public Action<uint> Created;

        // The launcher that gets killed reads its whole order from a file.
        public void Save(string path, Policy policy)
        {
            List<string> lines = new List<string>();
            lines.Add("exe=" + Exe);
            lines.Add("command=" + CommandLine);
            lines.Add("directory=" + Directory);
            foreach (string value in Variables) { lines.Add("variable=" + value); }
            foreach (string value in policy.ReadWrite) { lines.Add("readwrite=" + value); }
            foreach (string value in policy.ReadOnly) { lines.Add("readonly=" + value); }
            foreach (string value in policy.Deny) { lines.Add("deny=" + value); }
            foreach (string value in policy.Enumerate) { lines.Add("enumerate=" + value); }
            File.WriteAllLines(path, lines.ToArray());
        }

        public static Spec Load(string path, Policy policy)
        {
            Dictionary<string, List<string>> found = new Dictionary<string, List<string>>();
            foreach (string name in new[] { "exe", "command", "directory", "variable", "readwrite", "readonly", "deny", "enumerate" })
            {
                found[name] = new List<string>();
            }
            foreach (string line in File.ReadAllLines(path))
            {
                int split = line.IndexOf('=');
                found[line.Substring(0, split)].Add(line.Substring(split + 1));
            }
            policy.ReadWrite = found["readwrite"].ToArray();
            policy.ReadOnly = found["readonly"].ToArray();
            policy.Deny = found["deny"].ToArray();
            policy.Enumerate = found["enumerate"].ToArray();
            Spec spec = new Spec();
            spec.Exe = found["exe"][0];
            spec.CommandLine = found["command"][0];
            spec.Directory = found["directory"][0];
            spec.Variables = found["variable"].ToArray();
            return spec;
        }
    }
}
