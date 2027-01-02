namespace Bench;

/// What happens in an instance. Numbers of people and distances are those of the occasion; how
/// often a client sends what is taken from the official client, see <see cref="Player"/>.
public sealed record Scenario(string Name, int Players, double Radius)
{
    /// People who stand together and talk.
    public int GroupSize { get; init; } = 5;
    /// Seconds in which nobody in a group speaks, on average.
    public double Pause { get; init; } = 0.8;
    /// Share of the people whose avatar also sends face tracking, and who carry a synced object.
    public double Face { get; init; } = 0.2;
    public double Holding { get; init; } = 0.1;
    /// Everybody cheers for four seconds, this often. Zero: never.
    public double CheerEvery { get; init; }
    /// People who leave and come back per minute.
    public double ChurnPerMinute { get; init; }
    public double ChatsPerMinute { get; init; } = 0.5;
    /// How many connect per second. Zero: all at once.
    public double JoinsPerSecond { get; init; } = 40;
    /// Nothing but the logins is measured.
    public bool OnlyLogins { get; init; }

    public static readonly Scenario[] All =
    [
        new("idle", 0, 0),
        new("friends", 8, 5) { GroupSize = 4 },
        new("hangout", 30, 12) { ChurnPerMinute = 2 },
        new("party", 80, 12) { CheerEvery = 30, ChurnPerMinute = 6 },
        new("event", 250, 40) { Pause = 8, Holding = 0.02, ChurnPerMinute = 15 },
        new("rush", 250, 40) { JoinsPerSecond = 0, OnlyLogins = true },
    ];

    /// One of the above, or `crowd-N`: like `event` and as dense, but with N people.
    public static Scenario Find(string name)
    {
        if (name.StartsWith("crowd-") && int.TryParse(name[6..], out int players) && players > 1)
            return All.First(s => s.Name == "event") with { Name = name, Players = players, Radius = 40 * Math.Sqrt(players / 250.0), ChurnPerMinute = 15 * players / 250.0 };
        return All.FirstOrDefault(s => s.Name == name) ?? throw new ArgumentException($"there is no scenario {name}");
    }
}

/// What one person does, in seconds since the first one arrived.
public sealed class Person
{
    public double Arrives;
    /// Walks, in order. Before the first one the person stands at its beginning.
    public readonly List<(double Start, double End, float X, float Z, float ToX, float ToZ, int ToGroup)> Walks = new();
    public readonly List<(double Start, double End)> Speeches = new(), Absences = new();
    public readonly List<double> Chats = new();
    public bool Face, Holding;
    /// How much the person moves while standing, and when in the rhythm.
    public float Liveliness, Phase;

    public (float X, float Z) At(double time, ref int walk)
    {
        while (walk + 1 < Walks.Count && time >= Walks[walk + 1].Start) walk++;
        var (start, end, x, z, toX, toZ, _) = Walks[walk];
        float done = (float)Math.Clamp((time - start) / Math.Max(1e-3, end - start), 0, 1);
        return (x + (toX - x) * done, z + (toZ - z) * done);
    }
}

/// What everybody in a scenario does. The same seed gives the same script, so that both servers have
/// to deal with the same people doing the same things at the same time.
public static class Script
{
    private const double WalkingSpeed = 2.5;

    public static Person[] Write(Scenario scenario, double seconds, int seed)
    {
        var random = new Random(seed);
        double Between(double from, double to) => from + random.NextDouble() * (to - from);
        (float X, float Z) InCircle(double radius)
        {
            double angle = Between(0, 2 * Math.PI), distance = radius * Math.Sqrt(random.NextDouble());
            return ((float)(Math.Cos(angle) * distance), (float)(Math.Sin(angle) * distance));
        }
        var groups = Enumerable.Range(0, Math.Max(1, (int)Math.Round(scenario.Players / (double)scenario.GroupSize))).Select(_ => InCircle(scenario.Radius)).ToArray();
        (float X, float Z) Beside(int group)
        {
            double angle = Between(0, 2 * Math.PI), distance = Between(0.6, 1.5);
            return (groups[group].X + (float)(Math.Cos(angle) * distance), groups[group].Z + (float)(Math.Sin(angle) * distance));
        }

        var people = new Person[scenario.Players];
        for (int i = 0; i < people.Length; i++)
        {
            var person = people[i] = new Person
            {
                Arrives = scenario.JoinsPerSecond > 0 ? i / scenario.JoinsPerSecond : 0,
                Face = random.NextDouble() < scenario.Face, Holding = random.NextDouble() < scenario.Holding,
                Liveliness = (float)Between(0.3, 1), Phase = (float)Between(0, 2 * Math.PI),
            };
            // People stay with a group for a while, then join another one.
            int group = i % groups.Length;
            var (x, z) = Beside(group);
            person.Walks.Add((0, 0, x, z, x, z, group));
            for (double time = Between(5, 90); time < seconds && groups.Length > 1; time += Between(20, 90))
            {
                group = (group + 1 + random.Next(groups.Length - 1)) % groups.Length;
                var (toX, toZ) = Beside(group);
                double takes = Math.Sqrt(Math.Pow(toX - x, 2) + Math.Pow(toZ - z, 2)) / WalkingSpeed;
                person.Walks.Add((time, time + takes, x, z, toX, toZ, group));
                (x, z) = (toX, toZ);
                time += takes;
            }
            if (scenario.ChatsPerMinute > 0)
                for (double time = Between(0, 60 / scenario.ChatsPerMinute); time < seconds; time += Between(0.5, 1.5) * 60 / scenario.ChatsPerMinute) person.Chats.Add(time);
        }

        // In each group one person speaks after the other, and now and then two at once.
        for (int group = 0; group < groups.Length; group++)
        {
            for (double time = Between(0, 3); time < seconds;)
            {
                var present = people.Where(p => p.Walks.Last(w => w.Start <= time).ToGroup == group).ToArray();
                double lasts = Between(1, 6);
                if (present.Length > 1)
                {
                    present[random.Next(present.Length)].Speeches.Add((time, time + lasts));
                    if (random.NextDouble() < 0.15) present[random.Next(present.Length)].Speeches.Add((time + lasts / 2, time + lasts));
                }
                time += lasts + Between(0.3, 1.7) * scenario.Pause;
            }
        }
        if (scenario.CheerEvery > 0)
            for (double time = scenario.CheerEvery / 2; time < seconds; time += scenario.CheerEvery)
                foreach (var person in people)
                    if (random.NextDouble() < 0.8) person.Speeches.Add((time + Between(0, 0.5), time + 4));
        foreach (var person in people) Merge(person.Speeches);

        if (scenario.ChurnPerMinute > 0)
        {
            double every = 60 / scenario.ChurnPerMinute;
            for (double time = people.Max(p => p.Arrives) + 5; time < seconds; time += every)
            {
                var person = people[random.Next(people.Length)];
                if (person.Absences.Count == 0 || person.Absences[^1].End + 10 < time) person.Absences.Add((time, time + 3));
            }
        }
        return people;
    }

    /// Puts speeches in order and joins those that overlap.
    private static void Merge(List<(double Start, double End)> speeches)
    {
        speeches.Sort();
        for (int i = 1; i < speeches.Count;)
        {
            if (speeches[i].Start > speeches[i - 1].End)
            {
                i++;
                continue;
            }
            speeches[i - 1] = (speeches[i - 1].Start, Math.Max(speeches[i - 1].End, speeches[i].End));
            speeches.RemoveAt(i);
        }
    }
}
