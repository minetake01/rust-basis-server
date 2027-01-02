using System.Numerics;
using System.Text;
using Basis.Contrib.Auth.DecentralizedIds;
using Basis.Contrib.Crypto;
using Basis.Network.Core;
using Basis.Network.Core.Compression;
using BasisNetworkClient;
using K4os.Compression.LZ4;
using static Basis.Network.Core.Serializable.SerializableBasis;
using static SerializableBasis;
using N = Basis.Network.Core.BasisNetworkCommons;
using Quality = Basis.Network.Core.Compression.BasisAvatarBitPacking.BitQuality;

namespace Bench;

/// What a player has sent lately: when, and who should get it. Others read it when it arrives.
public sealed class Outbox
{
    private const int Size = 1024;
    private readonly (uint Number, long SentAt, ulong[] For)[] _sent = new (uint, long, ulong[])[Size];
    public uint Last { get; private set; }

    public uint Add(long now, ulong[] listeners)
    {
        _sent[(Last + 1) % Size] = (Last + 1, now, listeners);
        return ++Last;
    }

    public bool Find(uint number, out long sentAt, out ulong[] listeners)
    {
        (uint known, sentAt, listeners) = _sent[number % Size];
        return known == number && number != 0;
    }
}

/// What all players share.
public sealed class Stage(Scenario scenario, string host, int port, string password, double warmUp, double seconds)
{
    public readonly Scenario Scenario = scenario;
    public readonly string Host = host;
    public readonly int Port = port;
    public readonly byte[] Password = Encoding.UTF8.GetBytes(password);
    public Player[] Players = [];
    /// The player behind each number the server has given out.
    public readonly Player?[] ById = new Player?[65536];
    public long Start;
    public double MeasureFrom => (Scenario.JoinsPerSecond > 0 ? Scenario.Players / Scenario.JoinsPerSecond : 0) + warmUp;
    public double MeasureTo => MeasureFrom + seconds;

    public double Time(long now) => (now - Start) / 1e6;
    public bool Counts(long at) => Time(at) is var time && !Scenario.OnlyLogins && time >= MeasureFrom && time < MeasureTo;
}

/// One connection made with the official C# network client. What it sends, and how often, follows the
/// Unity client: BasisTransmissionResults, BasisNetworkAvatarCompressor, BasisAudioTransmission and
/// BasisSyncedObject in com.basis.framework.
public sealed class Player
{
    private const long Second = 1_000_000, Millisecond = 1000;
    private const long VoiceFrame = 20 * Millisecond, KeyframeEvery = 500 * Millisecond, LookEvery = 100 * Millisecond, ListEvery = 200 * Millisecond, ObjectEvery = 50 * Millisecond;
    private const float MicrophoneRange = 25;
    /// Kinds of content, the first byte of everything that is sent for somebody to check.
    private const byte VoiceKind = 0xA1, ObjectKind = 0xA2;
    /// The number under which the client sends the state of objects, see BasisSyncBatchCollector.
    private const ushort ObjectIndex = ushort.MaxValue;
    private static readonly int PoseSize = BasisAvatarBitPacking.ConvertToSize(Quality.High);

    private readonly Stage _stage;
    private readonly Seen _seen;
    private readonly Person _person;
    private readonly int _index;
    private readonly PrivKey _key;
    private readonly string _did;
    /// Whether this player looks at the poses it gets. To do so for all would take too much time.
    private readonly bool _watches;

    public volatile bool Settled;
    private volatile bool _loggedIn;
    private volatile bool _ended;
    private NetworkClient? _network;
    private NetPeer? _peer;
    public ushort Id { get; private set; }
    public volatile float X, Z;
    private long _wished, _loggedInAt;
    private bool _wishCounts;
    private int _known, _toKnow;
    private bool _complete;

    private int _walk, _speech, _absence, _chat;
    private long _nextPose, _nextLook, _nextList, _nextVoice, _nextObject, _nextObjectKeyframe, _lastKeyframe;
    private long _poseInterval = 50 * Millisecond;

    public readonly Outbox Voice = new(), Objects = new(), Chats = new();
    /// Poses by their number, which is part of them.
    private readonly (long SentAt, long Place)[] _poses = new (long, long)[1024];
    private uint _pose;
    private readonly byte[] _current = new byte[PoseSize], _keyframe = new byte[PoseSize], _delta = new byte[BasisAvatarDeltaCompression.MaxDeltaSize(Quality.High)];
    private byte _sequence, _keyframeSequence, _voiceSequence, _silence;
    private volatile bool _keyframeWanted = true;
    private readonly NetDataWriter _writer = new();

    private readonly long[] _listedSince;
    private ushort[] _listed = [];
    private readonly Dictionary<ushort, Other> _others = new();

    /// What a watcher knows of somebody else.
    private sealed class Other
    {
        public readonly (byte Sequence, byte[] Pose)?[] Keyframes = new (byte, byte[])?[4];
        public long ShownSince, Asked = -Second;
    }

    public Player(Stage stage, int index, Person person, Seen seen, int watchEvery)
    {
        (_stage, _index, _person, _seen) = (stage, index, person, seen);
        _watches = index % watchEvery == 0;
        _listedSince = new long[stage.Scenario.Players];
        // The same key for everybody in every run.
        var secret = new byte[Ed25519.PrivkeySize];
        BitConverter.TryWriteBytes(secret, index + 1);
        _key = new PrivKey(secret);
        _did = DidKeyResolver.EncodePubkeyAsDid(Ed25519.ConvertPrivkeyToPubkey(_key)!).V;
        (X, Z) = person.At(0, ref _walk);
    }

    public bool Complete => _complete;
    /// Wants to be in, and has been waiting for more than five seconds.
    public bool Waits(long now) => _wished > 0 && !_loggedIn && now - _wished > 5 * Second;
    public (long Bytes, long Packets) Received => _network?.client?.LiteNetLibManager()?.Statistics is { } s ? (s.BytesReceived + _before.Bytes, s.PacketsReceived + _before.Packets) : _before;
    private (long Bytes, long Packets) _before;

    // ---- what happens in one turn

    public void Turn(long now, float milliseconds)
    {
        double time = _stage.Time(now);
        if (_absence < _person.Absences.Count && time >= _person.Absences[_absence].Start - 1)
        {
            var (from, to) = _person.Absences[_absence];
            Settled = false;
            if (time >= from && time < to)
            {
                if (_network != null) Leave();
                // Away on purpose, not waiting to come in.
                _wished = 0;
                return;
            }
            if (time >= to)
            {
                _absence++;
                _wished = 0;
            }
        }
        if (_network == null)
        {
            if (time < _person.Arrives) return;
            Connect(now);
        }
        _network!.Poll();
        _network.Update(milliseconds);
        if (_ended)
        {
            if (_loggedIn) _seen.Lost++;
            else _seen.FailedLogins++;
            bool again = !_loggedIn;
            Leave();
            if (!again) _wished = 0;
            return;
        }
        if (!_loggedIn) return;
        if (!Settled && now - _loggedInAt > 2 * Second && !(_absence < _person.Absences.Count && time >= _person.Absences[_absence].Start - 1)) Settled = true;
        if (!_complete && _known >= _toKnow)
        {
            _complete = true;
            if (_wishCounts) _seen.Complete.Add(now - _wished);
        }
        Act(now, time);
    }

    private void Act(long now, double time)
    {
        if (now >= _nextList)
        {
            _nextList = now + ListEvery;
            UpdateSurroundings(now);
        }
        if (now >= _nextPose)
        {
            _nextPose = Next(_nextPose, _poseInterval, now);
            (X, Z) = _person.At(time, ref _walk);
            SendPose(now, time);
        }
        while (_speech < _person.Speeches.Count && time >= _person.Speeches[_speech].End) _speech++;
        bool speaks = _speech < _person.Speeches.Count && time >= _person.Speeches[_speech].Start;
        // Frames that are late are sent all at once, as the microphone hands them over.
        for (int most = 5; now >= _nextVoice && most > 0; most--)
        {
            _nextVoice = Next(_nextVoice, VoiceFrame, now);
            if (speaks && _listed.Length > 0) Speak(now);
            else if (_silence < byte.MaxValue) _silence++;
        }
        if (_person.Holding && now >= _nextObject)
        {
            _nextObject = Next(_nextObject, ObjectEvery, now);
            bool keyframe = now >= _nextObjectKeyframe;
            if (keyframe) _nextObjectKeyframe = now + KeyframeEvery;
            _writer.Reset();
            _writer.Put(ObjectIndex);
            _writer.Put((ushort)0);
            PutContent(ObjectKind, Note(Objects, now, _seen.Objects, Everybody()), 28);
            _peer!.Send(_writer, N.SceneChannel, keyframe ? DeliveryMethod.ReliableOrdered : DeliveryMethod.Unreliable);
        }
        if (_chat < _person.Chats.Count && time >= _person.Chats[_chat])
        {
            while (_chat < _person.Chats.Count && time >= _person.Chats[_chat]) _chat++;
            var text = Encoding.UTF8.GetBytes($"{Spell((uint)_index)} {Spell(Note(Chats, now, _seen.Chat, Everybody()))} see you all at the next world");
            _writer.Reset();
            _writer.Put((ushort)text.Length);
            _writer.Put(text);
            _writer.Put(true);
            _peer!.Send(_writer, N.ChatChannel, DeliveryMethod.ReliableOrdered);
        }
        if (_watches && now >= _nextLook)
        {
            // A late look counts for the time since the last one.
            double passed = _nextLook == 0 ? 0 : (now - _nextLook + LookEvery) / 1e6;
            _nextLook = now + LookEvery;
            if (Settled && _stage.Counts(now)) LookAround(now, passed);
        }
    }

    /// Keeps the rhythm, unless it is lost altogether.
    private static long Next(long due, long interval, long now) => now - due > 5 * interval ? now + interval : due + interval;

    // ---- coming and going

    private void Connect(long now)
    {
        if (_wished == 0)
        {
            _wished = now;
            _wishCounts = _stage.Scenario.OnlyLogins || _stage.Counts(now);
            _toKnow = _stage.Scenario.OnlyLogins ? _stage.Players.Length - 1 : _stage.Players.Count(p => p.Settled);
        }
        (_ended, _loggedIn, _complete, _known) = (false, false, false, 0);
        _others.Clear();
        WritePose(now, _stage.Time(now));
        var ready = new ReadyMessage
        {
            playerMetaDataMessage = new ClientMetaDataMessage { playerDisplayName = $"Player {_index}", playerUUID = _did, playerPlatform = _index % 3 == 0 ? "Android" : "WindowsPlayer" },
            clientAvatarChangeMessage = new ClientAvatarChangeMessage { loadMode = 0, byteArray = Encoding.UTF8.GetBytes($"https://cdn.example.org/avatars/{_index % 40:x8}-5f1e-4a53-9c1b.BEE#a1b2c3d4e5f60718"), ArmScale = 1, LegScale = 1, TorsoScale = 1 },
            localAvatarSyncMessage = new LocalAvatarSyncMessage { array = _current.ToArray(), DataQualityLevel = (byte)Quality.High },
        };
        _network = new NetworkClient();
        _peer = _network.StartClient(_stage.Host, _stage.Port, ready, _stage.Password, BasisNetworkApplication.DefaultCompanyName, BasisNetworkApplication.DefaultProductName,
            new Configuration { NetworkStackId = BasisNetworkStackRegistry.LiteNetLibId, EnableStatistics = true }, manualMode: true, attachHandlers: listener =>
            {
                listener.NetworkReceiveEvent += OnReceive;
                listener.PeerDisconnectedEvent += (_, _) => _ended = true;
            });
    }

    public void Leave()
    {
        _before = Received;
        if (_loggedIn && _stage.ById[Id] == this) _stage.ById[Id] = null;
        _network?.NotifyServerOfDeparture();
        _network?.Shutdown();
        _network = null;
        (_loggedIn, Settled, _keyframeWanted) = (false, false, true);
        _listed = [];
        Array.Clear(_listedSince);
    }

    private void LoggedIn()
    {
        _loggedInAt = Clock.Now;
        if (_wishCounts) _seen.Login.Add(_loggedInAt - _wished);
        Id = (ushort)_peer!.RemoteId;
        _stage.ById[Id] = this;
        _nextPose = _nextList = _nextVoice = _nextObject = _loggedInAt;
        _nextLook = 0;
        _loggedIn = true;
    }

    // ---- sending

    /// Who is near enough to hear this player, and how often others need its pose.
    private void UpdateSurroundings(long now)
    {
        float nearest = float.MaxValue;
        var hear = new List<ushort>();
        int highest = 0, present = 0;
        foreach (var other in _stage.Players)
        {
            if (other == this) continue;
            bool listed = false;
            if (other._loggedIn)
            {
                float distance = Distance(other);
                nearest = Math.Min(nearest, distance);
                highest = Math.Max(highest, other.Id);
                present++;
                listed = distance <= MicrophoneRange;
            }
            if (listed) hear.Add(other.Id);
            _listedSince[other._index] = !listed ? 0 : _listedSince[other._index] == 0 ? now : _listedSince[other._index];
        }
        if (present > 0) _poseInterval = Math.Clamp((long)(50 * Millisecond * (1 + nearest * nearest * 0.005)), 50 * Millisecond, 2550 * Millisecond);
        hear.Sort();
        if (hear.Count == _listed.Length && hear.SequenceEqual(_listed)) return;
        _listed = [.. hear];
        // The shortest of the three ways to say it, as the client does.
        int list = (hear.Count <= 255 ? 1 : 2) + 2 * hear.Count, without = (present - hear.Count <= 255 ? 1 : 2) + 2 * (present - hear.Count), bits = 3 + highest / 8;
        _writer.Reset();
        if (bits <= list && bits <= without)
        {
            var field = new byte[highest / 8 + 1];
            foreach (var id in hear) field[id / 8] |= (byte)(1 << id % 8);
            _writer.Put((ushort)field.Length);
            _writer.Put(field);
            _peer!.Send(_writer, N.AudioRecipientsBitfieldChannel, DeliveryMethod.ReliableOrdered);
            return;
        }
        var ids = without < list ? _stage.Players.Where(p => p != this && p._loggedIn && hear.BinarySearch(p.Id) < 0).Select(p => p.Id).ToList() : hear;
        bool large = ids.Count > 255;
        if (large) _writer.Put((ushort)ids.Count);
        else _writer.Put((byte)ids.Count);
        foreach (var id in ids) _writer.Put(id);
        _peer!.Send(_writer, ids == hear ? large ? N.AudioRecipientsLargeChannel : N.AudioRecipientsChannel
            : large ? N.AudioRecipientsInvertedLargeChannel : N.AudioRecipientsInvertedChannel, DeliveryMethod.ReliableOrdered);
    }

    private void Speak(long now)
    {
        // Somebody who has just come into range may be missed while the server does not know yet.
        var listeners = Choose(p => p.Settled && _listedSince[p._index] is > 0 and var since && now - since > Second);
        uint number = Note(Voice, now, _seen.Voice, listeners);
        _writer.Reset();
        _writer.Put(_voiceSequence++);
        _writer.Put(_silence);
        _silence = 0;
        // 32 kbit/s are 80 bytes for each 20 ms on average, as Opus encodes speech.
        PutContent(VoiceKind, number, 60 + (int)(number * 2654435761 >> 16) % 41);
        _peer!.Send(_writer, N.VoiceChannel, DeliveryMethod.Unreliable);
    }

    private ulong[] Everybody() => Choose(p => p.Settled);

    private ulong[] Choose(Func<Player, bool> choice)
    {
        var chosen = new ulong[_stage.Players.Length / 64 + 1];
        if (Settled) foreach (var other in _stage.Players) if (other != this && choice(other)) chosen[other._index / 64] |= 1ul << other._index;
        return chosen;
    }

    private uint Note(Outbox outbox, long now, Deliveries deliveries, ulong[] listeners)
    {
        if (_stage.Counts(now)) deliveries.Expected += listeners.Sum(l => (long)BitOperations.PopCount(l));
        return outbox.Add(now, listeners);
    }

    /// [kind][player:2][number:4] and bytes that follow from them.
    private void PutContent(byte kind, uint number, int length)
    {
        _writer.Put(kind);
        _writer.Put((ushort)_index);
        _writer.Put(number);
        for (int i = 7; i < length; i++) _writer.Put(Filling(number, i));
    }

    private static byte Filling(uint number, int i) => (byte)((number + (uint)i) * 2654435761 >> 24);

    /// Numbers in letters that make no word. As digits, 455 would be censored: it reads "ass".
    private const string Letters = "bdghjlmqvz";

    private static string Spell(uint number) => string.Concat(number.ToString().Select(digit => Letters[digit - '0']));

    private static uint? Unspell(string word) => uint.TryParse(string.Concat(word.Select(letter => Letters.IndexOf(letter))), out uint number) ? number : null;

    private void SendPose(long now, double time)
    {
        WritePose(now, time);
        bool keyframe = _keyframeWanted || now - _lastKeyframe >= KeyframeEvery;
        int length = keyframe ? -1 : BasisAvatarDeltaCompression.BuildDelta(_keyframe, _current, Quality.High, _delta, 0);
        keyframe |= length < 0 || length >= PoseSize;
        var extra = new LocalAvatarSyncMessage { array = _current, DataQualityLevel = (byte)Quality.High };
        if (_person.Face)
        {
            // Face tracking: a header, and the expressions that have changed.
            var face = new byte[40];
            (face[0], face[1]) = (16, 1);
            for (int i = 2; i < face.Length; i++) face[i] = (byte)(128 + 90 * Math.Sin(time * (1 + i % 5) + i));
            extra.AdditionalAvatarDatas = [new AdditionalAvatarData { messageIndex = 1, array = face }];
        }
        byte sequence = _sequence++;
        _writer.Reset();
        if (!keyframe)
        {
            _writer.Put(N.BuildDeltaHeader((int)Quality.High, _person.Face, false));
            _writer.Put(sequence);
            _writer.Put(_keyframeSequence);
            _writer.Put(_delta, 0, length);
            extra.SerializeAdditionalOnly(_writer);
            _peer!.Send(_writer, N.DeltaAvatarChannel, DeliveryMethod.Unreliable);
            return;
        }
        (_keyframeWanted, _lastKeyframe, _keyframeSequence) = (false, now, sequence);
        _current.CopyTo(_keyframe, 0);
        _writer.Put(sequence);
        extra.SerializeForChannel(_writer, Quality.High);
        _peer!.Send(_writer, N.GetPlayerAvatarChannelForQuality((int)Quality.High, _person.Face), DeliveryMethod.Unreliable);
    }

    /// Where the number of a pose is: the last part of the hips rotation. Servers pass it on as it is
    /// in every quality, and as it only grows by one it costs no more than a slow turn would.
    private static int NumberAt(Quality quality) => BasisAvatarBitPacking.PositionBytes(quality) + BasisBoneRotationCompression.RotationBytes(quality)
        + BasisAvatarBitPacking.WriteScale + BasisAvatarBitPacking.WriteRotation + BasisAvatarBitPacking.WriteHipsDelta + 5;

    private void WritePose(long now, double time)
    {
        bool walks = _person.Walks[_walk] is var walk && time >= walk.Start && time < walk.End;
        Body.Write(_current, X, Z, time, _person.Liveliness * (walks ? 2 : 1), _person.Phase);
        BitConverter.TryWriteBytes(_current.AsSpan(NumberAt(Quality.High)), (ushort)++_pose);
        _poses[_pose % _poses.Length] = (now, Place(_current));
    }

    /// The position at the beginning of a pose, and the lowest bits of its number.
    private static long Place(ReadOnlySpan<byte> pose) => BitConverter.ToInt64(pose) ^ (long)pose[8] << 56;

    // ---- receiving

    [ThreadStatic] private static byte[]? _raw, _flat, _rebuilt;

    private void OnReceive(NetPeer peer, NetPacketReader reader, byte channel, DeliveryMethod method)
    {
        long now = Clock.Now;
        var body = new ReadOnlySpan<byte>(reader.RawData, reader.Position, reader.AvailableBytes);
        try
        {
            switch (channel)
            {
                case N.AuthIdentityChannel:
                    if (BasisDIDAuthIdentityClient.RespondToChallenge(_network, _key, _did, reader, out var answer)) peer.Send(answer, channel, DeliveryMethod.ReliableOrdered);
                    break;
                case N.metaDataChannel when !_loggedIn:
                    LoggedIn();
                    break;
                case N.CreateRemotePlayersForNewPeerChannel:
                    _known += BitConverter.ToUInt16(body);
                    break;
                case N.CreateRemotePlayerChannel:
                    _known++;
                    _others.Remove(BitConverter.ToUInt16(body));
                    break;
                case N.DisconnectionChannel:
                    _known -= body.Length / 2;
                    for (int i = 0; i + 1 < body.Length; i += 2) _others.Remove(BitConverter.ToUInt16(body[i..]));
                    break;
                case N.VoiceChannel:
                    Check(VoiceKind, body[3..], now);
                    break;
                case N.VoiceLargeChannel:
                    Check(VoiceKind, body[4..], now);
                    break;
                case N.SceneChannel:
                    Check(ObjectKind, body[4..], now);
                    break;
                case N.ChatChannel:
                    var words = Encoding.UTF8.GetString(body.Slice(4, BitConverter.ToUInt16(body[2..]))).Split(' ');
                    if (words.Length != 9 || Unspell(words[0]) is not { } from || from >= _stage.Players.Length || Unspell(words[1]) is not { } number) Wrong("chat");
                    else Arrive(_stage.Players[from].Chats, number, _seen.Chat, now);
                    break;
                default:
                    if (channel == N.DeltaAvatarChannel && body[0] == N.DeltaControlUplinkKeyframeRequest) _keyframeWanted = true;
                    else if (_watches) ReadPoses(channel, body, now);
                    break;
            }
        }
        catch (Exception e) when (e is ArgumentException or IndexOutOfRangeException or InvalidDataException)
        {
            Wrong($"unreadable on channel {channel}: {e.Message}");
        }
        reader.Recycle();
    }

    private void Check(byte kind, ReadOnlySpan<byte> content, long now)
    {
        int from = BitConverter.ToUInt16(content[1..]);
        uint number = BitConverter.ToUInt32(content[3..]);
        bool right = content[0] == kind && from < _stage.Players.Length;
        for (int i = 7; i < content.Length && right; i++) right = content[i] == Filling(number, i);
        if (!right) Wrong(kind == VoiceKind ? "voice" : "object");
        else if (kind == VoiceKind) Arrive(_stage.Players[from].Voice, number, _seen.Voice, now);
        else Arrive(_stage.Players[from].Objects, number, _seen.Objects, now);
    }

    private void Wrong(string what) => _seen.Wrong[what] = _seen.Wrong.GetValueOrDefault(what) + 1;

    private void Arrive(Outbox outbox, uint number, Deliveries deliveries, long now)
    {
        if (!outbox.Find(number, out long sentAt, out var listeners) || !_stage.Counts(sentAt) || (listeners[_index / 64] >> _index & 1) == 0) return;
        deliveries.Arrived++;
        deliveries.Delay.Add(now - sentAt);
    }

    private void ReadPoses(byte channel, ReadOnlySpan<byte> body, long now)
    {
        if (channel == N.CompressedAvatarBundleChannel)
        {
            int size = BitConverter.ToUInt16(body[1..]);
            var raw = (_raw ??= new byte[ushort.MaxValue]).AsSpan(0, size);
            int got = BasisAvatarBundleZstd.CodecOf(body[0]) == 0 ? LZ4Codec.Decode(body[3..], raw)
                : BasisAvatarBundleZstd.TryDecompress(body[3..], raw, out int written) ? written : -1;
            _flat ??= new byte[BasisAvatarBundleCodec.MaxFlatSize(ushort.MaxValue)];
            if (got != size || !BasisAvatarBundleCodec.TryFlatten(raw, _flat, out int length)) throw new InvalidDataException();
            for (int at = 0; at + 3 <= length;)
            {
                int part = BitConverter.ToUInt16(_flat, at + 1);
                ReadPose(_flat[at], _flat, at + 3, part, now);
                at += 3 + part;
            }
            return;
        }
        if (channel != N.DeltaAvatarChannel && channel is < N.PlayerAvatarVeryLowChannel or > N.PlayerAvatarHighAdditionalChannel and < N.PlayerAvatarVeryLowLargeChannel or > N.PlayerAvatarHighAdditionalLargeChannel) return;
        ReadPose(channel, body.ToArray(), 0, body.Length, now);
    }

    private void ReadPose(byte channel, byte[] data, int at, int length, long now)
    {
        if (channel == N.DeltaAvatarChannel)
        {
            byte header = data[at];
            if (N.IsDeltaControlHeader(header)) return;
            var quality = (Quality)N.DeltaHeaderQuality(header);
            bool large = N.DeltaHeaderLargeId(header);
            ushort id = large ? BitConverter.ToUInt16(data, at + 1) : data[at + 1];
            // [header][player][interval][sequence][sequence of the keyframe][delta]
            int body = at + (large ? 6 : 5);
            var other = Know(id);
            if (other.Keyframes[(int)quality] is not { } known || known.Sequence != data[body - 1])
            {
                if (now - other.Asked < Second) return;
                other.Asked = now;
                _writer.Reset();
                _writer.Put(N.DeltaControlKeyframeRequest);
                _writer.Put(id);
                _peer!.Send(_writer, N.DeltaAvatarChannel, DeliveryMethod.ReliableOrdered);
                return;
            }
            int size = BasisAvatarDeltaCompression.DeltaBodyLength(data, body, at + length - body, quality);
            _rebuilt ??= new byte[PoseSize];
            if (size < 0 || !BasisAvatarDeltaCompression.TryApplyDelta(known.Pose, data, body, size, quality, _rebuilt)) throw new InvalidDataException();
            Show(id, other, _rebuilt, quality, now);
        }
        else
        {
            bool large = N.IsLargePlayerIdChannel(channel);
            var quality = (Quality)N.GetQualityFromChannel(channel);
            ushort id = large ? BitConverter.ToUInt16(data, at) : data[at];
            int body = at + (large ? 4 : 3);
            var pose = data.AsSpan(body, BasisAvatarBitPacking.ConvertToSize(quality)).ToArray();
            var other = Know(id);
            other.Keyframes[(int)quality] = (data[body - 1], pose);
            Show(id, other, pose, quality, now);
        }
    }

    private Other Know(ushort id)
    {
        if (!_others.TryGetValue(id, out var other)) _others[id] = other = new Other();
        return other;
    }

    private void Show(ushort id, Other other, byte[] pose, Quality quality, long now)
    {
        if (_stage.ById[id] is not { } sender) return;
        ushort number = BitConverter.ToUInt16(pose, NumberAt(quality));
        uint full = Volatile.Read(ref sender._pose);
        full -= (ushort)(full - number);
        var (sentAt, place) = sender._poses[full % sender._poses.Length];
        if (place != Place(pose))
        {
            Wrong("pose");
            return;
        }
        // Another version of a pose that is shown already, or of an older one, is of no use.
        if (sentAt <= other.ShownSince) return;
        other.ShownSince = sentAt;
        if (Settled && sender.Settled && _stage.Counts(now)) _seen.Poses[Band(Distance(sender))]++;
    }

    private void LookAround(long now, double passed)
    {
        foreach (var other in _stage.Players)
        {
            if (other == this || !other.Settled) continue;
            float distance = Distance(other);
            int band = Band(distance);
            _seen.PairSeconds[band] += passed;
            _seen.Promised[band] += passed * Second / Math.Max(Millisecond * Interval(distance), other._poseInterval);
            if (band == 0) _seen.NearAge.Add(now - (_others.TryGetValue(other.Id, out var known) && known.ShownSince > 0 ? known.ShownSince : other._loggedInAt));
        }
    }

    /// How many milliseconds apart poses over this distance are, as the official server tells its clients.
    private static int Interval(float distance) => N.DecodeAvatarIntervalMs(N.EncodeAvatarIntervalByte((int)(50 * (1 + distance * distance * 0.005f)), 50), 50);

    private float Distance(Player other) => MathF.Sqrt((X - other.X) * (X - other.X) + (Z - other.Z) * (Z - other.Z));

    /// The distances at which the official settings change the quality of poses.
    private static int Band(float distance) => distance <= 10 ? 0 : distance <= 20 ? 1 : distance <= 40 ? 2 : 3;
}

/// Somebody who stands or walks and moves as people do with trackers on: never quite still.
public static class Body
{
    private static readonly int[] Offsets = new int[BasisBoneRotationCompression.RotationFieldCount];
    private static readonly byte[] Widths = BasisBoneRotationCompression.GetBpcTable(Quality.High);

    static Body() => BasisBoneRotationCompression.BuildRotationFieldOffsets(Quality.High, Offsets);

    public static void Write(byte[] pose, float x, float z, double time, float liveliness, float phase)
    {
        Array.Clear(pose);
        float Wave(double speed, double shift) => liveliness * (float)Math.Sin(time * speed + phase + shift);
        BasisAvatarBitPacking.EncodePosition(x + 0.01f * Wave(0.9, 0), 1 + 0.01f * Wave(1.5, 1), z + 0.01f * Wave(0.7, 2), pose, 0);
        int start = BasisAvatarBitPacking.WritePosition * 8;
        for (int slot = 0; slot < BasisBoneRotationCompression.WireBoneSlotCount; slot++)
        {
            // Between three and ten degrees around a pose of one's own, each joint in its own rhythm.
            float size = 0.05f + 0.006f * slot;
            var turn = Quaternion.CreateFromYawPitchRoll(
                0.2f * MathF.Sin(phase * 3 + slot) + size * Wave(0.6 + 0.13 * slot, slot), 0.2f * MathF.Sin(phase * 5 + slot) + size * Wave(0.9 + 0.11 * slot, 2 * slot), size * Wave(0.8 + 0.07 * slot, 3 * slot));
            bool free = BasisBoneRotationCompression.BONE_DOF[slot] == 3;
            ulong bits = free ? BasisBoneRotationCompression.EncodeSmallestThree(turn.X, turn.Y, turn.Z, turn.W, Widths[slot], BasisBoneRotationCompression.MAX_COMPONENT[slot])
                : BasisBoneRotationCompression.EncodeRestricted(turn.X, turn.Y, turn.Z, turn.W, slot, Quality.High);
            BasisBoneRotationCompression.WriteBits(pose, start + Offsets[slot], bits, BasisBoneRotationCompression.BoneFieldWidth(Quality.High, slot));
        }
        int curl = BasisBoneRotationCompression.CurlBits(Quality.High), splay = BasisBoneRotationCompression.SplayBits(Quality.High);
        for (int finger = 0; finger < BasisBoneRotationCompression.FingerChannelCount; finger++)
        {
            ulong bits = BasisBoneRotationCompression.EncodeSignedUnit(0.3f + 0.3f * Wave(1.1, finger), curl) | (ulong)BasisBoneRotationCompression.EncodeSignedUnit(0.2f * Wave(0.8, finger), splay) << curl;
            BasisBoneRotationCompression.WriteBits(pose, start + Offsets[BasisBoneRotationCompression.WireBoneSlotCount + finger], bits, curl + splay);
        }
        int at = BasisAvatarBitPacking.WritePosition + BasisBoneRotationCompression.RotationBytes(Quality.High);
        pose[at + 1] = 0x40;
        at += BasisAvatarBitPacking.WriteScale;
        // Two rotations without their largest part, the fourth: of the body, and of the hips.
        foreach (var (place, a, b, c) in new[] { (at, 0.03f * Wave(0.5, 0), 0.5f * MathF.Sin(phase), 0.02f * Wave(0.4, 1)), (at + BasisAvatarBitPacking.WriteRotation + BasisAvatarBitPacking.WriteHipsDelta, 0.02f * Wave(0.6, 2), 0.02f * Wave(0.7, 3), 0f) })
        {
            pose[place] = 3;
            foreach (var (part, value) in new[] { (1, a), (3, b), (5, c) }) BitConverter.TryWriteBytes(pose.AsSpan(place + part), (ushort)Math.Round((value * MathF.Sqrt(2) + 1) / 2 * 65535));
        }
    }
}
