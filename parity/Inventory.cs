using System.Reflection;
using Basis.Network.Core;
using static BasisNetworkCore.Serializable.SerializableBasis;
using static SerializableBasis;

namespace Parity;

/// Everything a client can ask of the official server, read from its own assemblies. A channel,
/// admin request or event added upstream shows up here without anyone editing this repository.
public static class Inventory
{
    private static readonly Dictionary<byte, string> Channels = Constants<byte>(typeof(BasisNetworkCommons), "", "Channel")
        .GroupBy(c => c.Value).ToDictionary(g => g.Key, g => g.First().Name);
    private static readonly Dictionary<ushort, string> Plugins = BasisServerMessageRegistry.BuildSupply()
        .Where(d => (d.Flags & (byte)BasisMessageFlags.Multiplexed) != 0).ToDictionary(d => d.Id, d => d.Name);

    /// Values of the leading byte on channels that carry several kinds of message.
    private static readonly Dictionary<byte, Dictionary<byte, string>> Kinds = new()
    {
        [BasisNetworkCommons.AdminChannel] = Members<AdminRequestMode>(),
        [BasisNetworkCommons.EventsChannel] = Prefixed("EventType_"),
        [BasisNetworkCommons.P2PChannel] = Prefixed("P2PSub_"),
        [BasisNetworkCommons.ContentShareChannel] = Prefixed("ContentShareSub_"),
        [BasisNetworkCommons.AvatarChangeMessageChannel] = Prefixed("AvatarChangeKind"),
        [BasisNetworkCommons.RegistryControlChannel] = Prefixed("RegistrySub_"),
        [BasisNetworkCommons.StorageChannel] = Members<BasisStorageOp>(),
    };

    public static string ChannelName(byte channel) => Channels.GetValueOrDefault(channel, $"channel {channel}");

    public static SortedSet<string> Required()
    {
        var all = new SortedSet<string>(StringComparer.Ordinal);
        for (int channel = 0; channel < BasisNetworkCommons.TotalChannels; channel++)
            if (BasisServerMessageRegistry.ResolveCore((byte)channel) != null) all.Add(ChannelName((byte)channel));
        foreach (var (channel, kinds) in Kinds)
            foreach (var kind in kinds.Values) all.Add($"{ChannelName(channel)} {kind}");
        foreach (var name in Plugins.Values) all.Add($"plugin {name}");
        foreach (var type in Enum.GetNames<ContentShareType>()) all.Add($"share {type}");
        foreach (var op in Prefixed("JiggleGrabOp_").Values) all.Add($"jiggle {op}");
        foreach (var op in Prefixed("CameraPuckShareOp_").Values) all.Add($"puck {op}");
        foreach (var op in ModifyOps.Values) all.Add($"modify {op}");
        foreach (var strategy in Strategies.Values) all.Add($"load {strategy}");
        return all;
    }

    /// Records what an actual message exercises. Coverage cannot be claimed any other way.
    public static void Note(HashSet<string> coverage, byte channel, byte[] payload)
    {
        coverage.Add(ChannelName(channel));
        var reader = new NetDataReader(payload);
        if (Kinds.TryGetValue(channel, out var kinds) && payload.Length > 0 && kinds.TryGetValue(payload[0], out var kind))
            coverage.Add($"{ChannelName(channel)} {kind}");
        try
        {
            switch (channel)
            {
                case BasisNetworkCommons.EventsChannel when payload[0] == BasisNetworkCommons.EventType_JiggleGrab:
                    coverage.Add($"jiggle {Prefixed("JiggleGrabOp_")[payload[1]]}");
                    break;
                case BasisNetworkCommons.EventsChannel when payload[0] == BasisNetworkCommons.EventType_CameraPuckShare:
                    coverage.Add($"puck {Prefixed("CameraPuckShareOp_")[payload[1]]}");
                    break;
                case BasisNetworkCommons.ContentShareChannel when payload[0] == BasisNetworkCommons.ContentShareSub_Drop:
                    reader.SkipBytes(1);
                    var share = new ContentShareMessage();
                    share.Deserialize(reader);
                    if (Enum.IsDefined(share.ContentType)) coverage.Add($"share {share.ContentType}");
                    break;
                case BasisNetworkCommons.ModifyResourceChannel:
                    var modify = new ModifyResource();
                    modify.Deserialize(reader);
                    coverage.Add($"modify {ModifyOps[modify.Op]}");
                    break;
                case BasisNetworkCommons.LoadResourceChannel:
                    var load = new LocalLoadResource();
                    load.Deserialize(reader);
                    if (Strategies.TryGetValue(load.LoadStrategy, out var strategy)) coverage.Add($"load {strategy}");
                    break;
                case >= BasisNetworkCommons.PluginReliableChannel when Plugins.TryGetValue(BitConverter.ToUInt16(payload), out var plugin):
                    coverage.Add($"plugin {plugin}");
                    break;
            }
        }
        catch (Exception e) when (e is ArgumentException or InvalidOperationException or IndexOutOfRangeException or KeyNotFoundException)
        {
            // Deliberately malformed messages exercise the channel, not a particular kind.
        }
    }

    private static readonly Dictionary<byte, string> ModifyOps = Constants<byte>(typeof(ModifyResource), "Op", "").ToDictionary(c => c.Value, c => c.Name);
    private static readonly Dictionary<byte, string> Strategies = Constants<byte>(typeof(BasisPredownloadProtocol), "Strategy", "")
        .Append((Name: "StrategyImmediate", Value: (byte)0)).Append((Name: "StrategyPredownload", Value: (byte)3)).ToDictionary(c => c.Value, c => c.Name);

    private static Dictionary<byte, string> Members<T>() where T : struct, Enum =>
        Enum.GetValues<T>().ToDictionary(v => Convert.ToByte(v), v => v.ToString());

    private static Dictionary<byte, string> Prefixed(string prefix) =>
        Constants<byte>(typeof(BasisNetworkCommons), prefix, "").ToDictionary(c => c.Value, c => c.Name);

    private static IEnumerable<(string Name, T Value)> Constants<T>(Type type, string prefix, string suffix) =>
        type.GetFields(BindingFlags.Public | BindingFlags.Static)
            .Where(f => f.IsLiteral && f.FieldType == typeof(T) && f.Name.StartsWith(prefix) && f.Name.EndsWith(suffix))
            .Select(f => (f.Name, (T)f.GetRawConstantValue()!));
}
