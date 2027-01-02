using System.Diagnostics;
using System.Net;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Text;

namespace Bench;

/// What a server has used so far: processor time in seconds and memory in bytes. Of a server on a machine
/// of its own also how long all processors there have worked, the packets its system threw away because
/// the server did not read them in time, and what the machine says about having to slow down.
public sealed record Usage(double Processor, long Memory, double? Busy = null, long? Dropped = null, string? Throttled = null);

/// The server that is measured, in a folder of its own and as if started for the first time.
public interface IServer : IDisposable
{
    const string Password = "bench-password";
    string Host { get; }
    int Port { get; }
    double StartSeconds { get; }
    Usage Look(bool last = false);

    /// As shipped, except for what would reach beyond the machine or depend on its graphics card. All
    /// players come from one address, so what is limited for each address must not be.
    static IEnumerable<(string Name, string Value)> Settings(IEnumerable<(string Name, string Value)> more) => new[]
    {
        ("SetPort", "{port}"), ("Password", Password), ("HealthCheckPort", "{health}"), ("PortMapping", "false"), ("EnableConsole", "false"), ("EnableComputeOffload", "false"),
        ("MaxPendingLoginsPerAddress", "0"), ("BASIS_AUTOTUNE", "0"), ("BASIS_CONTROL_SOCKET", "{temp}/bench-{port}.sock"), ("VideoClipCacheDirectory", "{directory}/clips"),
        ("BasisFirstAdmin", "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK"),
    }.Concat(more);

    /// config/transports/litenetlib.xml. What is missing gets its default.
    const string Transport = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<LNLTransportConfig>\n  <ConnectAttemptsPerAddressPerSecond>0</ConnectAttemptsPerAddressPerSecond>\n</LNLTransportConfig>\n";
}

/// A server on this machine.
public sealed class Server : IServer
{
    public string Host => "127.0.0.1";
    public int Port { get; } = FreePort();
    public double StartSeconds { get; }
    private readonly Process _process;
    private readonly StringBuilder _log = new();
    private readonly string _directory;

    /// `program`: the official BasisNetworkConsole.dll, or an executable of this server.
    public Server(string program, string directory, int[] cpus, IEnumerable<(string Name, string Value)> settings)
    {
        _directory = directory;
        if (Directory.Exists(directory)) Directory.Delete(directory, true);
        bool official = program.EndsWith(".dll");
        if (official) Copy(Path.GetDirectoryName(program)!, directory);
        else
        {
            Directory.CreateDirectory(directory);
            File.Copy(program, Path.Combine(directory, Path.GetFileName(program)));
        }
        List<string> command = [Path.Combine(directory, Path.GetFileName(program))];
        if (official) command.Insert(0, "dotnet");
        if (OperatingSystem.IsLinux() && cpus.Length > 0) command.InsertRange(0, ["taskset", "-c", string.Join(',', cpus)]);
        var start = new ProcessStartInfo(command[0], command.Skip(1)) { RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true, WorkingDirectory = directory };
        string health = $"{FreePort()}";
        foreach (var (name, value) in IServer.Settings(settings))
            start.Environment[name] = value.Replace("{port}", $"{Port}").Replace("{health}", health).Replace("{directory}", directory).Replace("{temp}", Path.GetTempPath().TrimEnd('/', '\\'));
        Directory.CreateDirectory(Path.Combine(directory, "config", "transports"));
        File.WriteAllText(Path.Combine(directory, "config", "transports", "litenetlib.xml"), IServer.Transport);

        var clock = Stopwatch.StartNew();
        // A process gets the processors of the one that starts it.
        using (var own = Process.GetCurrentProcess())
        {
            var mask = OperatingSystem.IsWindows() ? own.ProcessorAffinity : 0;
            if (OperatingSystem.IsWindows() && cpus.Length > 0) own.ProcessorAffinity = Mask(cpus);
            _process = Process.Start(start)!;
            if (OperatingSystem.IsWindows()) own.ProcessorAffinity = mask;
        }
        _process.OutputDataReceived += (_, e) => Log(e.Data);
        _process.ErrorDataReceived += (_, e) => Log(e.Data);
        _process.BeginOutputReadLine();
        _process.BeginErrorReadLine();
        while (!LogText.Contains("Server Worker Threads Booted"))
        {
            if (_process.HasExited || clock.Elapsed.TotalSeconds > 60)
            {
                Dispose();
                throw new InvalidOperationException($"the server did not start:\n{LogText}");
            }
            Thread.Sleep(5);
        }
        StartSeconds = clock.Elapsed.TotalSeconds;
    }

    public static nint Mask(int[] cpus) => (nint)cpus.Aggregate(0L, (mask, cpu) => mask | 1L << cpu);

    public string LogText { get { lock (_log) return _log.ToString(); } }

    private void Log(string? line)
    {
        lock (_log) _log.AppendLine(line);
    }

    public Usage Look(bool last = false)
    {
        if (_process.HasExited) throw new InvalidOperationException($"the server stopped with exit code {_process.ExitCode}:\n{LogText}");
        _process.Refresh();
        return new Usage(Machine.ProcessorTime(_process), _process.WorkingSet64);
    }

    /// Below the ports the system hands out by itself.
    private static int FreePort()
    {
        for (int port = Random.Shared.Next(20_000, 30_000); ; port++)
        {
            try
            {
                using var udp = new UdpClient(new IPEndPoint(IPAddress.Any, port));
                using var tcp = new TcpListener(IPAddress.Any, port);
                tcp.Start();
                return port;
            }
            catch (SocketException) when (port < 32_000)
            {
            }
        }
    }

    private static void Copy(string from, string to)
    {
        Directory.CreateDirectory(to);
        foreach (var file in Directory.GetFiles(from)) File.Copy(file, Path.Combine(to, Path.GetFileName(file)));
        if (Directory.Exists(Path.Combine(from, "runtimes"))) CopyAll(Path.Combine(from, "runtimes"), Path.Combine(to, "runtimes"));
    }

    private static void CopyAll(string from, string to)
    {
        Directory.CreateDirectory(to);
        foreach (var file in Directory.GetFiles(from)) File.Copy(file, Path.Combine(to, Path.GetFileName(file)));
        foreach (var folder in Directory.GetDirectories(from)) CopyAll(folder, Path.Combine(to, Path.GetFileName(folder)));
    }

    public void Dispose()
    {
        if (!_process.HasExited) _process.Kill(true);
        _process.WaitForExit();
        File.WriteAllText(Path.Combine(_directory, "server.log"), LogText);
        _process.Dispose();
    }
}

/// How busy the whole machine is, to notice when something else disturbs a measurement.
public static class Machine
{
    /// Seconds all processors together have worked; nothing where this is not known.
    public static double? Busy()
    {
        if (OperatingSystem.IsWindows()) return GetSystemTimes(out long idle, out long kernel, out long user) ? (kernel + user - idle) / 1e7 : null;
        if (!OperatingSystem.IsLinux()) return null;
        // user nice system idle iowait irq softirq steal, in hundredths of a second
        var times = File.ReadLines("/proc/stat").First().Split(' ', StringSplitOptions.RemoveEmptyEntries).Skip(1).Select(double.Parse).ToArray();
        return (times[0] + times[1] + times[2] + times[5] + times[6] + times[7]) / 100;
    }

    [DllImport("kernel32")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetSystemTimes(out long idle, out long kernel, out long user);

    /// Seconds a process has worked. Windows only looks now and then who is at work, and so misses most
    /// of a server that does a little every few milliseconds. Its count of cycles misses nothing.
    public static double ProcessorTime(Process process)
    {
        if (!OperatingSystem.IsWindows()) return process.TotalProcessorTime.TotalSeconds;
        if (!QueryProcessCycleTime(process.Handle, out ulong cycles)) throw new InvalidOperationException("no count of cycles");
        return cycles / CyclesPerSecond.Value;
    }

    /// Cycles are counted at a constant rate, which is measured on a thread that never rests.
    private static readonly Lazy<double> CyclesPerSecond = new(() => Enumerable.Range(0, 7).Select(_ =>
    {
        QueryThreadCycleTime(GetCurrentThread(), out ulong before);
        long start = Stopwatch.GetTimestamp();
        while (Stopwatch.GetElapsedTime(start).TotalMilliseconds < 50) { }
        QueryThreadCycleTime(GetCurrentThread(), out ulong after);
        return (after - before) / Stopwatch.GetElapsedTime(start).TotalSeconds;
    }).Max());

    /// A thread that works a tenth of the time must be found to do so.
    public static void Check()
    {
        using var own = Process.GetCurrentProcess();
        ProcessorTime(own);
        double before = ProcessorTime(own), worked = 0;
        for (int i = 0; i < 300; i++)
        {
            long start = Stopwatch.GetTimestamp();
            while (Stopwatch.GetElapsedTime(start).TotalMilliseconds < 0.5) { }
            worked += Stopwatch.GetElapsedTime(start).TotalSeconds;
            Thread.Sleep(5);
        }
        own.Refresh();
        double found = ProcessorTime(own) - before;
        Console.WriteLine($"processor time: {found:0.000} s found, {worked:0.000} s worked");
        if (Math.Abs(found / worked - 1) > 0.25) throw new InvalidOperationException("the processor time is wrong");
    }

    [DllImport("kernel32")]
    private static extern bool QueryProcessCycleTime(nint process, out ulong cycles);

    [DllImport("kernel32")]
    private static extern bool QueryThreadCycleTime(nint thread, out ulong cycles);

    [DllImport("kernel32")]
    private static extern nint GetCurrentThread();

    /// Without this, Windows lets a thread that wants to sleep for one millisecond sleep for fifteen.
    [DllImport("winmm", EntryPoint = "timeBeginPeriod")]
    public static extern uint ShortSleeps(uint milliseconds);
}
