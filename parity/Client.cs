using System.Diagnostics;
using System.Text;
using Basis.Contrib.Auth.DecentralizedIds;
using Basis.Contrib.Auth.DecentralizedIds.Newtypes;
using Basis.Contrib.Crypto;
using Basis.Network.Core;
using Basis.Network.Core.Compression;
using BasisNetworkClient;
using K4os.Compression.LZ4;
using static BasisNetworkCore.Serializable.SerializableBasis;
using static SerializableBasis;

namespace Parity;

/// A player whose key, and therefore DID, is the same in every run.
public sealed class Identity
{
    public readonly PrivKey? Key;
    public readonly string Did;

    public Identity(byte seed)
    {
        Key = new PrivKey(Enumerable.Repeat(seed, Ed25519.PrivkeySize).ToArray());
        Did = DidKeyResolver.EncodePubkeyAsDid(Ed25519.ConvertPrivkeyToPubkey(Key)!).V;
    }

    private Identity(string did) => Did = did;

    /// Someone who names this DID without being able to sign for it.
    public Identity Impostor() => new(Did);

    /// The owner, who sets up the encryption but keeps the signature back.
    public Identity Hesitant() => new(Key!.V[0]) { Hesitates = true };
    public bool Hesitates { get; private init; }
}

/// One connection made with the official C# network client.
public sealed class Client
{
    public readonly string Name;
    public readonly Identity Identity;
    public readonly NetPeer Peer;
    public readonly bool OverIPv6;
    public bool LoggedIn { get; private set; }
    public bool Disconnected { get; private set; }
    /// Gave up because the server did not react to any request to connect.
    public bool Unanswered { get; private set; }

    /// What arrived since the last <see cref="Take"/>.
    private readonly List<(int Channel, string Text)> _received = new();
    /// Newest pose of each player as this client reconstructs it.
    public readonly SortedDictionary<int, string> Poses = new();
    private readonly Dictionary<(int Sender, int Quality), (byte Seq, byte[] Pose)> _keyframes = new();

    private readonly NetworkClient _network = new();
    private readonly Stopwatch _clock = Stopwatch.StartNew();
    private readonly HashSet<string> _coverage;
    private readonly Dictionary<ushort, BasisMessageDescriptor> _plugins = new();
    /// Names the server has given a number.
    private readonly Dictionary<int, string> _names = new();
    /// Reads plugin messages before they are recorded.
    public Action<string, byte[]>? OnPlugin;

    public Client(string name, Identity identity, int port, string password, HashSet<string> coverage, string platform = "WindowsPlayer", string host = "127.0.0.1")
    {
        Name = name;
        Identity = identity;
        _coverage = coverage;
        OverIPv6 = host.Contains(':');
        var ready = new ReadyMessage
        {
            playerMetaDataMessage = new ClientMetaDataMessage { playerDisplayName = name, playerUUID = identity.Did, playerPlatform = platform },
            clientAvatarChangeMessage = new ClientAvatarChangeMessage { loadMode = 1, byteArray = Encoding.UTF8.GetBytes("http://localhost/avatar"), ArmScale = 1, LegScale = 1, TorsoScale = 1 },
            localAvatarSyncMessage = new LocalAvatarSyncMessage { array = new byte[Pose.Size], DataQualityLevel = 3 },
        };
        var config = new Configuration { NetworkStackId = BasisNetworkStackRegistry.LiteNetLibId };
        Peer = _network.StartClient(host, port, ready, Encoding.UTF8.GetBytes(password), BasisNetworkApplication.DefaultCompanyName,
            BasisNetworkApplication.DefaultProductName, config, manualMode: true, attachHandlers: listener =>
            {
                listener.NetworkReceiveEvent += OnReceive;
                listener.PeerDisconnectedEvent += (_, info) =>
                {
                    Disconnected = true;
                    Unanswered = $"{info.Reason}" == "ConnectionFailed" && !LoggedIn;
                    var reason = info.AdditionalData is { IsNull: false } data ? data.GetRemainingBytes() : [];
                    _received.Add((-1, $"disconnected {info.Reason} {Text.Bytes(reason)}"));
                };
            });
    }

    public void Pump()
    {
        float elapsed = (float)_clock.Elapsed.TotalMilliseconds;
        _clock.Restart();
        Pump(elapsed);
    }

    /// `elapsed`: milliseconds since the last time.
    public void Pump(float elapsed)
    {
        _network.Update(elapsed);
        _network.Poll();
    }

    public void Leave()
    {
        _network.Disconnect();
        Disconnected = true;
        _received.Clear();
    }

    public void Send(byte channel, DeliveryMethod method, params object[] fields)
    {
        var payload = Payload.Of(fields);
        if (LoggedIn) Inventory.Note(_coverage, channel, payload);
        if (LoggedIn && channel is BasisNetworkCommons.SceneChannel or BasisNetworkCommons.DirectSceneServerChannel && payload.Length >= 4 && _names.TryGetValue(BitConverter.ToUInt16(payload), out var name))
            Inventory.NoteMedia(_coverage, name, payload);
        Peer.Send(payload, channel, method);
    }

    /// Sends a plugin message under the id this server gave it; nothing if it does not offer it.
    public void SendPlugin(string name, params object[] fields)
    {
        if (_plugins.FirstOrDefault(p => p.Value.Name == name) is { Value.Name: not null } plugin)
            Send(plugin.Value.Channel, BasisNetworkCommons.GetDeliveryForPluginChannel(plugin.Value.Channel), [plugin.Key, .. fields]);
    }

    /// Tells the server which plugin messages this client takes.
    public void Subscribe(params string[] names)
    {
        var ids = _plugins.Where(p => names.Contains(p.Value.Name)).Select(p => p.Key).Order().ToArray();
        Send(BasisNetworkCommons.RegistryControlChannel, DeliveryMethod.ReliableOrdered, [BasisNetworkCommons.RegistrySub_Subscribe, (ushort)ids.Length, .. ids.Cast<object>()]);
    }

    /// Sends a message about shared media; without recipients to everybody.
    public void Share(string name, ushort[] recipients, params object[] fields)
    {
        int index = _names.First(n => n.Value == name).Key;
        Send(BasisNetworkCommons.SceneChannel, DeliveryMethod.ReliableOrdered, [(ushort)index, (ushort)recipients.Length, .. recipients.Cast<object>(), .. fields]);
    }

    public int Pending => _received.Count;

    /// Channels whose messages say one thing about one object each. Where several objects change at
    /// once, both servers go through a hash table, so their order means nothing.
    private static readonly HashSet<int> Unordered =
    [
        BasisNetworkCommons.LoadResourceChannel, BasisNetworkCommons.UnloadResourceChannel, BasisNetworkCommons.ChangeCurrentOwnerRequestChannel,
        BasisNetworkCommons.ContentShareChannel, BasisNetworkCommons.CameraPIPStateChannel, BasisNetworkCommons.ModifyResourceChannel,
    ];

    /// Messages since the last call, grouped by channel. Order within a channel is kept; between
    /// channels neither server promises one.
    public List<string> Take()
    {
        var lines = _received.GroupBy(m => m.Channel).OrderBy(g => g.Key)
            .SelectMany(g => Unordered.Contains(g.Key) ? g.OrderBy(m => m.Text, StringComparer.Ordinal) : g.AsEnumerable())
            .Select(m => $"{Name} <- {m.Text}").ToList();
        _received.Clear();
        return lines;
    }

    private void OnReceive(NetPeer peer, NetPacketReader reader, byte channel, DeliveryMethod method)
    {
        try
        {
            switch (channel)
            {
                case BasisNetworkCommons.AuthIdentityChannel:
                    if (Identity.Key != null && BasisDIDAuthIdentityClient.RespondToChallenge(_network, Identity.Key, Identity.Did, reader, out var answer))
                    {
                        if (Identity.Hesitates) return;
                        Inventory.Note(_coverage, channel, answer.CopyData());
                        peer.Send(answer, channel, DeliveryMethod.ReliableOrdered);
                    }
                    return;
                case BasisNetworkCommons.metaDataChannel:
                    LoggedIn = true;
                    break;
            }
            var body = reader.GetRemainingBytes();
            if (ReadPoses(channel, body)) return;
            if (channel == BasisNetworkCommons.netIDAssignChannel)
            {
                var assigned = new NetDataReader(body);
                var name = assigned.GetString();
                _names[assigned.GetUShort()] = name;
            }
            if (channel >= BasisNetworkCommons.PluginReliableChannel && body.Length > 2 && _plugins.TryGetValue(BitConverter.ToUInt16(body), out var plugin)) OnPlugin?.Invoke(plugin.Name, body[2..]);
            foreach (var line in Describe(channel, Aliases.Resolve(body))) _received.Add((channel, $"{Inventory.ChannelName(channel)}/{method} {line}"));
        }
        finally
        {
            reader.Recycle();
        }
    }

    /// One line per message; compressed or unordered content is unpacked so only meaning counts.
    private IEnumerable<string> Describe(byte channel, byte[] body)
    {
        var reader = new NetDataReader(body);
        switch (channel)
        {
            case BasisNetworkCommons.RegistryControlChannel when reader.GetByte() == BasisNetworkCommons.RegistrySub_Supply:
                var supply = new BasisMessageSupply();
                supply.Deserialize(reader);
                // Ids of plugin messages are assigned at run time; clients look them up by name.
                foreach (var plugin in supply.Descriptors.Where(d => (d.Flags & (byte)BasisMessageFlags.Multiplexed) != 0)) _plugins[plugin.Id] = plugin;
                return supply.Descriptors.OrderBy(d => d.Name, StringComparer.Ordinal)
                    .Select(d => $"offers {d.Name} v{d.Version} channel={d.Channel} flags={d.Flags}");
            case BasisNetworkCommons.CreateRemotePlayersForNewPeerChannel:
                var batch = new ServerReadyBatchMessage();
                batch.Deserialize(reader);
                var players = new List<string>();
                var records = new NetDataReader(batch.Payload);
                while (records.AvailableBytes > 0)
                {
                    int start = records.Position;
                    int id = records.GetUShort();
                    var ready = new ReadyMessage();
                    ready.Deserialize(records);
                    players.Add($"player {id}: {Text.Bytes(batch.Payload[start..records.Position])}");
                }
                return players.Order(StringComparer.Ordinal);
            case BasisNetworkCommons.metaDataChannel:
                var about = new ServerMetaDataMessage();
                about.Deserialize(reader);
                var who = about.ClientMetaDataMessage;
                return about.GetPermissions().Order(StringComparer.Ordinal).Select(p => $"may {p}").Prepend(
                    $"{who.playerUUID} \"{who.playerDisplayName}\" {who.playerPlatform} interval={about.SyncInterval}x{about.BaseMultiplier}+{about.IncreaseRate}<{about.SlowestSendRate} limit={about.PeerLimit} "
                    + $"delta={about.UplinkDeltaEnabled} images={about.ImageShareEgressMegabitsPerSecond}/{about.ImagePickupRangeMeters} server={about.ServerUUID} bits={Convert.ToHexString(about.PermissionsBitset)} left={reader.AvailableBytes}");
            case BasisNetworkCommons.ChangeCurrentOwnerRequestChannel:
                var owned = new List<string>();
                while (reader.AvailableBytes > 0) owned.Add($"player {reader.GetUShort()} owns {reader.GetString()}");
                return owned;
            case BasisNetworkCommons.NetIDAssignsChannel:
                var ids = new List<string>();
                for (int count = reader.GetUShort(); count > 0; count--) ids.Add($"{reader.GetString()} = {reader.GetUShort()}");
                return ids.Order(StringComparer.Ordinal);
            case BasisNetworkCommons.AdminChannel when body.Length > 1 && body[0] == (byte)AdminRequestMode.GlobalGetProtectionSettings:
                reader.SkipBytes(1);
                BasisProtectionSettings.TryRead(reader, out var settings);
                return settings.Select(s => $"setting {s.Key} \"{s.Group}\" \"{s.Title}\" whole={s.WholeNumber} {s.Min}..{s.Max} = {s.Value} \"{s.Description}\"").Order(StringComparer.Ordinal);
            case BasisNetworkCommons.AdminChannel when body.Length > 1 && body[0] == (byte)AdminRequestMode.GetPermissions:
                reader.SkipBytes(1);
                string Names()
                {
                    var names = new string[reader.GetInt()];
                    for (int i = 0; i < names.Length; i++) names[i] = reader.GetString();
                    return string.Join(",", names.Order(StringComparer.Ordinal));
                }
                var rights = new List<string>();
                foreach (var kind in new[] { "group", "user" })
                    for (int count = reader.GetInt(); count > 0; count--) rights.Add($"{kind} {reader.GetString()} [{Names()}] [{Names()}]");
                return rights.Order(StringComparer.Ordinal);
            case >= BasisNetworkCommons.PluginReliableChannel when body.Length >= 2 && _plugins.TryGetValue(BitConverter.ToUInt16(body), out var known):
                return [$"{known.Name} {(known.Name == BasisContentKeyProtocol.MessageName ? KeyMessage(body[2..]) : Text.Bytes(body[2..]))}"];
            case BasisNetworkCommons.ServerStatisticsChannel:
                var figures = BasisNetworkServer.BasisNetworking.BasisNetworkStatistics.Snapshot.Decode(body);
                return [$"traffic in: {Channels(figures.PerIndex.Keys)} out: {Channels(figures.OutPerIndex.Keys)}"];
            case BasisNetworkCommons.DisconnectionChannel:
                return body.Chunk(2).Select(id => $"player {BitConverter.ToUInt16(id)} left");
            default:
                return [Text.Bytes(body)];
        }
    }

    /// How much was sent depends on timing, on which channels does not.
    private static string Channels(IEnumerable<byte> channels) => string.Join(",", channels.Order().Select(Inventory.ChannelName).Where(name => !name.Contains("Avatar")));

    /// Keys, nonces and what is sealed with them are random.
    private static string KeyMessage(byte[] body) => body[0] switch
    {
        BasisContentKeyProtocol.OpRequest => $"asked by {BitConverter.ToUInt16(body, 1)} #{BitConverter.ToUInt32(body, 3)} for {Convert.ToHexString(body, 7, 16)}",
        BasisContentKeyProtocol.OpGrant => $"granted by {BitConverter.ToUInt16(body, 1)} #{BitConverter.ToUInt32(body, 3)}: {Convert.ToHexString(body, 7, 16)}, {body.Length} bytes",
        _ => Text.Bytes(body),
    };

    // ---- avatar movement: servers may pick keyframes, deltas and bundles freely, so the pose the
    // ---- official codecs reconstruct is what gets compared.

    private bool ReadPoses(byte channel, byte[] body)
    {
        if (channel == BasisNetworkCommons.CompressedAvatarBundleChannel)
        {
            int size = body[1] | body[2] << 8;
            var raw = new byte[size];
            int got = (body[0] & 7) == 0 ? LZ4Codec.Decode(body, 3, body.Length - 3, raw, 0, size)
                : BasisAvatarBundleZstd.TryDecompress(body.AsSpan(3), raw, out int written) ? written : -1;
            var flat = new byte[BasisAvatarBundleCodec.MaxFlatSize(size)];
            if (got != size || !BasisAvatarBundleCodec.TryFlatten(raw, flat, out int length)) throw new InvalidDataException("unreadable avatar bundle");
            for (int at = 0; at + 3 <= length;)
            {
                int part = flat[at + 1] | flat[at + 2] << 8;
                ReadPoses(flat[at], flat[(at + 3)..(at + 3 + part)]);
                at += 3 + part;
            }
            return true;
        }
        if (channel == BasisNetworkCommons.DeltaAvatarChannel)
        {
            ReadDelta(new NetDataReader(body), body);
            return true;
        }
        bool large = channel is >= BasisNetworkCommons.PlayerAvatarVeryLowLargeChannel and <= BasisNetworkCommons.PlayerAvatarHighAdditionalLargeChannel;
        if (!large && channel is < BasisNetworkCommons.PlayerAvatarVeryLowChannel or > BasisNetworkCommons.PlayerAvatarHighAdditionalChannel && !large) return false;
        int index = channel - (large ? BasisNetworkCommons.PlayerAvatarVeryLowLargeChannel : BasisNetworkCommons.PlayerAvatarVeryLowChannel);
        var sync = new ServerSideSyncPlayerMessage();
        sync.Deserialize(new NetDataReader(body), (byte)(index / 2), index % 2 == 1, large);
        if (sync.avatarSerialization.array == null) throw new InvalidDataException($"unreadable avatar on {Inventory.ChannelName(channel)}");
        _keyframes[(sync.playerIdMessage.playerID, index / 2)] = (sync.sequence, sync.avatarSerialization.array);
        SetPose(sync.playerIdMessage.playerID, index / 2, sync.avatarSerialization);
        return true;
    }

    private void ReadDelta(NetDataReader reader, byte[] body)
    {
        byte header = reader.GetByte();
        if (BasisNetworkCommons.IsDeltaControlHeader(header)) return;
        int quality = BasisNetworkCommons.DeltaHeaderQuality(header);
        int sender = BasisNetworkCommons.DeltaHeaderLargeId(header) ? reader.GetUShort() : reader.GetByte();
        reader.SkipBytes(2);
        byte keyframe = reader.GetByte();
        if (!_keyframes.TryGetValue((sender, quality), out var known) || known.Seq != keyframe) return;
        var level = (BasisAvatarBitPacking.BitQuality)quality;
        int length = BasisAvatarDeltaCompression.DeltaBodyLength(body, reader.Position, reader.AvailableBytes, level);
        var pose = new byte[known.Pose.Length];
        if (length < 0 || !BasisAvatarDeltaCompression.TryApplyDelta(known.Pose, body, reader.Position, length, level, pose)) return;
        reader.SkipBytes(length);
        var message = new LocalAvatarSyncMessage { array = pose };
        if (BasisNetworkCommons.DeltaHeaderHasAdditionalData(header)) message.DeserializeAdditionalData(reader);
        SetPose(sender, quality, message);
    }

    private void SetPose(int sender, int quality, LocalAvatarSyncMessage message)
    {
        var extra = (message.AdditionalAvatarDatas ?? []).Take(message.AdditionalAvatarDataSize).Select(d => $" +{d.messageIndex}:{Convert.ToHexString(d.array)}");
        Poses[sender] = $"quality {quality} {Convert.ToHexString(message.array)}{string.Concat(extra)}";
    }
}

public static class Pose
{
    public static readonly int Size = BasisAvatarBitPacking.ConvertToSize(BasisAvatarBitPacking.BitQuality.High);

    /// A pose `meters` along x; `shape` fills the rotation bits.
    public static byte[] At(float meters, byte shape = 0)
    {
        var pose = new byte[Size];
        int mm = (int)MathF.Round(meters * 1000);
        (pose[0], pose[1], pose[2]) = ((byte)mm, (byte)(mm >> 8), (byte)(mm >> 16));
        for (int i = 9; i < 100; i++) pose[i] = (byte)(shape * i);
        return pose;
    }
}

public static class Payload
{
    public static byte[] Of(params object[] fields)
    {
        var writer = new NetDataWriter();
        foreach (var field in fields)
        {
            switch (field)
            {
                case byte v: writer.Put(v); break;
                case Enum v: writer.Put(Convert.ToByte(v)); break;
                case bool v: writer.Put(v); break;
                case ushort v: writer.Put(v); break;
                case int v: writer.Put(v); break;
                case uint v: writer.Put(v); break;
                case float v: writer.Put(v); break;
                case double v: writer.Put(v); break;
                case string v: writer.Put(v); break;
                case byte[] v: writer.Put(v); break;
                default: throw new ArgumentException($"{field.GetType()} has no wire form here");
            }
        }
        return writer.CopyData();
    }
}

public static class Text
{
    /// Hex, plus the readable part for people. What a server draws at random is masked.
    public static string Bytes(byte[] bytes)
    {
        var plain = System.Text.Encoding.Latin1.GetString(bytes);
        var masked = World.Mask(plain);
        if (masked != plain) return $"\"{new string(masked.Select(c => c is >= ' ' and < (char)127 ? c : '.').ToArray())}\"";
        var readable = new string(bytes.Select(b => b is >= 32 and < 127 ? (char)b : '.').ToArray());
        return $"{Convert.ToHexString(bytes)} \"{readable}\"";
    }
}
