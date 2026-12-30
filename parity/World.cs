using System.Diagnostics;
using System.Net;
using System.Net.Sockets;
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
    private readonly Process _process;
    private readonly StringBuilder _log = new();
    private readonly int _quiet;

    public World(Kind kind, Servers servers, string directory, HashSet<string> coverage, int quiet, Dictionary<string, string> settings)
    {
        Kind = kind;
        Directory = directory;
        Coverage = coverage;
        _quiet = quiet;
        var start = new ProcessStartInfo { RedirectStandardOutput = true, RedirectStandardError = true, RedirectStandardInput = true, UseShellExecute = false, WorkingDirectory = directory };
        if (kind == Kind.CSharp)
        {
            Servers.Copy(servers.CSharp, directory);
            start.FileName = "dotnet";
            start.ArgumentList.Add(Path.Combine(directory, "BasisNetworkConsole.dll"));
        }
        else
        {
            start.FileName = Path.Combine(directory, Path.GetFileName(servers.Rust));
            File.Copy(servers.Rust, start.FileName);
            start.ArgumentList.Add("--no-control");
        }
        var environment = new Dictionary<string, string>
        {
            ["SetPort"] = $"{Port}", ["Password"] = Password, ["ServerUUID"] = ServerId, ["BasisFirstAdmin"] = Admin.Did,
            ["HealthCheckHost"] = "127.0.0.1", ["HealthCheckPort"] = $"{HealthPort}", ["PortMapping"] = "false", ["EnableConsole"] = "false",
            ["ApiEnabled"] = "true", ["ApiHost"] = "127.0.0.1", ["ApiPort"] = $"{ApiPort}", ["ApiKey"] = ApiKey, ["BASIS_CONTROL_SOCKET"] = "off",
        };
        foreach (var (name, value) in environment.Concat(settings)) start.Environment[name] = value;
        _process = Process.Start(start)!;
        _process.OutputDataReceived += (_, e) => Log(e.Data);
        _process.ErrorDataReceived += (_, e) => Log(e.Data);
        _process.BeginOutputReadLine();
        _process.BeginErrorReadLine();
        var clock = Stopwatch.StartNew();
        while (!ServerLog.Contains("Server Worker Threads Booted"))
        {
            if (!_process.HasExited && clock.Elapsed < TimeSpan.FromSeconds(60))
            {
                Thread.Sleep(20);
                continue;
            }
            Dispose();
            throw new InvalidOperationException($"{kind} server did not start:\n{ServerLog}");
        }
        Thread.Sleep(300);
    }

    public string ServerLog { get { lock (_log) return _log.ToString(); } }

    private void Log(string? line)
    {
        lock (_log) _log.AppendLine(line);
    }

    /// Connects and, unless told otherwise, waits for the login. Ids are handed out in order.
    public Client Join(string name, Identity identity, bool wait = true, string password = Password, string platform = "WindowsPlayer")
    {
        var client = new Client(name, identity, Port, password, Coverage, platform);
        _clients.Add(client);
        if (wait && !PumpUntil(() => client.LoggedIn, 15_000)) throw new InvalidOperationException($"{name} could not log in to the {Kind} server:\n{ServerLog}");
        return client;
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

    public void Record(string name, IEnumerable<string> seen) => Transcript.Add((name, seen.ToList()));

    /// Like <see cref="Step"/>, for movement: records the pose each client ends up with.
    public void Move(string name, Action act)
    {
        for (int i = 0; i < 12; i++)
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
        var clock = Stopwatch.StartNew();
        while (!done())
        {
            if (clock.ElapsedMilliseconds > milliseconds) return false;
            Pump();
        }
        return true;
    }

    public void PumpFor(int milliseconds) => PumpUntil(() => false, milliseconds);

    private void Settle()
    {
        var quiet = Stopwatch.StartNew();
        var total = Stopwatch.StartNew();
        int seen = -1;
        while (quiet.ElapsedMilliseconds < _quiet && total.ElapsedMilliseconds < 20 * _quiet)
        {
            Pump();
            int now = _clients.Sum(c => c.Pending);
            if (now != seen) quiet.Restart();
            seen = now;
        }
    }

    private void Pump()
    {
        foreach (var client in _clients) if (!client.Disconnected) client.Pump();
        Thread.Sleep(2);
    }

    /// A port free for both UDP and TCP that no other world of this process was given.
    private static int FreePort()
    {
        while (true)
        {
            using var udp = new UdpClient(new IPEndPoint(IPAddress.Any, 0));
            int port = ((IPEndPoint)udp.Client.LocalEndPoint!).Port;
            try
            {
                using var tcp = new TcpListener(IPAddress.Any, port);
                tcp.Start();
            }
            catch (SocketException)
            {
                continue;
            }
            lock (GivenPorts) if (GivenPorts.Add(port)) return port;
        }
    }

    private static readonly HashSet<int> GivenPorts = new();

    public void Dispose()
    {
        if (!_process.HasExited) _process.Kill(true);
        _process.WaitForExit();
        foreach (var client in _clients) if (!client.Disconnected) client.Leave();
    }
}

public sealed record HttpResult(int Status, string Allow, string Body)
{
    public override string ToString() => World.Mask($"{Status} allow=[{Allow}] {Normal(Body)}");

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

/// The two builds under comparison.
public sealed record Servers(string CSharp, string Rust)
{
    public static void Copy(string from, string to)
    {
        System.IO.Directory.CreateDirectory(to);
        foreach (var file in System.IO.Directory.GetFiles(from)) File.Copy(file, Path.Combine(to, Path.GetFileName(file)));
        foreach (var folder in System.IO.Directory.GetDirectories(from))
            if (Path.GetFileName(folder) is "runtimes") Copy(folder, Path.Combine(to, Path.GetFileName(folder)));
    }
}
