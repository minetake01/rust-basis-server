using System.Net;
using System.Net.Sockets;
using System.Text;
using Basis.Network.Core;
using static Basis.Network.Core.DeliveryMethod;
using static BasisNetworkCore.Serializable.SerializableBasis;
using static SerializableBasis;
using N = Basis.Network.Core.BasisNetworkCommons;

namespace Parity;

/// `First` is who runs first when only one server is started and compared with the recording.
public sealed record Scenario(string Name, Action<World> Run, Dictionary<string, string> Settings, Kind First = Kind.Rust);

public static partial class Scenarios
{
    public static readonly List<Scenario> All = new();

    private static void Add(string name, Action<World> run, params (string, string)[] settings) =>
        Add(Kind.Rust, name, run, settings);

    private static void Add(Kind first, string name, Action<World> run, params (string, string)[] settings) =>
        All.Add(new Scenario(name, run, settings.ToDictionary(s => s.Item1, s => s.Item2), first));

    // Wire types at a glance: b(yte), u(short).
    private static byte b(int value) => (byte)value;
    private static ushort u(int value) => (ushort)value;

    static Scenarios()
    {
        Login();
        Voice();
        Avatars();
        Chat();
        Events();
        Objects();
        Sharing();
        Administration();
        PluginMessages();
        SharedMedia();
        DirectLinks();
        Introductions();
        Connections();
        Restarts();
        Http();
        Operators();
    }

    // ------------------------------------------------------------------ login

    private static void Login()
    {
        Add("arrival", w =>
        {
            w.Step("admin arrives", () => w.Join("admin", World.Admin));
            w.Step("alice arrives", () => w.Join("alice", World.Alice));
            w.Step("bob arrives", () => w.Join("bob", World.Bob, platform: "Headless"));
        });
        Add("arrival over IPv6", w =>
        {
            w.Step("alice arrives", () => w.Join("alice", World.Alice, host: "::1"));
            w.Step("bob arrives", () => w.Join("bob", World.Bob));
        });
        // A setting added upstream, or a default changed there, shows up here.
        Add("files of a new server", w =>
        {
            w.Step("start", () => w.PumpFor(500));
            foreach (var file in new[] { "config/config.xml", "config/transports/litenetlib.xml", "config/permissions.xml", "config/admins.xml" }) w.File(file);
        });
        Add("departure", w =>
        {
            var (_, alice, _) = w.Crowd();
            w.Step("alice leaves", alice.Leave);
            w.Step("carol arrives", () => w.Join("carol", World.Carol));
        });
        Add("refusals", w =>
        {
            w.Step("wrong password", () => w.Join("alice", World.Alice, wait: false, password: "wrong"));
            w.Step("empty password", () => w.Join("bob", World.Bob, wait: false, password: ""));
            w.Step("no usable name", () => w.Arrive(" ", World.Carol));
        });
        Add("full server", w =>
        {
            w.Step("first", () => w.Join("alice", World.Alice));
            w.Step("second", () => w.Arrive("bob", World.Bob));
        }, ("PeerLimit", "1"));
        Add("headless refused", w => w.Step("join", () => w.Join("bot", World.Alice, wait: false, platform: "Headless")), ("DisallowHeadless", "true"));
        Add("same player twice", w =>
        {
            w.Step("first", () => w.Join("one", World.Alice));
            w.Step("second", () => w.Join("two", World.Alice));
            w.Step("third replaces the first", () => w.Join("three", World.Alice));
        });
        Add("impostors", w =>
        {
            w.Join("fake1", World.Alice.Impostor(), wait: false);
            w.Join("fake2", World.Alice.Impostor(), wait: false);
            w.PumpFor(600);
            w.Step("the owner gets in", () => w.Join("alice", World.Alice));
            w.Step("impostors time out", () => w.PumpFor(4500));
        }, ("AuthValidationTimeOutMiliseconds", "4000"));
        Add("banned", w =>
        {
            var (admin, alice, _) = w.Crowd();
            w.Step("ban", () => Ask(admin, AdminRequestMode.Ban, World.Alice.Did, "spam"));
            w.Step("banned player returns", () => w.Arrive("again", World.Alice));
            w.Step("unban", () => Ask(admin, AdminRequestMode.UnBan, World.Alice.Did));
            w.Step("unban twice", () => Ask(admin, AdminRequestMode.UnBan, World.Alice.Did));
            w.Step("player returns", () => w.Join("back", World.Alice));
        });
        Add("allowlist", w =>
        {
            var (admin, alice, _) = w.Crowd();
            w.Step("list bob", () => Ask(admin, AdminRequestMode.AddAllowlist, World.Bob.Did));
            w.Step("only listed players", () => Ask(admin, AdminRequestMode.SetAllowlistMode, b(2)));
            w.Step("alice leaves", alice.Leave);
            w.Step("alice is refused", () => w.Arrive("again", World.Alice));
        });
        Add("early messages", w =>
        {
            var (_, _, _) = w.Crowd();
            var fake = w.Join("fake", World.Admin.Impostor(), wait: false);
            w.PumpFor(500);
            w.Step("ignored before login", () =>
            {
                fake.Send(N.AdminChannel, ReliableOrdered, AdminRequestMode.GlobalToggleAvatars);
                fake.Send(N.ChatChannel, ReliableOrdered, u(2), Encoding.UTF8.GetBytes("hi"), true);
            });
            // This one's messages can be read, but nothing proves who sent them.
            var hesitant = w.Join("hesitant", World.Admin.Hesitant(), wait: false);
            w.PumpFor(500);
            w.Step("ignored without a signature", () =>
            {
                hesitant.Send(N.AdminChannel, ReliableOrdered, AdminRequestMode.GlobalToggleAvatars);
                hesitant.Send(N.ChatChannel, ReliableOrdered, u(2), Encoding.UTF8.GetBytes("hi"), true);
                hesitant.Send(N.netIDAssignChannel, ReliableOrdered, "thing");
            });
        });
        Add("many arrivals", w =>
        {
            // Ids above 255 change the format of voice and avatar messages.
            for (int round = 0; round < 14; round++)
            {
                Client Guest(int i) => w.Join($"g{round}-{i}", new Identity(b(20 + i)), wait: false);
                var guests = Enumerable.Range(0, 20).Select(Guest).ToList();
                bool Complete()
                {
                    for (int i = 0; i < guests.Count; i++) if (w.MayRetry(guests[i])) guests[i] = Guest(i);
                    return guests.All(g => g.LoggedIn);
                }
                if (!w.PumpUntil(Complete, 30_000)) throw new InvalidOperationException($"round {round}: {guests.Count(g => g.LoggedIn)} of 20 logged in");
                foreach (var guest in guests) guest.Leave();
                w.PumpFor(50);
            }
            Client alice = null!, bob = null!;
            w.Step("two players remain", () => (alice, bob) = (w.Join("alice", World.Alice), w.Join("bob", World.Bob)));
            w.Step("bob hears alice", () => { alice.Send(N.AudioRecipientsInvertedChannel, ReliableOrdered, b(0)); w.PumpFor(200); alice.Send(N.VoiceChannel, Sequenced, b(1), b(0), new byte[] { 1, 2, 3 }); });
            byte seq = 0;
            w.Move("both move", () => { alice.Send(N.PlayerAvatarHighChannel, Sequenced, ++seq, Pose.At(3, 7)); bob.Send(N.PlayerAvatarHighChannel, Sequenced, seq, Pose.At(0)); });
        }, ("HowManyDuplicateAuthCanExist", "2"));
        Add("server info", w =>
        {
            w.Join("alice", World.Alice);
            using var socket = new UdpClient();
            socket.Client.ReceiveTimeout = 3000;
            var query = new byte[385];
            query[0] = 8;
            Payload.Of(0xBA515101u, u(1), u(0x1234)).CopyTo(query, 1);
            socket.Send(query, query.Length, new IPEndPoint(IPAddress.Loopback, w.Port));
            IPEndPoint? from = null;
            var answer = Text.Bytes(socket.Receive(ref from));
            w.Record("query", [answer]);
        }, ("ServerName", "Parity"), ("ServerMotd", "hello"));
    }

    // ------------------------------------------------------------------ voice

    private static void Voice()
    {
        Add("voice", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            byte seq = 0;
            void Speak(string step, byte channel = N.VoiceChannel)
            {
                w.PumpFor(250);
                w.Step(step, () => alice.Send(channel, Sequenced, ++seq, b(2), new byte[] { 9, 8, 7 }));
            }
            Speak("nobody chosen");
            alice.Send(N.AudioRecipientsChannel, ReliableOrdered, b(2), u(2), u(77));
            Speak("bob chosen");
            alice.Send(N.AudioRecipientsChannel, ReliableOrdered, b(2), u(0));
            Speak("list cut short");
            alice.Send(N.AudioRecipientsLargeChannel, ReliableOrdered, u(1), u(0));
            Speak("large list");
            alice.Send(N.AudioRecipientsInvertedChannel, ReliableOrdered, b(1), u(0));
            Speak("all but admin");
            alice.Send(N.AudioRecipientsInvertedLargeChannel, ReliableOrdered, u(1), u(2));
            Speak("all but bob");
            alice.Send(N.AudioRecipientsBitfieldChannel, ReliableOrdered, u(1), b(0b111));
            Speak("bitfield");
            alice.Send(N.AudioRecipientsBitfieldChannel, ReliableOrdered, u(0));
            Speak("empty bitfield");
            w.Step("silence", () => alice.Send(N.VoiceChannel, Sequenced, ++seq, b(4)));
            Speak("announcing without permission", N.AnnounceVoiceChannel);
            w.Step("announce mode", () => Ask(admin, AdminRequestMode.EnableAnnounceMode, u(1)));
            Speak("announcing", N.AnnounceVoiceChannel);
            w.Step("shout mode", () => Ask(admin, AdminRequestMode.EnableShoutMode, u(1)));
            w.Step("late arrival", () => w.Arrive("carol", World.Carol));
            w.Step("alice ends announce mode", () => Ask(alice, AdminRequestMode.DisableAnnounceMode, u(1)));
            w.Step("bob cannot end shout mode", () => Ask(bob, AdminRequestMode.DisableShoutMode, u(1)));
            w.Step("admin ends shout mode", () => Ask(admin, AdminRequestMode.DisableShoutMode, u(1)));
            Speak("announcing after the end", N.AnnounceVoiceChannel);
            w.Step("mute", () => Ask(admin, AdminRequestMode.SetVoiceMute, World.Alice.Did, true));
            Speak("muted");
            w.Step("unmute", () => Ask(admin, AdminRequestMode.SetVoiceMute, World.Alice.Did, false));
            w.Step("lock", () => Ask(admin, AdminRequestMode.GlobalToggleVoiceChat));
            Speak("locked");
            alice.Send(N.AudioRecipientsChannel, ReliableOrdered, b(0));
            w.Step("unlock", () => Ask(admin, AdminRequestMode.GlobalToggleVoiceChat));
            Speak("cleared while locked");
        });
    }

    // ------------------------------------------------------------------ avatars

    private static void Avatars()
    {
        Add("movement", w =>
        {
            var (_, alice, bob) = w.Crowd();
            byte seq = 0;
            foreach (float meters in new[] { 1f, 15f, 30f, 100f })
                w.Move($"alice at {meters} m", () => { alice.Send(N.PlayerAvatarHighChannel, Sequenced, ++seq, Pose.At(meters, 5)); bob.Send(N.PlayerAvatarHighChannel, Sequenced, seq, Pose.At(0)); });
            byte[] extra = [1, 0, 2, 1, 0xAA, 0xBB];
            foreach (float meters in new[] { 101f, 31f, 16f })
                w.Move($"with additional data at {meters} m", () => { alice.Send(N.PlayerAvatarHighAdditionalChannel, Sequenced, ++seq, Pose.At(meters, 5), extra); w.PumpFor(100); });
            // Far away updates are seconds apart; the last one must not run into the next step.
            w.PumpFor(3000);
            w.Move("with additional data", () => alice.Send(N.PlayerAvatarHighAdditionalChannel, Sequenced, ++seq, Pose.At(2, 6), extra));
            var still = Pose.At(2, 6);
            var target = Pose.At(3, 9);
            var delta = new byte[512];
            int length = Basis.Network.Core.Compression.BasisAvatarDeltaCompression.BuildDelta(still, target, Basis.Network.Core.Compression.BasisAvatarBitPacking.BitQuality.High, delta, 0);
            w.Move("as a delta", () =>
            {
                alice.Send(N.PlayerAvatarHighChannel, Sequenced, ++seq, still);
                w.PumpFor(40);
                alice.Send(N.DeltaAvatarChannel, Sequenced, b(3), b(seq + 1), seq, delta[..length]);
                seq++;
                // The official server can take an older pose for the newest one and then keep the newest
                // to itself until the player moves again. Clients never stop sending, so neither does this.
                w.PumpFor(100);
                alice.Send(N.DeltaAvatarChannel, Sequenced, b(3), ++seq, b(seq - 2), delta[..length]);
            });
            w.Move("delta without its keyframe", () => alice.Send(N.DeltaAvatarChannel, Sequenced, b(3), ++seq, b(seq + 100), delta[..length]));
        });
        Add("avatar changes", w =>
        {
            var (admin, alice, _) = w.Crowd();
            void Change(string url) => alice.Send(N.AvatarChangeMessageChannel, ReliableOrdered, N.AvatarChangeKindFull, b(1), u(url.Length), Encoding.UTF8.GetBytes(url), b(3), u(100), u(200), u(300));
            w.Step("new avatar", () => Change("https://a/avatar"));
            w.Step("body fit", () => alice.Send(N.AvatarChangeMessageChannel, ReliableOrdered, N.AvatarChangeKindBodyFit, u(400), u(500), u(600)));
            w.Step("late arrival sees both", () => w.Join("carol", World.Carol));
            w.Step("lock", () => Ask(admin, AdminRequestMode.GlobalToggleAvatars));
            w.Step("change while locked", () => Change("https://a/other"));
            w.Step("cut short", () => alice.Send(N.AvatarChangeMessageChannel, ReliableOrdered, N.AvatarChangeKindFull, b(1), u(50), b(1)));
        });
        foreach (var (name, channel) in new[] { ("avatar data", N.AvatarChannel), ("direct avatar data", N.DirectAvatarServerChannel) })
            Add(name, w =>
            {
                var (_, alice, _) = w.Crowd();
                foreach (var method in new[] { ReliableOrdered, ReliableUnordered, Sequenced, Unreliable, ReliableSequenced })
                    w.Step($"to all, {method}", () => alice.Send(channel, method, u(1), b(4), b(5), u(0), new byte[] { 1, 2, 3 }));
                w.Step("to bob", () => alice.Send(channel, ReliableOrdered, u(1), b(4), b(5), u(1), u(2), new byte[] { 1 }));
                w.Step("to nobody known", () => alice.Send(channel, ReliableOrdered, u(1), b(4), b(5), u(1), u(9), new byte[] { 1 }));
                w.Step("no payload", () => alice.Send(channel, ReliableOrdered, u(1), b(4), b(5), u(0)));
                w.Step("cut short", () => alice.Send(channel, ReliableOrdered, u(1), b(4), b(5), u(9), u(1)));
                w.Step("large", () => alice.Send(channel, ReliableOrdered, u(1), b(4), b(5), u(0), new byte[5000]));
            });
    }

    // ------------------------------------------------------------------ chat

    private static void Chat()
    {
        Add("chat", w =>
        {
            var (admin, alice, _) = w.Crowd();
            void Say(string step, string text, params object[] rest)
            {
                w.PumpFor(550); // the limit is two messages per second
                var bytes = Encoding.UTF8.GetBytes(text);
                w.Step(step, () => alice.Send(N.ChatChannel, ReliableOrdered, [u(bytes.Length), bytes, .. rest]));
            }
            Say("plain", "hello", true);
            Say("quiet", "hello", false);
            Say("sound flag 2", "hello", b(2));
            Say("no sound flag", "hello");
            Say("filtered", "well damn, d@mn and damnation", true);
            Say("combining accent", "damn\u0301 damn", true);
            Say("emoji", "damn \U0001F468\u200D\U0001F469\u200D\U0001F467 \U0001F1EF\U0001F1F5 damn", true);
            Say("256 characters", new string('x', 300), true);
            Say("512 bytes", new string('\u3042', 200), true);
            Say("beyond 512 bytes", new string('\u3042', 300), true);
            Say("empty", "", true);
            w.PumpFor(550);
            w.Step("cut short", () => alice.Send(N.ChatChannel, ReliableOrdered, u(20), new byte[] { 65, 66 }));
            w.PumpFor(550);
            w.Step("not UTF-8", () => alice.Send(N.ChatChannel, ReliableOrdered, u(3), new byte[] { 65, 0xFF, 66 }, true));
            w.Step("text mute", () => Ask(admin, AdminRequestMode.SetTextMute, World.Alice.Did, true));
            Say("muted", "hello", true);
            w.Step("typing while muted", () => Tell(alice, N.EventType_PlayerChatTyping, true));
            w.Step("mute state", () => Ask(admin, AdminRequestMode.GetMuteState, World.Alice.Did));
            w.Step("text unmute", () => Ask(admin, AdminRequestMode.SetTextMute, World.Alice.Did, false));
            w.Step("lock", () => Ask(admin, AdminRequestMode.GlobalToggleTextChat));
            Say("locked", "hello", true);
            w.Step("typing while locked", () => Tell(alice, N.EventType_PlayerChatTyping, true));
            w.PumpFor(550);
            w.Step("admin while locked", () => admin.Send(N.ChatChannel, ReliableOrdered, u(2), Encoding.UTF8.GetBytes("ok"), true));
        });
        Add("chat burst", w =>
        {
            var (_, alice, _) = w.Crowd();
            w.Step("ten at once", () => { for (int i = 0; i < 10; i++) alice.Send(N.ChatChannel, ReliableOrdered, u(1), b('0' + i), true); });
        });
    }

    // ------------------------------------------------------------------ events and peer to peer

    private static void Events()
    {
        Add("events", w =>
        {
            var (_, alice, bob) = w.Crowd();
            w.Step("shutter", () => Tell(alice, N.EventType_CameraShutterSound));
            w.Step("countdown", () => Tell(alice, N.EventType_CameraCountdown, b(5)));
            w.Step("temporary block", () => Tell(alice, N.EventType_PlayerTempBlock, u(2), true));
            w.Step("temporary block with 2", () => Tell(alice, N.EventType_PlayerTempBlock, u(2), b(2)));
            w.Step("temporary block of nobody", () => Tell(alice, N.EventType_PlayerTempBlock, u(99), true));
            w.Step("avatar rate", () => Tell(alice, N.EventType_AvatarRateChange, u(120)));
            w.Step("avatar rate with extra bytes", () => Tell(alice, N.EventType_AvatarRateChange, u(120), u(7)));
            w.Step("talk mode", () => Tell(alice, N.EventType_TalkModeChanged, b(3)));
            w.Step("mute state", () => Tell(alice, N.EventType_MuteStateChanged, b(1)));
            w.Step("typing", () => Tell(alice, N.EventType_PlayerChatTyping, true));
            w.Step("typing with 2", () => Tell(alice, N.EventType_PlayerChatTyping, b(2)));
            w.Step("error report", () => Tell(alice, N.EventType_ErrorReport, b(1), b(0), new byte[] { 1, 2 }));
            w.Step("record request", () => Tell(alice, N.EventType_VoiceRecordRequest, u(2), b(1)));
            w.Step("record consent", () => Tell(bob, N.EventType_VoiceRecordConsent, u(1), b(1), b(2)));
            w.Step("record request cut short", () => Tell(alice, N.EventType_VoiceRecordRequest, b(2)));
            w.Step("unknown event", () => Tell(alice, b(200), b(1)));
            w.Step("grab", () => Tell(alice, N.EventType_JiggleGrab, N.JiggleGrabOp_Start, u(2), b(1), u(3), b(1), 0xDEADBEEFu, u(1), u(2), u(3)));
            w.Step("let go", () => Tell(alice, N.EventType_JiggleGrab, N.JiggleGrabOp_Stop, u(2), b(1), u(3)));
            w.Step("deny grab", () => Tell(bob, N.EventType_JiggleGrab, N.JiggleGrabOp_Deny, u(1)));
            w.Step("grab cut short", () => Tell(alice, N.EventType_JiggleGrab, N.JiggleGrabOp_Start, u(2)));
        });
        Add("event burst", w =>
        {
            var (_, alice, _) = w.Crowd();
            w.Step("40 talk modes", () => { for (int i = 0; i < 40; i++) Tell(alice, N.EventType_TalkModeChanged, b(i)); });
        });
        Add("cameras", w =>
        {
            var (_, alice, bob) = w.Crowd();
            object[] pose = [1f, 2f, 3f, 0f, 0f, 0f, 1f];
            w.Step("share puck before a camera exists", () => Tell(alice, N.EventType_CameraPuckShare, N.CameraPuckShareOp_Shared, b(1)));
            w.Step("camera on", () => alice.Send(N.CameraPIPStateChannel, ReliableOrdered, [true, .. pose]));
            w.Step("camera moves", () => alice.Send(N.CameraPIPPositionChannel, Sequenced, 4f, 5f, 6f, 0f, 0f, 0f, 1f));
            w.Step("unshare puck", () => Tell(alice, N.EventType_CameraPuckShare, N.CameraPuckShareOp_Shared, b(0)));
            w.Step("grab unshared puck", () => Tell(bob, [N.EventType_CameraPuckShare, N.CameraPuckShareOp_Move, u(1), .. pose]));
            w.Step("share puck", () => Tell(alice, N.EventType_CameraPuckShare, N.CameraPuckShareOp_Shared, b(1)));
            w.Step("grab puck", () => Tell(bob, [N.EventType_CameraPuckShare, N.CameraPuckShareOp_Move, u(1), .. pose]));
            w.Step("release puck", () => Tell(bob, N.EventType_CameraPuckShare, N.CameraPuckShareOp_Release, u(1)));
            w.Step("late arrival", () => w.Arrive("carol", World.Carol));
            w.Step("camera off", () => alice.Send(N.CameraPIPStateChannel, ReliableOrdered, false));
            w.Step("move without a camera", () => alice.Send(N.CameraPIPPositionChannel, Sequenced, pose));
        });
        Add("direct connections", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            void Signal(Client from, byte sub, int other, string token = "token", byte[]? key = null)
            {
                object[] rest = key == null ? [b(0)] : [b(1), key];
                from.Send(N.P2PChannel, ReliableOrdered, [sub, u(other), token, .. rest]);
            }
            var key = Enumerable.Repeat((byte)7, 32).ToArray();
            w.Step("request", () => Signal(alice, N.P2PSub_Request, 2, key: key));
            w.Step("accept", () => Signal(bob, N.P2PSub_Accept, 1, key: key));
            w.Step("one side up", () => Signal(alice, N.P2PSub_LinkUp, 2));
            w.Step("both sides up", () => Signal(bob, N.P2PSub_LinkUp, 1));
            alice.Send(N.AudioRecipientsInvertedChannel, ReliableOrdered, b(0));
            w.PumpFor(250);
            w.Step("voice skips the direct pair", () => alice.Send(N.VoiceChannel, Sequenced, b(1), b(0), b(1)));
            w.Step("link lost", () => Signal(alice, N.P2PSub_LinkLost, 2));
            w.Step("voice is relayed again", () => alice.Send(N.VoiceChannel, Sequenced, b(2), b(0), b(1)));
            w.Step("cancel", () => Signal(alice, N.P2PSub_Cancel, 2));
            w.Step("accept after cancel", () => Signal(bob, N.P2PSub_Accept, 1));
            w.Step("request to decline", () => Signal(alice, N.P2PSub_Request, 2, "other"));
            w.Step("decline", () => Signal(bob, N.P2PSub_Decline, 1, "other"));
            w.Step("request oneself", () => Signal(alice, N.P2PSub_Request, 1, "self"));
            w.Step("request nobody", () => Signal(alice, N.P2PSub_Request, 50, "nobody"));
            w.Step("request without a token", () => Signal(alice, N.P2PSub_Request, 2, ""));
            w.Step("server messages from a client", () => { Signal(alice, N.P2PSub_ServerArmed, 2); Signal(alice, N.P2PSub_Offloaded, 2); });
            w.Step("lock", () => Ask(admin, AdminRequestMode.GlobalToggleDirectConnect));
            w.Step("request while locked", () => Signal(alice, N.P2PSub_Request, 2, "locked"));
            w.Step("admin request while locked", () => Signal(admin, N.P2PSub_Request, 2, "admin"));
        });
    }

    // ------------------------------------------------------------------ objects, ownership, scene data

    private static void Load(Client from, string id, int mode = 1, int strategy = 0, bool persist = false, bool still = false, string url = "https://a/world", string password = "pw") =>
        from.Send(N.LoadResourceChannel, ReliableOrdered, Wire(new LocalLoadResource
        {
            Mode = b(mode), LoadedNetID = id, UnlockPassword = password, CombinedURL = url, UUIDOfCreator = "someone else", IsAdminLocked = true,
            PositionX = 1, QuaternionW = 1, ScaleX = 1, ScaleY = 1, ScaleZ = 1, Persist = persist, Static = still, StaticAdminLocked = still, LoadStrategy = b(strategy),
        }.Serialize));

    private static void Objects()
    {
        Add("objects", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            void Unload(Client from, string id, int mode) => from.Send(N.UnloadResourceChannel, ReliableOrdered, b(mode), id);
            w.Step("world while locked", () => Load(alice, "w1"));
            w.Step("admin world while locked", () => Load(admin, "w2"));
            w.Step("unlock worlds", () => Ask(admin, AdminRequestMode.GlobalToggleWorlds));
            w.Step("world", () => Load(alice, "w1"));
            w.Step("same id again", () => Load(bob, "w1", url: "https://b/other"));
            w.Step("prop", () => Load(alice, "p1", mode: 0));
            w.Step("persistent and static by a player", () => Load(alice, "p2", mode: 0, persist: true, still: true));
            w.Step("persistent and static by admin", () => Load(admin, "p3", mode: 0, persist: true, still: true));
            w.Step("unknown mode", () => Load(alice, "x1", mode: 7));
            w.Step("unknown strategy", () => Load(alice, "x2", strategy: 9));
            w.Step("cut short", () => alice.Send(N.LoadResourceChannel, ReliableOrdered, b(1), "x3"));
            w.Step("id too long", () => Load(alice, new string('i', 300)));
            w.Step("late arrival", () => w.Arrive("carol", World.Carol));
            w.Step("bob unloads alice's prop", () => Unload(bob, "p1", 0));
            w.Step("alice unloads the admin's prop", () => Unload(alice, "p3", 0));
            w.Step("unload with the wrong mode", () => Unload(alice, "w1", 0));
            w.Step("unload nothing", () => Unload(alice, "none", 0));
            w.Step("lock removal", () => Ask(admin, AdminRequestMode.GlobalToggleContentRemoval));
            w.Step("bob unloads while locked", () => Unload(bob, "p2", 0));
            w.Step("alice leaves", alice.Leave);
        });
        Add("synchronized loads", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            void Ready(Client from, string id, bool ok = true) => from.Send(N.PreloadReadyChannel, ReliableOrdered, id, ok);
            w.Step("unlock worlds", () => Ask(admin, AdminRequestMode.GlobalToggleWorlds));
            w.Step("first world", () => Load(alice, "w1"));
            w.Step("prop", () => Load(alice, "p1", mode: 0));
            w.Step("synchronized", () => Load(alice, "s1", strategy: BasisPredownloadProtocol.StrategySynchronized));
            w.Step("one ready", () => Ready(alice, "s1"));
            w.Step("one failed", () => Ready(bob, "s1", false));
            w.Step("late arrival", () => w.Arrive("carol", World.Carol));
            w.Step("admin ready", () => Ready(admin, "s1"));
            w.Step("bob leaves", bob.Leave);
            var carol = w.Join("carol2", new Identity(9));
            w.Step("keep all", () => Load(alice, "s2", strategy: BasisPredownloadProtocol.StrategySynchronizedKeepAll));
            w.Step("ready for nothing", () => Ready(alice, "none"));
            w.Step("clear all", () => Load(admin, "s3", strategy: BasisPredownloadProtocol.StrategySynchronizedClearAll));
            w.Step("predownload", () => Load(alice, "d1", strategy: 3));
            w.Step("another arrival", () => w.Join("dave", new Identity(10)));
        });
        Add("static objects", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            void Modify(Client from, string id, Func<ModifyResource, ModifyResource> with) =>
                from.Send(N.ModifyResourceChannel, ReliableOrdered, Wire(with(new ModifyResource { LoadedNetID = id, Mode = 0, HasExtension = true }).Serialize));
            w.Step("prop", () => Load(alice, "p1", mode: 0));
            w.Step("freeze", () => Modify(alice, "p1", m => { m.Static = true; return m; }));
            w.Step("bob thaws", () => Modify(bob, "p1", m => m));
            w.Step("alice locks as admin", () => Modify(alice, "p1", m => { m.Static = true; m.StaticAdminLocked = true; return m; }));
            w.Step("admin locks", () => Modify(admin, "p1", m => { m.Static = true; m.StaticAdminLocked = true; return m; }));
            w.Step("alice thaws", () => Modify(alice, "p1", m => m));
            w.Step("moved", () => Modify(admin, "p1", m => { m.HasTransform = true; m.PositionX = 5; m.QuaternionW = 1; m.ScaleX = m.ScaleY = m.ScaleZ = 2; return m; }));
            w.Step("nothing", () => Modify(alice, "none", m => m));
            w.Step("late arrival", () => w.Arrive("carol", World.Carol));
            w.Step("save without permission", () => Modify(alice, "p1", m => { m.Op = ModifyResource.OpSaveToDisk; return m; }));
            w.Step("save", () => Modify(admin, "p1", m => { m.Op = ModifyResource.OpSaveToDisk; return m; }));
            w.Step("remove from disk", () => Modify(admin, "p1", m => { m.Op = ModifyResource.OpRemoveFromDisk; return m; }));
            w.Step("disk state from a client", () => Modify(alice, "p1", m => { m.Op = ModifyResource.OpDiskState; return m; }));
        });
        Add("ownership", w =>
        {
            var (_, alice, bob) = w.Crowd();
            void Own(Client from, byte channel, int player, string id) => from.Send(channel, ReliableOrdered, u(player), id);
            w.Step("ask for a free object", () => Own(alice, N.GetCurrentOwnerRequestChannel, 1, "chair"));
            w.Step("ask for an owned object", () => Own(bob, N.GetCurrentOwnerRequestChannel, 2, "chair"));
            w.Step("take", () => Own(bob, N.ChangeCurrentOwnerRequestChannel, 2, "chair"));
            w.Step("take for somebody else", () => Own(bob, N.ChangeCurrentOwnerRequestChannel, 1, "table"));
            w.Step("late arrival", () => w.Arrive("carol", World.Carol));
            w.Step("release by another", () => Own(alice, N.RemoveCurrentOwnerRequestChannel, 1, "chair"));
            w.Step("release", () => Own(bob, N.RemoveCurrentOwnerRequestChannel, 2, "chair"));
            w.Step("release nothing", () => Own(bob, N.RemoveCurrentOwnerRequestChannel, 2, "none"));
            w.Step("take again", () => Own(bob, N.ChangeCurrentOwnerRequestChannel, 2, "chair"));
            w.Step("owner leaves", bob.Leave);
        });
        Add("network ids", w =>
        {
            var (_, alice, bob) = w.Crowd();
            w.Step("new", () => alice.Send(N.netIDAssignChannel, ReliableOrdered, "door"));
            w.Step("known", () => bob.Send(N.netIDAssignChannel, ReliableOrdered, "door"));
            w.Step("second", () => bob.Send(N.netIDAssignChannel, ReliableOrdered, "window"));
            w.Step("empty", () => bob.Send(N.netIDAssignChannel, ReliableOrdered, ""));
            w.Step("late arrival", () => w.Arrive("carol", World.Carol));
        });
        foreach (var (name, channel) in new[] { ("scene data", N.SceneChannel), ("direct scene data", N.DirectSceneServerChannel) })
            Add(name, w =>
            {
                var (_, alice, _) = w.Crowd();
                foreach (var method in new[] { ReliableOrdered, ReliableUnordered, Sequenced, Unreliable, ReliableSequenced })
                    w.Step($"to all, {method}", () => alice.Send(channel, method, u(4), u(0), new byte[] { 1, 2, 3 }));
                w.Step("to bob", () => alice.Send(channel, ReliableOrdered, u(4), u(1), u(2), new byte[] { 1 }));
                w.Step("to nobody known", () => alice.Send(channel, ReliableOrdered, u(4), u(1), u(9), new byte[] { 1 }));
                w.Step("no payload", () => alice.Send(channel, ReliableOrdered, u(4), u(0)));
                w.Step("only an index", () => alice.Send(channel, ReliableOrdered, u(4)));
                w.Step("cut short", () => alice.Send(channel, ReliableOrdered, u(4), u(9), u(1)));
                w.Step("large", () => alice.Send(channel, ReliableOrdered, u(4), u(0), new byte[5000]));
                w.Step("late arrival", () => w.Arrive("carol", World.Carol));
            });
        Add("storage", w =>
        {
            var (_, alice, bob) = w.Crowd();
            ushort id = 0;
            void Store(Client from, BasisStorageOp op, string scope = "game", string key = "score", byte[]? value = null) =>
                from.Send(N.StorageChannel, ReliableOrdered, Wire(writer => BasisStorageProtocol.WriteRequest(writer, new BasisStorageRequest { Op = op, RequestId = ++id, Scope = scope, Key = key, Value = value })));
            w.Step("get nothing", () => Store(alice, BasisStorageOp.Get));
            w.Step("delete nothing", () => Store(alice, BasisStorageOp.Delete));
            w.Step("cut short", () => alice.Send(N.StorageChannel, ReliableOrdered, BasisStorageOp.Set, u(99), u(4)));
            w.Step("unanswerable", () => alice.Send(N.StorageChannel, ReliableOrdered, b(77), u(99), u(4)));
            w.Step("set", () => Store(alice, BasisStorageOp.Set, value: [1, 2, 3]));
            w.Step("get", () => Store(alice, BasisStorageOp.Get));
            w.Step("another player's view", () => Store(bob, BasisStorageOp.Get));
            w.Step("keys", () => Store(alice, BasisStorageOp.Keys));
            w.Step("usage", () => Store(alice, BasisStorageOp.Usage));
            w.Step("too large", () => Store(alice, BasisStorageOp.Set, value: new byte[20000]));
            w.Step("delete", () => Store(alice, BasisStorageOp.Delete));
            w.Step("clear", () => Store(alice, BasisStorageOp.Clear));
            w.Step("bad name", () => Store(alice, BasisStorageOp.Get, scope: " "));
        });
    }

    // ------------------------------------------------------------------ content sharing

    private static void Sharing()
    {
        void Share(Client from, string id, ContentShareType type, string url = "https://a/item", string password = "pw") =>
            from.Send(N.ContentShareChannel, ReliableOrdered, N.ContentShareSub_Drop, Wire(new ContentShareMessage { SphereNetID = id, ContentURL = url, UnlockPassword = password, ContentType = type, PositionY = 1 }.Serialize));
        void Remove(Client from, string id) => from.Send(N.ContentShareChannel, ReliableOrdered, N.ContentShareSub_Cleanup, id);
        Add("sharing", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            foreach (var type in Enum.GetValues<ContentShareType>())
                w.Step($"{type}", () => Share(alice, $"s-{type}", type));
            w.Step("portal without permission", () => Share(alice, "portal", ContentShareType.Portal, "https://a/world", "60"));
            w.Step("portal by admin", () => Share(admin, "portal", ContentShareType.Portal, "https://a/world", "0"));
            w.Step("link that is not a web address", () => Share(alice, "bad", ContentShareType.Link, "file:///etc/passwd"));
            w.Step("blank text", () => Share(alice, "blank", ContentShareType.Text, "  "));
            w.Step("same id again", () => Share(bob, "s-Prop", ContentShareType.Prop));
            w.Step("unknown type", () => Share(alice, "odd", (ContentShareType)99));
            w.Step("late arrival", () => w.Arrive("carol", World.Carol));
            w.Step("bob removes", () => Remove(bob, "s-Prop"));
            w.Step("bob removes the admin's", () => Remove(bob, "portal"));
            w.Step("remove nothing", () => Remove(bob, "none"));
            w.Step("lock props", () => Ask(admin, AdminRequestMode.GlobalToggleProps));
            w.Step("prop while locked", () => Share(alice, "locked", ContentShareType.Prop));
            w.Step("lock removal", () => Ask(admin, AdminRequestMode.GlobalToggleContentRemoval));
            w.Step("bob removes while locked", () => Remove(bob, "s-Text"));
            w.Step("alice removes while locked", () => Remove(alice, "s-Text"));
            w.Step("limit to one", () => Ask(admin, AdminRequestMode.SetGlobalResourceLimits, 1, 0, 0));
            w.Step("beyond the limit", () => Share(alice, "more", ContentShareType.Text, "hello"));
            w.Step("sharer leaves", alice.Leave);
        });
    }

    // ------------------------------------------------------------------ administration

    private static void Administration()
    {
        object[] walk = [b(7), 1.5f, 2f, 3f, -9f, b(1)];
        var requests = new (string Scenario, AdminRequestMode Mode, object[][] Payloads)[]
        {
            ("moderation", AdminRequestMode.Message, [[u(2), "hello"], [u(99), "hello"]]),
            ("moderation", AdminRequestMode.MessageAll, [["hello all"]]),
            ("moderation", AdminRequestMode.TeleportAll, [[u(0)]]),
            ("moderation", AdminRequestMode.TeleportPlayer, [[u(2)], [u(99)]]),
            ("moderation", AdminRequestMode.RenamePlayer, [[u(2), "Robert"], [u(2), " "], [u(99), "Nobody"]]),
            ("moderation", AdminRequestMode.ForceAvatar, [[u(2), "https://a/avatar", "pw", b(0)], [u(2), "", "", b(0)], [u(99), "https://a/avatar", "", b(0)]]),
            ("moderation", AdminRequestMode.ForceAvatarAll, [["https://a/avatar", "pw", b(1)]]),
            ("moderation", AdminRequestMode.SetLocomotionOverride, [[u(2), .. walk], [u(99), .. walk], [u(2), b(0), 0f, 0f, 0f, 0f, b(0)]]),
            ("moderation", AdminRequestMode.SetLocomotionOverrideAll, [walk]),
            ("moderation", AdminRequestMode.SetFullQualityBroadcast, [[u(2), true], [u(2), false]]),
            ("moderation", AdminRequestMode.SetVoiceMute, [[World.Bob.Did, true], [World.Bob.Did, false]]),
            ("moderation", AdminRequestMode.SetTextMute, [[World.Bob.Did, true], [World.Bob.Did, false]]),
            ("moderation", AdminRequestMode.Kick, [["nobody", "reason"], [World.Bob.Did, ""], [World.Bob.Did, "reason"]]),
            ("bans", AdminRequestMode.UnBanIP, [["203.0.113.9"]]),
            ("bans", AdminRequestMode.Ban, [["", "reason"], ["nobody", "reason"], [World.Admin.Did, "self"]]),
            ("bans", AdminRequestMode.IpAndBan, [["nobody", "reason"], [World.Bob.Did, "reason"]]),
            ("permissions", AdminRequestMode.GetPermissions, [[]]),
            ("permissions", AdminRequestMode.QueryPermission, [[u(0), b(0), "basis.moderation.kick"], [u(2), b(0), "basis.moderation.kick"], [u(0), b(1), "moderator"], [u(99), b(0), "x"], [u(0), b(0), ""]]),
            ("permissions", AdminRequestMode.CreateGroup, [["helpers"]]),
            ("permissions", AdminRequestMode.SetGroupNode, [["helpers", "basis.moderation.kick", true]]),
            ("permissions", AdminRequestMode.SetGroupParent, [["helpers", "default", true]]),
            ("permissions", AdminRequestMode.SetUserGroup, [[World.Bob.Did, "helpers", true], [World.Bob.Did, "helpers", false]]),
            ("permissions", AdminRequestMode.SetUserNode, [[World.Bob.Did, "basis.moderation.mute", true], [World.Bob.Did, "basis.moderation.mute", false]]),
            ("permissions", AdminRequestMode.DeleteGroup, [["helpers"]]),
            ("settings", AdminRequestMode.SetServerName, [["New name"], [new string('n', 100)]]),
            ("settings", AdminRequestMode.SetServerMotd, [["New motd"]]),
            ("settings", AdminRequestMode.SetGlobalPeerLimit, [[50], [0]]),
            ("settings", AdminRequestMode.SetGlobalCameraPolicy, [[b(5)], []]),
            ("settings", AdminRequestMode.SetGlobalHeadlessAudio, [[true], [true], []]),
            ("settings", AdminRequestMode.SetGlobalHeadlessDisallow, [[true], [false], []]),
            ("settings", AdminRequestMode.SetGlobalCrashReporting, [[false], [true]]),
            ("settings", AdminRequestMode.SetGlobalAudioRangeLimits, [[10f, 20f], [-1f, 1e9f]]),
            ("settings", AdminRequestMode.SetGlobalAvatarScaleLimits, [[0.5f, 3f], [5f, 1f]]),
            ("settings", AdminRequestMode.SetGlobalLocomotionPolicy, [walk, [b(0), 1f, 1f, 1f, 1f, b(0)]]),
            ("settings", AdminRequestMode.SetGlobalResourceLimits, [[5], [5, 30, 60], [-1, -1, -1]]),
            ("settings", AdminRequestMode.SetGlobalReductionSettings, [[60, 2, 0.01f, 3f, 5f, 15f, 35f, true, 3, 200, false, true, false, -2, 1]]),
            ("settings", AdminRequestMode.SetGlobalImageBandwidth, [[100, 50, 200], [-1, -1, 5]]),
            ("media settings", AdminRequestMode.SetGlobalImageMaxResolution, [[b(8)], [b(99)], []]),
            ("media settings", AdminRequestMode.SetGlobalVideoClipMaxSize, [[u(200)], [u(1)], []]),
            ("media settings", AdminRequestMode.SetGlobalVideoClipMaxPerPlayer, [[b(5)], [b(0)], []]),
            ("media settings", AdminRequestMode.SetGlobalOpusPacketLoss, [[b(20)], [b(20)], [b(200)], []]),
            ("media settings", AdminRequestMode.SetGlobalOpusFrameDuration, [[b(40)], [b(30)], []]),
            ("media settings", AdminRequestMode.SetGlobalOpusBitrate, [[32000], [1], [0], []]),
            ("media settings", AdminRequestMode.SetUserOpusBitrate, [[u(2), 24000], [u(2), 0], []]),
            ("lists", AdminRequestMode.AddAllowlist, [[World.Bob.Did], [World.Bob.Did], [""]]),
            ("lists", AdminRequestMode.GetAllowlist, [[]]),
            ("lists", AdminRequestMode.RemoveAllowlist, [[World.Bob.Did], [World.Bob.Did]]),
            ("lists", AdminRequestMode.AddAllowlistEveryone, [[]]),
            ("lists", AdminRequestMode.SetAllowlistMode, [[b(1)], [b(3)], [b(0)], [b(9)]]),
            ("lists", AdminRequestMode.AddDefaultLibraryItem, [[b(1), "https://a/world", "pw"], [b(9), "https://a/world", "pw"], [b(1), "", ""]]),
            ("lists", AdminRequestMode.RemoveDefaultLibraryItem, [["https://a/world"], ["https://a/world"]]),
            ("lists", AdminRequestMode.GetProtectionSettings, [[]]),
            ("lists", AdminRequestMode.SetProtectionSettings, [[u(1), "MaxPendingLogins", 100d], [u(1), "Unknown", 1d], [u(3)]]),
            ("logs", AdminRequestMode.DeleteAllLogs, [[]]),
        };
        foreach (var group in requests.GroupBy(r => r.Scenario))
            Add($"admin {group.Key}", w =>
            {
                var (admin, alice, _) = w.Crowd();
                foreach (var (_, mode, payloads) in group)
                {
                    w.Step($"{mode} without permission", () => Ask(alice, mode, payloads[0]));
                    for (int i = 0; i < payloads.Length; i++) w.Step($"{mode} {i + 1}", () => Ask(admin, mode, payloads[i]));
                }
                w.Step("late arrival", () => w.Arrive("carol", World.Carol));
            });
        Add("admin toggles", w =>
        {
            var (admin, alice, _) = w.Crowd();
            foreach (var mode in Enum.GetValues<AdminRequestMode>().Where(m => m.ToString().StartsWith("GlobalToggle")))
            {
                w.Step($"{mode} without permission", () => Ask(alice, mode));
                w.Step($"{mode}", () => Ask(admin, mode));
            }
            w.Step("late arrival", () => w.Arrive("carol", World.Carol));
        });
        // Messages only the server sends, and numbers nobody uses: neither may do anything.
        var handled = requests.Select(r => r.Mode).ToHashSet();
        Add("admin answers from a client", w =>
        {
            var (admin, _, _) = w.Crowd();
            foreach (var mode in Enum.GetValues<AdminRequestMode>().Where(m => !handled.Contains(m) && !m.ToString().StartsWith("GlobalToggle") && !AskedElsewhere.Contains(m)))
                w.Step($"{mode}", () => Ask(admin, mode));
            w.Step("unknown request", () => Ask(admin, (AdminRequestMode)250));
            w.Step("empty request", () => admin.Send(N.AdminChannel, ReliableOrdered));
        });
        Add("logs", w =>
        {
            var (admin, alice, _) = w.Crowd();
            w.Step("without permission", () => Ask(alice, AdminRequestMode.RequestAllLogs));
            // The archives hold different log lines; what matters is that one arrives and ends well.
            Ask(admin, AdminRequestMode.RequestAllLogs);
            w.PumpFor(1500);
            w.Record("archive", admin.Take().Select(l => l.Split(' ')[3][..2]).Distinct().Order());
        });
        Add("odd messages", w =>
        {
            var (_, alice, _) = w.Crowd();
            w.Step("server bound", () => alice.Send(N.ServerBoundChannel, ReliableOrdered, b(1)));
            w.Step("statistics without permission", () => alice.Send(N.ServerStatisticsChannel, ReliableOrdered, true));
            w.Step("supply from a client", () => alice.Send(N.RegistryControlChannel, ReliableOrdered, N.RegistrySub_Supply, u(0)));
            w.Step("server-only channel", () => alice.Send(N.metaDataChannel, ReliableOrdered, b(1)));
            w.Step("subscribe to nothing", () => alice.Send(N.RegistryControlChannel, ReliableOrdered, N.RegistrySub_Subscribe, u(0)));
            for (byte channel = 1; channel < N.TotalChannels; channel++)
            {
                byte target = channel;
                w.Step($"empty on {Inventory.ChannelName(channel)}", () => alice.Send(target, ReliableOrdered));
            }
        });
        Add("statistics", w =>
        {
            var (admin, alice, _) = w.Crowd();
            w.Step("without permission", () => alice.Send(N.ServerStatisticsChannel, ReliableOrdered, true));
            w.Step("first", () => admin.Send(N.ServerStatisticsChannel, ReliableOrdered, true));
            w.Step("chat", () => alice.Send(N.ChatChannel, ReliableOrdered, u(2), Encoding.UTF8.GetBytes("hi"), true));
            w.Step("second", () => admin.Send(N.ServerStatisticsChannel, ReliableOrdered, true));
            w.Step("off", () => admin.Send(N.ServerStatisticsChannel, ReliableOrdered, false));
        });
    }

    private static readonly HashSet<AdminRequestMode> AskedElsewhere =
    [
        AdminRequestMode.UnBan, AdminRequestMode.EnableAnnounceMode, AdminRequestMode.DisableAnnounceMode, AdminRequestMode.EnableShoutMode,
        AdminRequestMode.DisableShoutMode, AdminRequestMode.GetMuteState, AdminRequestMode.RequestAllLogs,
    ];

    // ------------------------------------------------------------------ HTTP

    private static void Http()
    {
        Add("rest", w =>
        {
            void Call(string step, string method, string path, string? body = null, string? key = $"Bearer {World.ApiKey}") =>
                w.Step(step, () => { var result = w.Http(w.ApiPort, method, path, body, key); w.Record($"{step} (answer)", [result.ToString()]); });
            const string world = """{"url":"https://a/world","password":"pw"}""";
            Call("no key", "GET", "/api/players", key: null);
            Call("wrong key", "GET", "/api/players", key: "Bearer nope");
            Call("lower case scheme", "GET", "/api/players", key: $"bearer {World.ApiKey}");
            Call("nobody", "GET", "/api/players");
            w.Join("alice", World.Alice);
            w.Step("alice arrives", () => { });
            Call("one player", "GET", "/api/players");
            foreach (var path in new[] { "/", "/api", "/api/", "/api/nope", "/other/players", "/api/players/x", "/api/worlds/x" }) Call($"GET {path}", "GET", path);
            foreach (var (method, path) in new[] { ("POST", "/api/players"), ("GET", "/api/announce"), ("PUT", "/api/worlds"), ("GET", "/api/worlds/switch"), ("PATCH", "/nope") }) Call($"{method} {path}", method, path);
            foreach (var body in new[]
            {
                "", "{", "[]", "{}", """{"url":1}""", """{"url":""}""", """{"url":"https://a/w"}""", """{"url":"http://a/w","password":"p"}""", """{"url":"https://a/w","password":1}""",
                """{"url":"https://a/w","password":""}""", """{"url":"https://a/w","password":"p","strategy":"x"}""", """{"url":"https://a/w","password":"p","strategy":1}""", """{"url":"HTTPS://a/w#"}""",
            }) Call($"load {body}", "POST", "/api/worlds", body);
            Call("load", "POST", "/api/worlds", world);
            Call("load with the password in the address", "POST", "/api/worlds", """{"url":" https://a/w#aGVsbG8= ","persistent":true}""");
            Call("load with an escaped fragment", "POST", "/api/worlds", """{"url":"https://a/w%23plain","strategy":"predownload"}""");
            Call("worlds", "GET", "/api/worlds");
            Call("unload nothing", "DELETE", "/api/worlds/none");
            foreach (var body in new[] { "{}", """{"message":1}""", """{"message":""}""", $$"""{"message":"{{new string('m', 513)}}"}""", """{"message":"hi \"all\" \u3042"}""", $$"""{"message":"{{new string('m', 400)}}"}""" }) Call($"announce {body[..Math.Min(40, body.Length)]} {body.Length}", "POST", "/api/announce", body);
            Call("announce to alice", "POST", $"/api/announce/{World.Alice.Did}", """{"message":"hi"}""");
            Call("announce to nobody", "POST", "/api/announce/nobody", """{"message":"hi"}""");
            foreach (var extra in new[] { "\"delay\":-1", "\"delay\":301", "\"delay\":\"1\"", "\"announceMessage\":1" }) Call($"switch with {extra}", "POST", "/api/worlds/switch", $$"""{"url":"https://a/next","password":"p",{{extra}}}""");
            Call("switch", "POST", "/api/worlds/switch", """{"url":"https://a/next","password":"p","announceMessage":"moving","delay":null}""");
            Call("worlds while switching", "GET", "/api/worlds");
            Call("clear", "DELETE", "/api/worlds");
            Call("worlds after clearing", "GET", "/api/worlds");
        });
        Add("health", w =>
        {
            foreach (var (method, path) in new[] { ("GET", "/health"), ("GET", "/health/"), ("GET", "/"), ("POST", "/health"), ("GET", "/api/players") })
            {
                var result = w.Http(w.HealthPort, method, path, authorization: null);
                w.Record($"{method} {path}", [$"{result.Status} [{result.Allow}] body={result.Body.Length > 0}"]);
            }
        });
    }

    // ------------------------------------------------------------------ helpers

    private static void Ask(Client from, AdminRequestMode mode, params object[] fields) => from.Send(N.AdminChannel, ReliableOrdered, [mode, .. fields]);
    private static void Tell(Client from, byte type, params object[] fields) => from.Send(N.EventsChannel, ReliableOrdered, [type, .. fields]);
    private static void Tell(Client from, object[] fields) => from.Send(N.EventsChannel, ReliableOrdered, fields);

    private static byte[] Wire(Action<NetDataWriter> serialize)
    {
        var writer = new NetDataWriter();
        serialize(writer);
        return writer.CopyData();
    }

    private static byte[] ToBytes(this long value) => BitConverter.GetBytes(value);
}
