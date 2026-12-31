using System.Security.Cryptography;
using System.Text;

namespace Parity;

/// What the official server did in every scenario, in official.txt. It always does the same, so it
/// only has to run again when the scenarios or its version change.
public static class Recording
{
    /// What decides how the official server is treated and what is seen of it.
    private static readonly string[] Sources = ["upstream.txt", "Scenarios.cs", "MoreScenarios.cs", "World.cs", "Client.cs", "Relay.cs"];

    private static string Fingerprint(string folder)
    {
        var all = string.Concat(Sources.Select(name => File.ReadAllText(Path.Combine(folder, name)).ReplaceLineEndings("\n")));
        return Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(all)));
    }

    public static void Save(string path, string folder, IEnumerable<KeyValuePair<string, List<(string Step, List<string> Seen)>>> scenarios)
    {
        var text = new StringBuilder($"{Fingerprint(folder)}\n");
        foreach (var (name, steps) in scenarios.OrderBy(s => s.Key, StringComparer.Ordinal))
        {
            text.Append($"# {name}\n");
            foreach (var (step, seen) in steps)
            {
                text.Append($"= {step}\n");
                foreach (var line in seen) text.Append($"  {Short(line)}\n");
            }
        }
        File.WriteAllText(path, text.ToString());
    }

    public static Dictionary<string, List<(string Step, List<string> Seen)>> Load(string path, string folder)
    {
        var lines = File.ReadAllText(path).ReplaceLineEndings("\n").TrimEnd('\n').Split('\n');
        if (lines[0] != Fingerprint(folder)) throw new InvalidDataException($"{Path.GetFileName(path)} is out of date: the scenarios or the official version have changed. Run parity/run.py --record.");
        var scenarios = new Dictionary<string, List<(string Step, List<string> Seen)>>();
        List<(string Step, List<string> Seen)> steps = [];
        foreach (var line in lines.Skip(1))
        {
            if (line.StartsWith("# ")) scenarios.Add(line[2..], steps = []);
            else if (line.StartsWith("= ")) steps.Add((line[2..], []));
            else steps[^1].Seen.Add(line[2..]);
        }
        return scenarios;
    }

    /// One line of the file. Of long ones, a hash stands for the end.
    public static string Short(string line)
    {
        line = line.Replace("\r", "\\r").Replace("\n", "\\n");
        return line.Length <= 300 ? line : $"{line[..200]}... {line.Length} characters, {Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(line)))[..32]}";
    }
}
