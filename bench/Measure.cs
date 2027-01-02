using System.Diagnostics;
using System.Numerics;

namespace Bench;

/// Microseconds since this program started. Everybody in the crowd shares this clock, so the time a
/// message takes from one player to another can be read off it.
public static class Clock
{
    private static readonly long Start = Stopwatch.GetTimestamp();

    public static long Now => (long)((Stopwatch.GetTimestamp() - Start) * (1e6 / Stopwatch.Frequency));
}

/// Counts durations. What it says later is at most 1/32 off, whatever the size of the duration.
public sealed class Histogram
{
    private const int Detail = 5;
    private readonly long[] _counts = new long[64 << Detail];

    public long Count { get; private set; }
    public long Max { get; private set; }

    public void Add(long microseconds)
    {
        ulong value = (ulong)Math.Max(0, microseconds);
        _counts[Index(value)]++;
        Count++;
        Max = Math.Max(Max, (long)value);
    }

    public void Add(Histogram other)
    {
        for (int i = 0; i < _counts.Length; i++) _counts[i] += other._counts[i];
        Count += other.Count;
        Max = Math.Max(Max, other.Max);
    }

    /// Milliseconds that this share of the durations does not exceed; nothing if there are none.
    public double? Percentile(double share)
    {
        if (Count == 0) return null;
        long left = Math.Max(1, (long)Math.Ceiling(Count * share));
        for (int i = 0; i < _counts.Length; i++)
        {
            left -= _counts[i];
            if (left <= 0) return Math.Min(Top(i), Max) / 1000.0;
        }
        return Max / 1000.0;
    }

    /// Values below 64 have a place of their own; above, each doubling has 32 places.
    private static int Index(ulong value)
    {
        int shift = Math.Max(0, BitOperations.Log2(value | 1) - Detail);
        return (shift << Detail) + (int)(value >> shift);
    }

    /// The largest value with this index.
    private static long Top(int index)
    {
        int shift = Math.Max(0, (index >> Detail) - 1);
        long part = index - ((long)shift << Detail);
        return ((part + 1) << shift) - 1;
    }

    public static void Check()
    {
        long previous = -1;
        for (int i = 0; i < 40 << Detail; i++)
        {
            long top = Top(i);
            if (top <= previous || Index((ulong)top) != i || Index((ulong)previous + 1) != i) throw new InvalidOperationException($"histogram: place {i} ends at {top}, the one before at {previous}");
            if (i >= 64 && (top - previous) * 32 > top) throw new InvalidOperationException($"histogram: place {i} is too wide");
            previous = top;
        }
        var all = new Histogram();
        for (int i = 1; i <= 100_000; i++) all.Add(i);
        foreach (var (share, expected) in new[] { (0.5, 50.0), (0.99, 99.0), (1.0, 100.0) })
            if (Math.Abs(all.Percentile(share)!.Value / expected - 1) > 1 / 32.0) throw new InvalidOperationException($"histogram: {share} is {all.Percentile(share)}, not {expected}");
    }
}

/// Messages of one kind that should have arrived, and those that did.
public sealed class Deliveries
{
    public long Expected, Arrived;
    public readonly Histogram Delay = new();

    public void Add(Deliveries other)
    {
        Expected += other.Expected;
        Arrived += other.Arrived;
        Delay.Add(other.Delay);
    }

    public double? Share => Expected == 0 ? null : 100.0 * Arrived / Expected;
}

/// What the players one thread looks after have seen. Every thread has its own.
public sealed class Seen
{
    public readonly Deliveries Voice = new(), Objects = new(), Chat = new();
    /// From the wish to come in to being told that one is in.
    public readonly Histogram Login = new();
    /// From the wish to come in to knowing of everybody else.
    public readonly Histogram Complete = new();
    /// How old the pose is in which a player within ten metres is shown, looked at now and then.
    public readonly Histogram NearAge = new();
    /// By distance, see <see cref="Player.Band"/>: poses that arrived, those the settings of the
    /// server promise, and for how long there was somebody at that distance.
    public readonly double[] Poses = new double[4], Promised = new double[4], PairSeconds = new double[4];
    /// Messages with a content nobody sent, by what is wrong with them.
    public readonly Dictionary<string, long> Wrong = new();
    /// Attempts to connect that came to nothing, and connections that ended although nobody left.
    public long FailedLogins, Lost;
    /// Between two looks of this thread at the same player.
    public readonly Histogram Turns = new();

    public void Add(Seen other)
    {
        Voice.Add(other.Voice);
        Objects.Add(other.Objects);
        Chat.Add(other.Chat);
        Login.Add(other.Login);
        Complete.Add(other.Complete);
        NearAge.Add(other.NearAge);
        Turns.Add(other.Turns);
        for (int i = 0; i < 4; i++)
        {
            Poses[i] += other.Poses[i];
            Promised[i] += other.Promised[i];
            PairSeconds[i] += other.PairSeconds[i];
        }
        foreach (var (what, count) in other.Wrong) Wrong[what] = Wrong.GetValueOrDefault(what) + count;
        FailedLogins += other.FailedLogins;
        Lost += other.Lost;
    }
}
