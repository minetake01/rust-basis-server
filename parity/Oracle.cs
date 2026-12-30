using System.Text;
using Basis.Network.Core;
using Basis.Network.Core.Compression;
using BasisNetworkServer.BasisNetworking;
using BasisNetworkServer.BasisNetworkingReductionSystem;
using K4os.Compression.LZ4;
using static SerializableBasis;

namespace Parity;

/// Recomputes what `cargo run --example oracle` prints with the official implementation.
public static class Oracle
{
    public static int Check(string path)
    {
        var total = new SortedDictionary<string, int>(StringComparer.Ordinal);
        var wrong = new SortedDictionary<string, List<string>>(StringComparer.Ordinal);
        string[] words = [];
        foreach (var line in File.ReadLines(path))
        {
            var fields = line.Split('|');
            if (fields[0] == "words")
            {
                words = Texts(fields[1]);
                continue;
            }
            // The last field is the output; what comes before is the input.
            var (kind, input, output) = (fields[0], fields[1..^1], fields[^1]);
            string expected;
            try
            {
                (expected, output) = Official(kind, input, output, words);
            }
            catch (Exception e) when (kind == "chat")
            {
                // An unreadable message goes nowhere.
                expected = e is ArgumentException or InvalidOperationException or IndexOutOfRangeException ? "error" : throw e;
            }
            total[kind] = total.GetValueOrDefault(kind) + 1;
            if (expected == output) continue;
            if (!wrong.TryGetValue(kind, out var examples)) wrong[kind] = examples = [];
            static string Cut(string text) => text.Length > 300 ? $"{text[..300]}..." : text;
            examples.Add($"    input {Cut(string.Join(" ", input))}\n    C#    {Cut(expected)}\n    Rust  {Cut(output)}");
        }
        foreach (var (kind, count) in total)
        {
            int bad = wrong.TryGetValue(kind, out var examples) ? examples.Count : 0;
            Console.WriteLine($"{(bad == 0 ? "same     " : "DIFFERENT")} {kind}: {count - bad} of {count}");
            foreach (var example in examples?.Take(3) ?? []) Console.WriteLine(example);
        }
        if (total.Count == 0) throw new InvalidDataException($"{path} holds no cases");
        return wrong.Count == 0 ? 0 : 1;
    }

    /// What the official code makes of the input, and the output to compare it with: where a server
    /// may choose between encodings, both are what a client reads back.
    private static (string Expected, string Actual) Official(string kind, string[] input, string output, string[] words)
    {
        switch (kind)
        {
            case "repack":
                var (medium, low, lowest) = AvatarQualityRepacker.BuildAllLowerFromHigh(new LocalAvatarSyncMessage { array = Bytes(input[0]), DataQualityLevel = 3 });
                return (Hex(medium.array!) + Hex(low.array!) + Hex(lowest.array!), output);
            case "delta":
                var quality = (BasisAvatarBitPacking.BitQuality)int.Parse(input[0]);
                var delta = new byte[1024];
                int length = BasisAvatarDeltaCompression.BuildDelta(Bytes(input[1]), Bytes(input[2]), quality, delta, 0);
                return (Hex(delta.AsSpan(0, length)), output);
            case "interval":
                byte interval = BasisNetworkCommons.EncodeAvatarIntervalByte(int.Parse(input[0]), 50);
                return ($"{interval}/{BasisNetworkCommons.DecodeAvatarIntervalMs(interval, 50)}", output);
            case "rights":
                PermissionBitsetMap.Encode(Texts(input[0]), out var bits, out var extras, Texts(input[1]));
                var allowed = Texts(input[0]);
                return ($"{Hex(bits)}/{string.Join(",", extras.Select(Hex))} {string.Join(",", allowed)}",
                    $"{input[2]} {string.Join(",", PermissionCompression.DecompressExtras(Bytes(output), allowed.Length))}");
            case "filter":
                return (Hex(BasisWordFilter.Filter(Text(input[0]), words)), output);
            case "chat":
                var chat = new ChatMessage();
                chat.Deserialize(new NetDataReader(Bytes(input[0])));
                if (chat.payloadSize > 0)
                {
                    chat.payload = Encoding.UTF8.GetBytes(BasisChatSanitizer.Sanitize(Encoding.UTF8.GetString(chat.payload, 0, chat.payloadSize)));
                    chat.payloadSize = (ushort)chat.payload.Length;
                }
                return (Written(w => new ServerChatMessage { playerIdMessage = new PlayerIdMessage { playerID = 7 }, chatMessage = chat }.Serialize(w)), output);
            case "voice":
                ushort speaker = ushort.Parse(input[0]);
                var frame = Bytes(input[1]);
                return (Written(w => new ServerAudioSegmentMessage
                {
                    playerIdMessage = new PlayerIdMessage { playerID = speaker },
                    audioSegmentData = new AudioSegmentDataMessage { SequenceNumber = 5, TotalPlayedInSilence = 2, buffer = frame, LengthUsed = frame.Length },
                }.Serialize(w, speaker > 255)), output);
            case "pose":
                ushort mover = ushort.Parse(input[0]);
                return (Written(w =>
                {
                    new PlayerIdMessage { playerID = mover }.Serialize(w, mover > 255);
                    w.Put((byte)3);
                    w.Put((byte)9);
                    w.Put(Bytes(input[1]));
                }), output);
            case "login":
                var transcript = BasisDidLoginTranscript.Build(input[0], input[1], Bytes(input[2]), Bytes(input[3]), Bytes(input[4]), Bytes(input[5]));
                BasisCryptoHandshake.DeriveServerKey(Bytes(input[6]), Bytes(input[3]), Bytes(input[4]), out var key);
                return ($"{Hex(transcript)}/{Hex(key)}", output);
            case "bundle":
                return (output, Unpacked(Bytes(input[0])));
            case "id":
                return (Written(w => BasisCompactId.Write(w, Text(input[0]))), output);
            case "name":
                return (Hex(BasisDisplayNameSanitizer.Sanitize(Text(input[0]))), output);
            case "number":
                return (BitConverter.UInt32BitsToSingle(Convert.ToUInt32(input[0], 16)).ToString(System.Globalization.CultureInfo.InvariantCulture)
                    .Replace("-Infinity", "-\u221E").Replace("Infinity", "\u221E"), output);
            case "link":
                return ($"{ContentSharePayload.TryParseLink(Text(input[0]), out _)}".ToLowerInvariant(), output);
            case "folder":
                return (ContentShareFolder.TryRead(Text(input[0]), out var folder) ? Hex(folder.Items.Select(item => (byte)item.Type).ToArray()) : "error", output);
            case "setting":
                return ($"{ContentShareSetting.TryRead(Text(input[0]), out _)}".ToLowerInvariant(), output);
            default:
                throw new InvalidDataException($"unknown kind {kind}");
        }
    }

    private static string Unpacked(byte[] bundle)
    {
        int size = bundle[1] | bundle[2] << 8;
        var raw = new byte[size];
        int got = (bundle[0] & 7) == 0 ? LZ4Codec.Decode(bundle, 3, bundle.Length - 3, raw, 0, size)
            : BasisAvatarBundleZstd.TryDecompress(bundle.AsSpan(3), raw, out int written) ? written : -1;
        var flat = new byte[BasisAvatarBundleCodec.MaxFlatSize(size)];
        if (got != size || !BasisAvatarBundleCodec.TryFlatten(raw, flat, out int length)) return "unreadable";
        var messages = new List<string>();
        for (int at = 0; at + 3 <= length;)
        {
            int part = flat[at + 1] | flat[at + 2] << 8;
            messages.Add($"{flat[at]}:{Hex(flat.AsSpan(at + 3, part))}");
            at += 3 + part;
        }
        return string.Join(",", messages);
    }

    private static byte[] Bytes(string hex) => Convert.FromHexString(hex);
    private static string Text(string hex) => Encoding.UTF8.GetString(Bytes(hex));
    private static string[] Texts(string list) => list == "" ? [] : list.Split(',').Select(Text).ToArray();
    private static string Hex(ReadOnlySpan<byte> bytes) => Convert.ToHexString(bytes);
    private static string Hex(string text) => Hex(Encoding.UTF8.GetBytes(text));

    private static string Written(Action<NetDataWriter> write)
    {
        var writer = new NetDataWriter();
        write(writer);
        return Hex(writer.CopyData());
    }
}
