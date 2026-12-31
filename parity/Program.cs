using System.Collections.Concurrent;
using System.Diagnostics;
using System.Text.RegularExpressions;
using Basis.Network.Core;
using Parity;

// Runs every scenario against the Rust server with the official C# client, and compares what the
// players see with what the official server lets them see. That is known from official.txt; with
// --live the official server runs as well, and with --record its answers become the new official.txt.
// Fails on
//   - a message only one of them sends, unless gaps.txt lists that very message,
//   - an entry of gaps.txt that no longer applies,
//   - a message of the official server that no scenario sends and gaps.txt does not list.

string Option(string name, string fallback) => args.FirstOrDefault(a => a.StartsWith($"--{name}="))?[(name.Length + 3)..] ?? fallback;
if (Option("oracle", "") is { Length: > 0 } oracle) return Oracle.Check(oracle);
bool record = args.Contains("--record"), live = record || args.Contains("--live");
string only = Option("only", ""), faults = Option("faults", "");
var servers = new Servers(Path.GetFullPath(Option("csharp", "work/csharp")), Path.GetFullPath(Option("rust", "")), !live);
var gaps = Gaps.Load(Option("gaps", "gaps.txt"));
string work = Path.GetFullPath(Option("work", "work/runs"));
if (Directory.Exists(work)) Directory.Delete(work, true);
World.PortsFrom(int.Parse(Option("ports", "20000")));

BNL.LogOutput = BNL.LogWarningOutput = BNL.LogErrorOutput = _ => { };
LiteNetLib.NetDebug.Logger = new TransportLog();
BasisNetworkPackages.Initialize(typeof(BasisNetworkPackages).Assembly, typeof(NetworkClient).Assembly);

// The output of the servers is read on threads of the pool, which otherwise only grows slowly.
ThreadPool.SetMinThreads(256, 256);
var clock = Stopwatch.StartNew();
var recorded = live ? [] : Recording.Load("official.txt", ".");
var official = new ConcurrentDictionary<string, List<(string Step, List<string> Seen)>>();
var coverage = new ConcurrentBag<string>();
var used = new ConcurrentBag<Gap>();
int steps = 0, lines = 0;
// Where the official server runs, a scenario mostly waits, so four at once are fine even on a small
// machine. With eight on four cores, answers come too late now and then and count as differences.
int jobs = int.Parse(Option("jobs", $"{(live ? Math.Max(4, Environment.ProcessorCount / 4) : Environment.ProcessorCount)}"));

if (faults != "") return CheckFaults();

var scenarios = Scenarios.All.Where(s => s.Name.Contains(only)).OrderBy(s => s.Name.StartsWith("taken over") ? 0 : 1).ToList();
var failures = new ConcurrentBag<string>();
InParallel(scenarios, scenario =>
{
    foreach (var failure in Check(scenario)) failures.Add(failure);
});

if (only == "")
{
    var required = Inventory.Required();
    var missing = required.Except(coverage).ToHashSet();
    foreach (var item in missing.Where(m => !gaps.Untested.ContainsKey(m)).Order()) failures.Add($"UNTESTED {item}: the official server accepts this and no scenario sends it");
    foreach (var item in gaps.Untested.Keys.Where(k => !missing.Contains(k))) failures.Add($"STALE untested {item}: remove it from gaps.txt");
    foreach (var gap in gaps.Differences.Except(used)) failures.Add($"STALE {gap.Side} {gap.Pattern}: nothing differs this way any more, remove it from gaps.txt");
    foreach (var name in recorded.Keys.Except(scenarios.Select(s => s.Name))) failures.Add($"STALE {name}: official.txt knows a scenario that is gone");
    Console.WriteLine($"{required.Count - missing.Count} of {required.Count} kinds of message exercised, {gaps.Untested.Count} listed as untested");
}
foreach (var failure in failures.Order()) Console.WriteLine(failure);
Console.WriteLine($"{scenarios.Count} scenarios, {steps} steps, {lines} observations, {gaps.Differences.Count} listed differences, {failures.Count} failures, {clock.Elapsed.TotalSeconds:0.0} s");
if (record && failures.IsEmpty)
{
    if (only != "") throw new ArgumentException("--record needs all scenarios");
    Recording.Save("official.txt", ".", official);
}
return failures.IsEmpty ? 0 : 1;

void InParallel<T>(IEnumerable<T> items, Action<T> work) =>
    Parallel.ForEach(Partitioner.Create(items, EnumerablePartitionerOptions.NoBuffering), new ParallelOptions { MaxDegreeOfParallelism = jobs }, work);

/// The Rust server must have been built by mutate.py. Each line of the file: number|name|scenarios
int CheckFaults()
{
    var list = File.ReadLines(faults).Select(l => l.Split('|')).ToList();
    List<Scenario> Noticing(string parts) => Scenarios.All.Where(s => parts.Split(',').Any(s.Name.Contains)).ToList();
    // Whatever differs without any fault says nothing about the faults.
    var runs = list.SelectMany(f => Noticing(f[2])).Distinct().Select(s => (Fault: "", Scenario: s))
        .Concat(list.SelectMany(f => Noticing(f[2]).Select(s => (Fault: f[0], Scenario: s)))).ToList();
    var found = new ConcurrentBag<(string Fault, string What)>();
    InParallel(runs, run =>
    {
        // Once is enough.
        if (run.Fault != "" && found.Any(f => f.Fault == run.Fault)) return;
        foreach (var failure in Check(run.Scenario, run.Fault)) found.Add((run.Fault, failure));
    });
    foreach (var (_, what) in found.Where(f => f.Fault == "")) Console.WriteLine($"without any fault: {what}");
    int missed = 0;
    foreach (var fault in list)
    {
        var first = found.Where(f => f.Fault == fault[0]).Select(f => f.What.ReplaceLineEndings(" ")).Order().FirstOrDefault();
        if (first == null) missed++;
        Console.WriteLine(first == null ? $"MISSED   {fault[1]}" : $"noticed  {fault[1]}: {(first.Length > 110 ? first[..110] : first)}");
    }
    bool clean = found.All(f => f.Fault != "");
    Console.WriteLine($"{list.Count - missed} of {list.Count} faults noticed in {runs.Count} runs, {clock.Elapsed.TotalSeconds:0.0} s");
    return missed == 0 && clean && list.Count > 0 ? 0 : 1;
}

List<string> Check(Scenario scenario, string fault = "")
{
    if (fault != "") scenario = scenario with { Settings = new(scenario.Settings) { ["PARITY_FAULT"] = fault } };
    try
    {
        // A second, slower run separates real differences from messages that were still on the way.
        // The official server also loses what it sends in the moment a player's address changes. In
        // real time that can happen twice in a row, so there it gets two more chances.
        var differences = new List<Difference>();
        foreach (int quiet in live ? new[] { 200, 800, 801, 802 } : [200, 800])
        {
            if (quiet > 200 && fault == "") Console.WriteLine($"again    {scenario.Name}: {differences.Count} steps differed");
            var (theirs, ours, sent) = Play(scenario, quiet, fault);
            foreach (var item in sent) coverage.Add(item);
            differences = Compare(scenario.Name, theirs, ours);
            if (quiet == 200)
            {
                Interlocked.Add(ref steps, theirs.Count);
                Interlocked.Add(ref lines, theirs.Sum(s => s.Seen.Count));
            }
            foreach (var difference in differences) foreach (var gap in gaps.Explain(difference)) used.Add(gap);
            differences.RemoveAll(d => !d.Exists);
            official[scenario.Name] = theirs;
            if (differences.Count == 0 || fault != "") break;
        }
        return differences.Select(d => $"DIFFERENT {d}").ToList();
    }
    catch (Exception e)
    {
        return [$"BROKEN {scenario.Name}: {string.Join("\n", (e as AggregateException)?.Flatten().InnerExceptions.Select(i => $"{i}") ?? [$"{e}"])}"];
    }
}

(List<(string Step, List<string> Seen)>, List<(string Step, List<string> Seen)>, HashSet<string>) Play(Scenario scenario, int quiet, string fault)
{
    var sent = new[] { new HashSet<string>(), new HashSet<string>() };
    List<(string Step, List<string> Seen)> Run(Kind kind)
    {
        var directory = Path.Combine(work, $"{scenario.Name}-{quiet}-{kind}{(fault == "" ? "" : $"-fault {fault}")}");
        Directory.CreateDirectory(directory);
        using var world = new World(kind, servers, directory, sent[(int)kind], quiet, scenario.Settings);
        try
        {
            scenario.Run(world);
        }
        finally
        {
            File.WriteAllText(Path.Combine(directory, "server.log"), world.ServerLog);
            File.WriteAllLines(Path.Combine(directory, "transcript.txt"), world.Transcript.SelectMany(s => s.Seen.Prepend($"== {s.Step}")));
        }
        return world.Transcript;
    }
    if (!live)
    {
        if (!recorded.TryGetValue(scenario.Name, out var known)) throw new InvalidDataException("official.txt does not know this scenario");
        return (known, Run(scenario.First).Select(s => (s.Step, s.Seen.Select(Recording.Short).ToList())).ToList(), sent[(int)scenario.First]);
    }
    var runs = new[] { Kind.CSharp, Kind.Rust }.Select(kind => Task.Factory.StartNew(() => Run(kind), TaskCreationOptions.LongRunning)).ToArray();
    Task.WaitAll(runs);
    return (runs[0].Result, runs[1].Result, sent[0]);
}

static List<Difference> Compare(string scenario, List<(string Step, List<string> Seen)> official, List<(string Step, List<string> Seen)> rust)
{
    if (!official.Select(s => s.Step).SequenceEqual(rust.Select(s => s.Step))) throw new InvalidOperationException("the servers led through different steps");
    return official.Zip(rust).Where(pair => !pair.First.Seen.SequenceEqual(pair.Second.Seen))
        .Select(pair => new Difference($"{scenario}/{pair.First.Step}", pair.First.Seen, pair.Second.Seen)).ToList();
}

/// What the transport of the clients has to say. For every socket it complains that Linux gives it
/// smaller buffers than it wants. That matters with a thousand players, not with the few here.
sealed class TransportLog : LiteNetLib.INetLogger
{
    public void WriteNet(LiteNetLib.NetLogLevel level, string str, params object[] args)
    {
        if (!str.Contains("clamped the socket buffers")) Console.WriteLine($"{level}: {str}");
    }
}

/// The messages of one step that only one server sent, or all of them if just the order differs.
sealed class Difference(string key, List<string> official, List<string> rust)
{
    public readonly string Key = key;
    public readonly List<string> Official = Subtract(official, rust), Rust = Subtract(rust, official);
    private readonly bool _reordered = official.Order(StringComparer.Ordinal).SequenceEqual(rust.Order(StringComparer.Ordinal));

    public bool Exists => _reordered || Official.Count + Rust.Count > 0;

    public override string ToString()
    {
        static string Cut(string line) => line.Length > 260 ? $"{line[..260]}... ({line.Length})" : line;
        var lines = _reordered
            ? official.Select(l => $"C# order   {Cut(l)}").Concat(rust.Select(l => $"Rust order {Cut(l)}")).ToList()
            : Official.Select(l => $"C# only   {Cut(l)}").Concat(Rust.Select(l => $"Rust only {Cut(l)}")).ToList();
        return $"{Key}\n    {string.Join("\n    ", lines.Take(12))}{(lines.Count > 12 ? $"\n    ... {lines.Count - 12} more" : "")}";
    }

    private static List<string> Subtract(List<string> from, List<string> what)
    {
        var rest = from.ToList();
        foreach (var line in what) rest.Remove(line);
        return rest;
    }
}

sealed record Gap(string Side, Regex Pattern);

/// gaps.txt holds what is known to be missing, one entry per line and each with its reason:
///   untested | item | reason
///   C#       | regex for "scenario/step: message" only the official server sends | reason
///   Rust     | the same for the Rust server | reason
sealed record Gaps(List<Gap> Differences, Dictionary<string, string> Untested)
{
    public static Gaps Load(string path)
    {
        var gaps = new Gaps(new(), new());
        foreach (var line in File.ReadLines(path).Where(l => l.Length > 0 && !l.StartsWith('#')))
        {
            var parts = line.Split(" | ").Select(p => p.Trim()).ToArray();
            if (parts.Length != 3 || parts.Any(p => p == "")) throw new FormatException($"gaps.txt: {line}");
            if (parts[0] == "untested") gaps.Untested.Add(parts[1], parts[2]);
            else if (parts[0] is "C#" or "Rust") gaps.Differences.Add(new Gap(parts[0], new Regex(parts[1])));
            else throw new FormatException($"gaps.txt: {line}");
        }
        return gaps;
    }

    /// Takes the listed messages out of `difference` and returns the entries that applied.
    public List<Gap> Explain(Difference difference)
    {
        var applied = Differences.Where(gap => (gap.Side == "C#" ? difference.Official : difference.Rust).Any(l => gap.Pattern.IsMatch($"{difference.Key}: {l}"))).ToList();
        foreach (var gap in applied) (gap.Side == "C#" ? difference.Official : difference.Rust).RemoveAll(l => gap.Pattern.IsMatch($"{difference.Key}: {l}"));
        return applied;
    }
}
