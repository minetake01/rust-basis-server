using System.Diagnostics;
using System.Net;
using System.Net.NetworkInformation;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;

namespace Parity;

public enum Kind { CSharp, Rust }

/// A running server and the clients of one scenario. Each step's effects, as every client sees
/// them, become the transcript that is compared between the two servers.
public sealed partial class World : IDisposable
{
    public const string Password = "parity-password", ApiKey = "parity-key", ServerId = "0123456789abcdef0123456789abcdef";
    public static readonly Identity Admin = new(1), Alice = new(2), Bob = new(3), Carol = new(4);

    public readonly Kind Kind;
    public readonly int Port = FreePort(), ApiPort = FreePort(), HealthPort = FreePort();
    public readonly string Directory;
    public readonly List<(string Step, List<string> Seen)> Transcript = new();
    public readonly HashSet<string> Coverage;
    private readonly List<Client> _clients = new();
    private readonly Servers _servers;
    private readonly Dictionary<string, string> _settings;
    private Process _process;
    /// What runs now; after a restart that may be the other server.
    private Kind _running;
    /// What stands between a client and the server.
    private readonly List<Relay> _roads = new();
    private readonly UdpClient _stepper = new(new IPEndPoint(IPAddress.Loopback, 0)), _stepper6 = new(new IPEndPoint(IPAddress.IPv6Loopback, 0));
    private readonly Stopwatch _clock = Stopwatch.StartNew();
    private long _passed;
    private int _steps;
    private bool? _listensToIPv6;
    private readonly HashSet<IPAddress> _reached = new();
    private readonly StringBuilder _log = new();
    private readonly int _quiet;

    public World(Kind kind, Servers servers, string directory, HashSet<string> coverage, int quiet, Dictionary<string, string> settings)
    {
        Kind = kind;
        Directory = directory;
        Coverage = coverage;
        _quiet = quiet;
        _servers = servers;
        _settings = settings;
        _process = Start(kind);
    }

    /// Stops the server and lets another one, of either kind, go on with its files.
    public void Restart(Kind? kind = null)
    {
        Stop();
        _clients.Clear();
        _process = Start(kind ?? Kind);
    }

    /// Like <see cref="Restart"/>, but the players do not know that the server was gone.
    public void Replace()
    {
        _process.Kill(true);
        _process.WaitForExit();
        _process = Start(_running);
    }

    /// Changes a setting of the transport. Takes effect on restart.
    public void SetTransport(string name, string value)
    {
        var path = Path.Combine(Directory, "config", "transports", "litenetlib.xml");
        var document = System.Xml.Linq.XDocument.Load(path);
        document.Root!.Element(name)!.Value = value;
        document.Save(path);
    }

    /// Whether the time of the server only passes in <see cref="Pass"/>.
    public bool Virtual => _servers.Virtual && _running == Kind.Rust;

    /// Milliseconds.
    private long Now => Virtual ? _passed : _clock.ElapsedMilliseconds;

    /// How much time passes in one turn.
    private const int Turn = 10;

    /// Lets the server do all it has to do within this time, see `steps` in inbound.rs.
    private void Pass(int milliseconds)
    {
        // Each protocol has a queue of its own. What came by IPv6 has to be dealt with as well.
        if (_clients.Any(c => c.OverIPv6) && (_listensToIPv6 ??= ListensToIPv6())) Pass(_stepper6, IPAddress.IPv6Loopback, 0);
        Pass(_stepper, IPAddress.Loopback, milliseconds);
        _passed += milliseconds;
    }

    private void Pass(UdpClient from, IPAddress address, int milliseconds)
    {
        byte[] request = [0xFF, .. "parity step"u8, .. BitConverter.GetBytes(++_steps), .. BitConverter.GetBytes(milliseconds)];
        if (_process.HasExited) return;
        // Connected, it hears when nobody listens there.
        if (_reached.Add(address)) from.Connect(address, Port);
        for (var clock = Stopwatch.StartNew(); clock.Elapsed < TimeSpan.FromSeconds(30);)
        {
            try
            {
                // Again if there is no answer: it is lost if the server has more to read than fits.
                from.Send(request, request.Length);
                IPEndPoint? sender = null;
                while (from.Client.Poll(50_000, SelectMode.SelectRead)) if (from.Receive(ref sender).SequenceEqual(request)) return;
            }
            catch (SocketException)
            {
                return;
            }
            if (_process.WaitForExit(0)) return;
        }
        throw new InvalidOperationException($"the server stands still:\n{ServerLog}");
    }

    private Process Start(Kind kind)
    {
        _running = kind;
        _listensToIPv6 = null;
        lock (_log) _log.AppendLine($"---- {kind}");
        int before = ServerLog.Length;
        var start = new ProcessStartInfo { RedirectStandardOutput = true, RedirectStandardError = true, RedirectStandardInput = true, UseShellExecute = false, WorkingDirectory = Directory };
        if (kind == Kind.CSharp)
        {
            start.FileName = "dotnet";
            start.ArgumentList.Add(Path.Combine(Directory, "BasisNetworkConsole.dll"));
            if (!System.IO.File.Exists(start.ArgumentList[0])) Servers.Copy(_servers.CSharp, Directory);
        }
        else
        {
            start.FileName = Path.Combine(Directory, Path.GetFileName(_servers.Rust));
            if (!System.IO.File.Exists(start.FileName)) Servers.Link(_servers.Rust, start.FileName);
        }
        var environment = new Dictionary<string, string>
        {
            ["SetPort"] = $"{Port}", ["Password"] = Password, ["ServerUUID"] = ServerId, ["BasisFirstAdmin"] = Admin.Did,
            ["HealthCheckHost"] = "127.0.0.1", ["HealthCheckPort"] = $"{HealthPort}", ["PortMapping"] = "false", ["EnableConsole"] = "false",
            ["ApiEnabled"] = "true", ["ApiHost"] = "127.0.0.1", ["ApiPort"] = $"{ApiPort}", ["ApiKey"] = ApiKey, ["BASIS_CONTROL_SOCKET"] = ControlPath,
            ["VideoClipCacheDirectory"] = Path.Combine(Directory, "clips"),
        };
        foreach (var (name, value) in environment.Concat(_settings)) start.Environment[name] = value;
        var process = Process.Start(start)!;
        process.OutputDataReceived += (_, e) => Log(e.Data);
        process.ErrorDataReceived += (_, e) => Log(e.Data);
        process.BeginOutputReadLine();
        process.BeginErrorReadLine();
        var clock = Stopwatch.StartNew();
        while (ServerLog.IndexOf("Server Worker Threads Booted", before, StringComparison.Ordinal) < 0)
        {
            if (!process.HasExited && clock.Elapsed < TimeSpan.FromSeconds(60))
            {
                Thread.Sleep(Virtual ? 1 : 20);
                continue;
            }
            if (!process.HasExited) process.Kill(true);
            throw new InvalidOperationException($"{kind} server did not start:\n{ServerLog}");
        }
        _process = process;
        if (Virtual) Pass(300);
        else Thread.Sleep(300);
        return process;
    }

    /// Not in the folder of the scenario: the system allows about a hundred characters.
    private string ControlPath => Path.GetFullPath(Path.Combine(Directory, "..", "..", $"{Port}.sock"));

    /// What the server answers to a line on its control socket, as `basisctl` would send it. The
    /// port and the time since the start differ between servers.
    public List<string> Control(string request)
    {
        using var socket = new Socket(AddressFamily.Unix, SocketType.Stream, ProtocolType.Unspecified);
        for (var clock = Stopwatch.StartNew(); !socket.Connected;)
        {
            try
            {
                socket.Connect(new UnixDomainSocketEndPoint(ControlPath));
            }
            catch (SocketException) when (clock.Elapsed < TimeSpan.FromSeconds(10))
            {
                Thread.Sleep(50);
            }
        }
        using var stream = new NetworkStream(socket) { ReadTimeout = 10_000 };
        using var reader = new StreamReader(stream);
        stream.Write(Encoding.UTF8.GetBytes($"{request}\n"));
        var answer = new List<string>();
        while (answer.LastOrDefault()?.StartsWith("done ") != true && reader.ReadLine() is { } line) answer.Add(Status().Replace(line, "UDP port <port>, $1, up <time>"));
        return answer;
    }

    [GeneratedRegex("UDP port [0-9]+, (protocol v[0-9]+), up [0-9]+d [0-9:]+")]
    private static partial Regex Status();

    /// Lines of the log, without their time, that contain one of `parts`.
    public IEnumerable<string> Logged(params string[] parts) =>
        (Virtual ? LogFiles() : ServerLog).Split('\n').Where(l => parts.Any(l.Contains)).Select(l => l[(l.IndexOf(']') + 2)..].Trim());

    /// The output of the server takes its time to get here, the files do not.
    private string LogFiles() => string.Concat(System.IO.Directory.GetFiles(Path.Combine(Directory, "Logs"), "*.log").Order().Select(path =>
    {
        using var reader = new StreamReader(new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite));
        return reader.ReadToEnd();
    }));

    /// How the server ended by itself, or that it did not.
    public string Ending() => _process.WaitForExit(15_000) ? $"exit code {_process.ExitCode}" : "still running";

    public string ServerLog { get { lock (_log) return _log.ToString(); } }

    private void Log(string? line)
    {
        lock (_log) _log.AppendLine(line);
    }

    /// Connects and, unless told otherwise, waits for the login. Ids are handed out in order.
    public Client Join(string name, Identity identity, bool wait = true, string password = Password, string platform = "WindowsPlayer", string host = "127.0.0.1", int? port = null)
    {
        var client = new Client(name, identity, port ?? Port, password, Coverage, platform, host);
        _clients.Add(client);
        if (wait && !PumpUntil(() => client.LoggedIn || client.Unanswered, 15_000) || wait && client.Unanswered && !MayRetry(client)) throw new InvalidOperationException($"{name} could not log in to the {Kind} server:\n{ServerLog}");
        return wait && client.Unanswered ? Join(name, identity, wait, password, platform, host, port) : client;
    }

    /// On Linux the official server now and then never reacts to a new client, which then has to try
    /// again. This server has no such excuse.
    public bool MayRetry(Client client)
    {
        bool may = client.Unanswered && Kind == Kind.CSharp;
        if (may) _clients.Remove(client);
        return may;
    }

    /// Somebody who may or may not be let in, given the time to find out.
    public void Arrive(string name, Identity identity)
    {
        var client = Join(name, identity, wait: false);
        PumpUntil(() => client.LoggedIn || client.Disconnected, 5000);
    }

    /// Admin (id 0), Alice (1) and Bob (2), with everything from their arrival out of the way.
    public (Client Admin, Client Alice, Client Bob) Crowd()
    {
        var crowd = (Join("admin", Admin), Join("alice", Alice), Join("bob", Bob));
        Settle();
        foreach (var client in _clients) client.Take();
        return crowd;
    }

    /// Runs `act` and records what everybody sees until nothing has arrived for a while.
    public void Step(string name, Action act)
    {
        act();
        Settle();
        Record(name, _clients.SelectMany(c => c.Take()));
    }

    /// Records the settings in a file the server keeps, comments included, however it is laid out
    /// and whichever way round its lists are.
    public void File(string name)
    {
        var lines = new List<string>();
        void Read(System.Xml.Linq.XContainer parent, string path)
        {
            foreach (var node in parent.Nodes())
            {
                if (node is System.Xml.Linq.XComment comment) lines.Add($"{path} <!--{comment.Value.Trim()}-->");
                if (node is not System.Xml.Linq.XElement element) continue;
                if (!element.HasElements) lines.Add($"{path}/{element.Name}{string.Concat(element.Attributes().Where(a => !a.IsNamespaceDeclaration).Select(a => $"[{a.Name}={a.Value}]"))} = {element.Value.Trim()}");
                else Read(element, $"{path}/{element.Name}{string.Concat(element.Attributes().Where(a => !a.IsNamespaceDeclaration).Select(a => $"[{a.Name}={a.Value}]"))}");
            }
        }
        Read(System.Xml.Linq.XDocument.Load(Path.Combine(Directory, name)), "");
        Record(name, lines.Select(Mask).Order(StringComparer.Ordinal));
    }

    public void Record(string name, IEnumerable<string> seen) => Transcript.Add((name, seen.ToList()));

    /// Like <see cref="Step"/>, for movement: records the pose each client ends up with. The official
    /// server measures distances every 125 ticks, 1.5 seconds if it keeps up, so moving takes longer.
    public void Move(string name, Action act)
    {
        for (int i = 0; i < _quiet / 5; i++)
        {
            act();
            PumpFor(60);
        }
        Settle();
        Record(name, _clients.Where(c => !c.Disconnected).SelectMany(c => c.Poses.Select(p => $"{c.Name} sees player {p.Key}: {p.Value}")));
    }

    public HttpResult Http(int port, string method, string path, string? body = null, string? authorization = $"Bearer {ApiKey}")
    {
        using var http = new HttpClient { Timeout = TimeSpan.FromSeconds(10) };
        using var request = new HttpRequestMessage(new HttpMethod(method), $"http://127.0.0.1:{port}{path}");
        if (authorization != null) request.Headers.TryAddWithoutValidation("Authorization", authorization);
        if (body != null) request.Content = new StringContent(body, Encoding.UTF8, "application/json");
        using var response = http.Send(request);
        using var reader = new StreamReader(response.Content.ReadAsStream());
        string text = reader.ReadToEnd();
        string allow = string.Join(", ", response.Content.Headers.Allow);
        return new HttpResult((int)response.StatusCode, allow, text);
    }

    /// Ids the server draws at random and file names with the time in them may differ.
    public static string Mask(string text) => FileName().Replace(RandomId().Replace(text, m => m.Value == ServerId ? m.Value : "<id>"), "$1_<time>.xml");

    [GeneratedRegex("[0-9a-f]{32}")]
    private static partial Regex RandomId();

    [GeneratedRegex("(avatar|world|prop)_[0-9]{17}(_[0-9]+)?\\.xml")]
    private static partial Regex FileName();

    public bool PumpUntil(Func<bool> done, int milliseconds)
    {
        long start = Now;
        while (!done())
        {
            if (Now - start > milliseconds) return false;
            Pump();
        }
        return true;
    }

    /// Also turns a few times on a machine too busy to do so in time: what is sent before must have
    /// left before anything else is.
    public void PumpFor(int milliseconds)
    {
        int turns = 0;
        long start = Now;
        while (turns++ < 8 || Now - start < milliseconds) Pump();
    }

    /// Only looks after one client, and without a pause.
    public void Rush(Client client, Func<bool> done, int milliseconds)
    {
        for (long start = Now; !done() && Now - start < milliseconds;)
        {
            if (Virtual) Pump();
            else client.Pump();
        }
    }

    public Relay Road()
    {
        var road = new Relay(Port, !Virtual);
        _roads.Add(road);
        return road;
    }

    private void Settle()
    {
        long start = Now, quiet = Now;
        int seen = -1;
        while (Now - quiet < _quiet && Now - start < 20 * _quiet)
        {
            Pump();
            int now = _clients.Sum(c => c.Pending);
            if (now != seen) quiet = Now;
            seen = now;
        }
    }

    private void Pump()
    {
        if (!Virtual)
        {
            foreach (var client in _clients) if (!client.Disconnected) client.Pump();
            Thread.Sleep(2);
            return;
        }
        foreach (var road in _roads) road.Pass();
        foreach (var client in _clients) if (!client.Disconnected) client.Pump(Turn);
        foreach (var road in _roads) road.Pass();
        Pass(Turn);
    }

    /// A port free for both UDP and TCP that no other world of this process was given. Below those
    /// the system hands out by itself, so that nobody takes it before the server does.
    private static int FreePort()
    {
        while (true)
        {
            int port = Interlocked.Increment(ref _lastPort);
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

    private bool ListensToIPv6() => IPGlobalProperties.GetIPGlobalProperties().GetActiveUdpListeners()
        .Any(at => at.Port == Port && at.AddressFamily == AddressFamily.InterNetworkV6);

    private static int _lastPort = 20_000;

    /// Two processes that compare at the same time must not try the same ports.
    public static void PortsFrom(int first) => _lastPort = first;

    private void Stop()
    {
        if (!_process.HasExited) _process.Kill(true);
        _process.WaitForExit();
        System.IO.File.Delete(ControlPath);
        foreach (var client in _clients) if (!client.Disconnected) client.Leave();
    }

    public void Dispose()
    {
        Stop();
        _stepper.Dispose();
        _stepper6.Dispose();
    }
}

public sealed record HttpResult(int Status, string Allow, string Body)
{
    // Ids are masked first: lists are sorted by what remains.
    public override string ToString() => $"{Status} allow=[{Allow}] {Normal(World.Mask(Body))}";

    /// JSON may escape characters and write numbers differently, and lists have no fixed order.
    private static string Normal(string body)
    {
        try
        {
            using var json = System.Text.Json.JsonDocument.Parse(body);
            return Normal(json.RootElement);
        }
        catch (System.Text.Json.JsonException)
        {
            return body;
        }
    }

    private static string Normal(System.Text.Json.JsonElement value) => value.ValueKind switch
    {
        System.Text.Json.JsonValueKind.Object => $"{{{string.Join(",", value.EnumerateObject().Select(p => $"\"{p.Name}\":{Normal(p.Value)}"))}}}",
        System.Text.Json.JsonValueKind.Array => $"[{string.Join(",", value.EnumerateArray().Select(Normal).Order(StringComparer.Ordinal))}]",
        System.Text.Json.JsonValueKind.String => $"\"{value.GetString()}\"",
        System.Text.Json.JsonValueKind.Number => value.GetDouble().ToString(System.Globalization.CultureInfo.InvariantCulture),
        _ => value.GetRawText(),
    };
}

/// The two builds under comparison. `Virtual`: time only passes for the Rust server when told so.
public sealed record Servers(string CSharp, string Rust, bool Virtual)
{
    /// The same program under another name. A copy would be new to a virus scanner, which then holds
    /// up its start for half a second.
    public static void Link(string from, string to)
    {
        if (OperatingSystem.IsWindows() ? CreateHardLink(to, from, 0) : link(from, to) == 0) return;
        throw new IOException($"cannot link {to} to {from}: {Marshal.GetLastPInvokeErrorMessage()}");
    }

    [DllImport("kernel32", EntryPoint = "CreateHardLinkW", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateHardLink(string name, string existing, nint security);

    [DllImport("libc", SetLastError = true)]
    private static extern int link(string existing, string name);

    public static void Copy(string from, string to)
    {
        System.IO.Directory.CreateDirectory(to);
        foreach (var file in System.IO.Directory.GetFiles(from)) System.IO.File.Copy(file, Path.Combine(to, Path.GetFileName(file)));
        foreach (var folder in System.IO.Directory.GetDirectories(from))
            if (Path.GetFileName(folder) is "runtimes") Copy(folder, Path.Combine(to, Path.GetFileName(folder)));
    }
}
