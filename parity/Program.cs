using System.Collections.Concurrent;
using System.Diagnostics;
using System.Text.RegularExpressions;
using Basis.Network.Core;
using Parity;

// Runs every scenario against the official C# server and the Rust server with the official C#
// client, and compares what the players see. Fails on
//   - a message only one of them sends, unless gaps.txt lists that very message,
//   - an entry of gaps.txt that no longer applies,
//   - a message of the official server that no scenario sends and gaps.txt does not list.

string Option(string name, string fallback) => args.FirstOrDefault(a => a.StartsWith($"--{name}="))?[(name.Length + 3)..] ?? fallback;
if (Option("oracle", "") is { Length: > 0 } oracle) return Oracle.Check(oracle);
var servers = new Servers(Path.GetFullPath(Option("csharp", "work/csharp")), Path.GetFullPath(Option("rust", "")));
string only = Option("only", "");
var gaps = Gaps.Load(Option("gaps", "gaps.txt"));
string work = Path.GetFullPath(Option("work", "work/runs"));
if (Directory.Exists(work)) Directory.Delete(work, true);

BNL.LogOutput = BNL.LogWarningOutput = BNL.LogErrorOutput = _ => { };
BasisNetworkPackages.Initialize(typeof(BasisNetworkPackages).Assembly, typeof(NetworkClient).Assembly);

var clock = Stopwatch.StartNew();
var coverage = new ConcurrentBag<string>();
var failures = new ConcurrentBag<string>();
var used = new ConcurrentBag<Gap>();
var scenarios = Scenarios.All.Where(s => s.Name.Contains(only)).ToList();
int steps = 0, lines = 0;

Parallel.ForEach(Partitioner.Create(scenarios, EnumerablePartitionerOptions.NoBuffering),
    new ParallelOptions { MaxDegreeOfParallelism = int.Parse(Option("jobs", $"{Math.Max(1, Environment.ProcessorCount / 4)}")) }, scenario =>
{
    try
    {
        // A second, slower run separates real differences from messages that were still on the way.
        var differences = new List<Difference>();
        foreach (int quiet in new[] { 200, 800 })
        {
            var (official, rust, sent) = Play(scenario, quiet);
            foreach (var item in sent) coverage.Add(item);
            differences = Compare(scenario.Name, official, rust);
            if (quiet == 200)
            {
                Interlocked.Add(ref steps, official.Count);
                Interlocked.Add(ref lines, official.Sum(s => s.Seen.Count));
            }
            foreach (var difference in differences) foreach (var gap in gaps.Explain(difference)) used.Add(gap);
            differences.RemoveAll(d => !d.Exists);
            if (differences.Count == 0) break;
        }
        foreach (var difference in differences) failures.Add($"DIFFERENT {difference}");
    }
    catch (Exception e)
    {
        failures.Add($"BROKEN {scenario.Name}: {string.Join("\n", (e as AggregateException)?.Flatten().InnerExceptions.Select(i => $"{i}") ?? [$"{e}"])}");
    }
});

if (only == "")
{
    var required = Inventory.Required();
    var missing = required.Except(coverage).ToHashSet();
    foreach (var item in missing.Where(m => !gaps.Untested.ContainsKey(m)).Order()) failures.Add($"UNTESTED {item}: the official server accepts this and no scenario sends it");
    foreach (var item in gaps.Untested.Keys.Where(k => !missing.Contains(k))) failures.Add($"STALE untested {item}: remove it from gaps.txt");
    foreach (var gap in gaps.Differences.Except(used)) failures.Add($"STALE {gap.Side} {gap.Pattern}: nothing differs this way any more, remove it from gaps.txt");
    Console.WriteLine($"{required.Count - missing.Count} of {required.Count} kinds of message exercised, {gaps.Untested.Count} listed as untested");
}
foreach (var failure in failures.Order()) Console.WriteLine(failure);
Console.WriteLine($"{scenarios.Count} scenarios, {steps} steps, {lines} observations, {gaps.Differences.Count} listed differences, {failures.Count} failures, {clock.Elapsed.TotalSeconds:0} s");
return failures.IsEmpty ? 0 : 1;

(List<(string Step, List<string> Seen)>, List<(string Step, List<string> Seen)>, HashSet<string>) Play(Scenario scenario, int quiet)
{
    var sent = new[] { new HashSet<string>(), new HashSet<string>() };
    var runs = new[] { Kind.CSharp, Kind.Rust }.Select(kind => Task.Factory.StartNew(() =>
    {
        var directory = Path.Combine(work, $"{scenario.Name}-{quiet}-{kind}");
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
    }, TaskCreationOptions.LongRunning)).ToArray();
    Task.WaitAll(runs);
    return (runs[0].Result, runs[1].Result, sent[0]);
}

static List<Difference> Compare(string scenario, List<(string Step, List<string> Seen)> official, List<(string Step, List<string> Seen)> rust)
{
    if (!official.Select(s => s.Step).SequenceEqual(rust.Select(s => s.Step))) throw new InvalidOperationException("the servers led through different steps");
    return official.Zip(rust).Where(pair => !pair.First.Seen.SequenceEqual(pair.Second.Seen))
        .Select(pair => new Difference($"{scenario}/{pair.First.Step}", pair.First.Seen, pair.Second.Seen)).ToList();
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
