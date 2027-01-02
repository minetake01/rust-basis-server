using System.Diagnostics;
using System.Text.Json;
using Basis.Network.Core;
using Bench;

// One measurement: starts one server, lets the people of one scenario meet on it, and prints what
// they got and what it cost as a line of JSON. run.py does this many times and compares.

string Option(string name, string fallback) => args.LastOrDefault(a => a.StartsWith($"--{name}="))?[(name.Length + 3)..] ?? fallback;
int[] Cpus(string name) => Option(name, "").Split(',', StringSplitOptions.RemoveEmptyEntries).Select(int.Parse).ToArray();

if (OperatingSystem.IsWindows()) Machine.ShortSleeps(1);
if (args.Contains("--check"))
{
    Histogram.Check();
    Machine.Check();
    return 0;
}
var scenario = Scenario.Find(Option("scenario", "hangout"));
double warmUp = double.Parse(Option("warm-up", "30")), seconds = double.Parse(Option("seconds", "30"));
int[] serverCpus = Cpus("server-cpus"), crowdCpus = Cpus("crowd-cpus");
var settings = args.Where(a => a.StartsWith("--set=")).Select(a => a[6..].Split('=', 2)).Select(s => (s[0], s[1]));

BNL.LogOutput = BNL.LogWarningOutput = _ => { };
BNL.LogErrorOutput = Console.Error.WriteLine;
LiteNetLib.NetDebug.Logger = new Silence();
BasisNetworkPackages.Initialize(typeof(BasisNetworkPackages).Assembly, typeof(NetworkClient).Assembly);
// One socket for each player is enough, and half the work.
BasisTransportConfigStore.Get<LNLTransportConfig>(BasisNetworkStackRegistry.LiteNetLibId).IPv6Enabled = false;

string login = Option("login", "");
using IServer server = login != "" ? new RemoteServer(login, Option("host", login), int.Parse(Option("port", "24296")), Option("agent", "basis-bench/agent.py"), Option("server", ""), serverCpus, settings)
    : new Server(Path.GetFullPath(Option("server", "")), Path.GetFullPath(Option("directory", "work/run")), serverCpus, settings);
using var own = Process.GetCurrentProcess();
if (OperatingSystem.IsWindows() && crowdCpus.Length > 0) own.ProcessorAffinity = Server.Mask(crowdCpus);

var stage = new Stage(scenario, server.Host, server.Port, IServer.Password, warmUp, seconds);
var people = Script.Write(scenario, stage.MeasureTo + 5, int.Parse(Option("seed", "1")));
int threads = Math.Min(Math.Max(1, crowdCpus.Length > 0 ? crowdCpus.Length : Environment.ProcessorCount / 2), Math.Max(1, scenario.Players));
var seen = Enumerable.Range(0, threads).Select(_ => new Seen()).ToArray();
// At most forty watchers, spread over the crowd and, with a step that is no divisor, over the threads.
int watchEvery = Math.Max(1, (int)Math.Ceiling(scenario.Players / 40.0));
while (watchEvery > 1 && Gcd(watchEvery, threads) > 1) watchEvery++;
stage.Players = new Player[scenario.Players];
Parallel.For(0, scenario.Players, i => stage.Players[i] = new Player(stage, i, people[i], seen[i % threads], watchEvery));
stage.Start = Clock.Now;

bool done = false;
Exception? failure = null;
var crowd = Enumerable.Range(0, scenario.Players > 0 ? threads : 0).Select(number =>
{
    var thread = new Thread(() =>
    {
        try
        {
            var mine = stage.Players.Where((_, i) => i % threads == number).ToArray();
            long last = Clock.Now;
            while (!Volatile.Read(ref done))
            {
                long now = Clock.Now;
                if (stage.Counts(now) || scenario.OnlyLogins) seen[number].Turns.Add(now - last);
                float passed = (now - last) / 1000f;
                last = now;
                foreach (var player in mine) player.Turn(Clock.Now, passed);
                Thread.Sleep(1);
            }
            foreach (var player in mine) player.Leave();
        }
        catch (Exception e)
        {
            failure = e;
        }
    }) { IsBackground = true, Name = $"crowd {number}" };
    thread.Start();
    return thread;
}).ToList();

void Wait(double until, Action? look = null)
{
    while (stage.Time(Clock.Now) < until)
    {
        if (failure != null) throw new InvalidOperationException("the crowd failed", failure);
        look?.Invoke();
        Thread.Sleep((int)Math.Clamp((until - stage.Time(Clock.Now)) * 1000, 1, 100));
    }
}

(double Time, Usage Server, double Crowd, double? Machine, (long Bytes, long Packets) Received) Snapshot(bool last = false)
{
    own.Refresh();
    var received = stage.Players.Select(p => p.Received).Aggregate((Bytes: 0L, Packets: 0L), (sum, r) => (sum.Bytes + r.Bytes, sum.Packets + r.Packets));
    return (stage.Time(Clock.Now), server.Look(last), Machine.ProcessorTime(own), Machine.Busy(), received);
}

var memory = new List<long>();
double from = scenario.OnlyLogins ? 0 : stage.MeasureFrom;
Wait(from);
var before = Snapshot();
if (scenario.OnlyLogins)
{
    // Over when everybody is there and knows of everybody, or after a minute.
    for (int second = 1; second <= 600 && !stage.Players.All(p => p.Complete); second++) Wait(second / 10.0, () => memory.Add(server.Look().Memory));
}
else Wait(stage.MeasureTo, () => memory.Add(server.Look().Memory));
var after = Snapshot(last: true);
int waiting = stage.Players.Count(p => p.Waits(Clock.Now));
// What was sent at the very end still arrives.
if (!scenario.OnlyLogins) Wait(stage.MeasureTo + 2);
done = true;
foreach (var thread in crowd) thread.Join();
if (failure != null) throw new InvalidOperationException("the crowd failed", failure);

var all = new Seen();
foreach (var part in seen) all.Add(part);
double took = after.Time - before.Time;
double serverCores = (after.Server.Processor - before.Server.Processor) / took, crowdCores = (after.Crowd - before.Crowd) / took;
double perPlayer = Math.Max(1, scenario.Players) * took;
var (bytes, packets) = (after.Received.Bytes - before.Received.Bytes, after.Received.Packets - before.Received.Packets);

object? Delay(Histogram h) => h.Count == 0 ? null : new { count = h.Count, p50 = h.Percentile(0.5), p95 = h.Percentile(0.95), p99 = h.Percentile(0.99), p999 = h.Percentile(0.999), max = h.Max / 1000.0 };
object? Arrivals(Deliveries d) => d.Expected == 0 ? null : new { expected = d.Expected, arrived = d.Arrived, share = d.Share, delay = Delay(d.Delay) };
Console.WriteLine(JsonSerializer.Serialize(new
{
    scenario = scenario.Name,
    players = scenario.Players,
    seconds = took,
    start_seconds = server.StartSeconds,
    cores = serverCores,
    memory_mb = memory.Count == 0 ? 0 : memory.Average() / 1048576.0,
    memory_peak_mb = memory.Count == 0 ? 0 : memory.Max() / 1048576.0,
    // What each player downloads, with 28 bytes for the IP and UDP headers of each packet.
    kbit_per_player = (bytes + 28 * packets) * 8 / 1000.0 / perPlayer,
    packets_per_player = packets / perPlayer,
    voice = Arrivals(all.Voice),
    objects = Arrivals(all.Objects),
    chat = Arrivals(all.Chat),
    near_age = Delay(all.NearAge),
    poses = all.PairSeconds.Select((pairs, band) => pairs == 0 ? null : new { rate = all.Poses[band] / pairs, promised = all.Promised[band] / pairs }),
    login = Delay(all.Login),
    complete = Delay(all.Complete),
    everybody_in = scenario.OnlyLogins && stage.Players.All(p => p.Complete) ? all.Complete.Max / 1e6 : (double?)null,
    waiting,
    failed_logins = all.FailedLogins,
    lost = all.Lost,
    wrong = all.Wrong,
    crowd = new { cores = crowdCores, threads, turn_p99 = all.Turns.Percentile(0.99), turn_max = all.Turns.Max / 1000.0, others = (after.Machine - before.Machine) / took - crowdCores - (login == "" ? serverCores : 0) },
    // Only of a server on a machine of its own.
    remote = login == "" ? null : new { others = (after.Server.Busy - before.Server.Busy) / took - serverCores, dropped = after.Server.Dropped - before.Server.Dropped, throttled = after.Server.Throttled },
}));
return 0;

static int Gcd(int a, int b) => b == 0 ? a : Gcd(b, a % b);

sealed class Silence : LiteNetLib.INetLogger
{
    public void WriteNet(LiteNetLib.NetLogLevel level, string str, params object[] args)
    {
        if (level == LiteNetLib.NetLogLevel.Error) Console.Error.WriteLine(str);
    }
}
