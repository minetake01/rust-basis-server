using System.Net;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
using Basis.Network.Core;
using Basis.Network.Server.Generic;
using static Basis.Network.Core.DeliveryMethod;
using static BasisNetworkCore.Serializable.SerializableBasis;
using static SerializableBasis;
using N = Basis.Network.Core.BasisNetworkCommons;

namespace Parity;

/// Plugin messages, shared media and what survives a restart.
public static partial class Scenarios
{
    private static byte[] Id(byte value) => Enumerable.Repeat(value, 16).ToArray();

    // ------------------------------------------------------------------ plugin messages

    private static void PluginMessages()
    {
        var key = Enumerable.Repeat((byte)5, 32).ToArray();
        Add("content keys", w =>
        {
            var (_, alice, bob) = w.Crowd();
            const string name = BasisContentKeyProtocol.MessageName;
            w.Step("own", () => alice.SendPlugin(name, BasisContentKeyProtocol.OpOwn, Id(1), Id(2)));
            w.Step("bob asks", () => bob.SendPlugin(name, BasisContentKeyProtocol.OpRequest, 7u, u(1), Id(1), key));
            w.Step("bob asks for something unknown", () => bob.SendPlugin(name, BasisContentKeyProtocol.OpRequest, 8u, u(1), Id(9), key));
            w.Step("bob asks for something of nobody", () => bob.SendPlugin(name, BasisContentKeyProtocol.OpRequest, 9u, u(50), Id(9), key));
            w.Step("alice grants", () => alice.SendPlugin(name, BasisContentKeyProtocol.OpGrant, u(2), 7u, key, new byte[12], u(20), new byte[20]));
            w.Step("bob complains about the owner", () => bob.SendPlugin(name, BasisContentKeyProtocol.OpBad, u(1), Id(2)));
            w.Step("bob asks again", () => bob.SendPlugin(name, BasisContentKeyProtocol.OpRequest, 10u, u(1), Id(1), key));
            w.Step("alice denies", () => alice.SendPlugin(name, BasisContentKeyProtocol.OpDeny, u(2), 10u, BasisContentKeyProtocol.ReasonUnknown));
            w.Step("bob has it", () => bob.SendPlugin(name, BasisContentKeyProtocol.OpHave, Id(2)));
            w.Step("bob drops it", () => bob.SendPlugin(name, BasisContentKeyProtocol.OpDrop, Id(2)));
            w.Step("bob asks once more", () => bob.SendPlugin(name, BasisContentKeyProtocol.OpRequest, 11u, u(1), Id(1), key));
            w.Step("owner leaves", alice.Leave);
            w.Step("unknown operation", () => bob.SendPlugin(name, b(99)));
        });
        Add("keys kept by the server", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            var keys = new Dictionary<Client, BasisContentKeyPeer>();
            foreach (var client in new[] { admin, alice, bob })
            {
                var peer = new BasisContentKeyPeer(write => { client.SendPlugin(BasisContentKeyProtocol.MessageName, Wire(write)); return true; }, work => work());
                client.OnPlugin = (name, body) => { if (name == BasisContentKeyProtocol.MessageName) peer.Handle(new NetDataReader(body)); };
                keys[client] = peer;
            }
            void Resolve(string step, Client client, ushort origin, string url)
            {
                var grant = keys[client].ResolveAsync(origin, BasisContentKeyProtocol.ContentId(url, ""));
                w.PumpUntil(() => grant.IsCompleted, 20_000);
                w.Step(step, () => { });
                w.Record($"{step} (keys)", [grant.IsCompleted && grant.Result != null ? Convert.ToHexString(grant.Result) : "none"]);
            }
            string good = Bee.Url("good"), wrong = Bee.Url("wrong"), mine = "https://a/mine";
            w.Step("unlock worlds", () => Ask(admin, AdminRequestMode.GlobalToggleWorlds));
            w.Step("load with the password", () => Load(alice, "w1", url: good, password: Bee.Password));
            Resolve("bob opens it", bob, BasisContentKeyProtocol.ServerOrigin, good);
            w.Step("load again", () => Load(bob, "w2", url: good, password: "another"));
            var grant = BasisServerBeeKeys.Derive("x", [Id(3), Id(4)]);
            keys[alice].Own(BasisContentKeyProtocol.ContentId(mine, ""), () => Task.FromResult<byte[]>(grant)!);
            w.Step("load with own keys", () => Load(alice, "w3", url: mine, password: BasisContentKeyProtocol.RequestPrefix));
            w.Step("save it", () => admin.Send(N.ModifyResourceChannel, ReliableOrdered, Wire(new ModifyResource { LoadedNetID = "w3", Mode = 1, Op = ModifyResource.OpSaveToDisk, HasExtension = true }.Serialize)));
            w.PumpFor(300);
            w.Step("alice leaves", alice.Leave);
            Resolve("bob opens what she left", bob, 1, mine);
            w.Step("load with keys instead of a password", () => Load(bob, "w4", url: "https://a/token", password: BasisContentKeyProtocol.Token(grant)));
            Resolve("admin opens it", admin, BasisContentKeyProtocol.ServerOrigin, "https://a/token");
            w.Step("library", () => Ask(admin, AdminRequestMode.AddDefaultLibraryItem, b(1), wrong, "not the password"));
        });
        Add("avatar hosting", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            const string name = BasisAvatarHostProtocol.MessageName;
            void Request(string step, Client from, uint number, long start, int length, byte id = 1, byte flags = 0) =>
                w.Step(step, () => from.SendPlugin(name, BasisAvatarHostProtocol.OpRequest, number, Id(id), start.ToBytes(), length, flags));
            void Chunk(string step, uint fetch, int offset, byte[] data) =>
                w.Step(step, () => alice.SendPlugin(name, BasisAvatarHostProtocol.OpOwnerChunk, fetch, offset, data.Length, data));
            void Offer(string step, Client from, byte id, long length) => w.Step(step, () => from.SendPlugin(name, BasisAvatarHostProtocol.OpOffer, Id(id), length.ToBytes(), BasisAvatarHostProtocol.FlagDirect));
            Offer("offer", alice, 1, 100_000);
            Offer("offer another length", alice, 1, 5);
            Offer("bob has it too", bob, 1, 100_000);
            Offer("offer nothing", bob, 2, 0);
            for (byte id = 10; id < 14; id++) Offer($"offer {id}", bob, id, 50);
            Request("own file", alice, 1, 0, 10);
            Request("request", admin, 2, 0, 20_000);
            Chunk("first part", 1, 0, new byte[16_384]);
            Request("bob joins in", bob, 3, 0, 20_000);
            Chunk("second part", 1, 16_384, new byte[3616]);
            Request("from memory", bob, 4, 0, 20_000);
            Request("outside", bob, 5, 99_999, 2);
            Request("unknown", bob, 6, 0, 2, id: 77);
            Request("another", admin, 7, 5, 100, flags: BasisAvatarHostProtocol.FlagDirect);
            w.Step("owner cannot", () => alice.SendPlugin(name, BasisAvatarHostProtocol.OpOwnerFailed, 2u));
            Request("one more", admin, 8, 6, 100);
            Chunk("out of order", 3, 50, new byte[10]);
            Request("and again", admin, 9, 7, 100);
            void AskFor(Client from, ushort owner) => from.SendPlugin(name, BasisAvatarHostProtocol.OpAskShare, owner, "https://a/avatar");
            void Answer(bool yes, byte id = 1) => alice.SendPlugin(name, yes ? [BasisAvatarHostProtocol.OpShareAnswer, u(2), "https://a/avatar", true, Id(id), true] : [BasisAvatarHostProtocol.OpShareAnswer, u(2), "https://a/avatar", false]);
            w.Step("bob asks alice", () => AskFor(bob, 1));
            w.Step("bob asks twice", () => AskFor(bob, 1));
            w.Step("alice agrees", () => Answer(true));
            w.Step("alice agrees again", () => Answer(true));
            w.Step("bob asks once more", () => AskFor(bob, 1));
            w.Step("alice names something else", () => Answer(true, 5));
            w.Step("bob asks yet again", () => AskFor(bob, 1));
            w.Step("alice declines", () => Answer(false));
            w.Step("requests locked", () => Ask(admin, AdminRequestMode.GlobalToggleAvatarShareRequests));
            w.Step("bob asks in vain", () => AskFor(bob, 1));
            w.Step("hosting locked", () => Ask(admin, AdminRequestMode.GlobalToggleAvatarHosting));
            Offer("offer while locked", bob, 3, 50);
            w.Step("hosting unlocked", () => Ask(admin, AdminRequestMode.GlobalToggleAvatarHosting));
            Offer("offer again", alice, 1, 100_000);
            w.Step("withdraw", () => alice.SendPlugin(name, BasisAvatarHostProtocol.OpWithdraw, Id(1)));
            Request("withdrawn", admin, 20, 0, 20_000);
            foreach (byte op in new[] { BasisAvatarHostProtocol.OpOfferResult, BasisAvatarHostProtocol.OpFetch, BasisAvatarHostProtocol.OpChunk, BasisAvatarHostProtocol.OpFailed, BasisAvatarHostProtocol.OpShareAsked, BasisAvatarHostProtocol.OpShareAnswered, BasisAvatarHostProtocol.OpUseDirect, BasisAvatarHostProtocol.OpDirectRequest, BasisAvatarHostProtocol.OpDirectChunk, BasisAvatarHostProtocol.OpDirectFailed })
                w.Step($"operation {op}", () => alice.SendPlugin(name, op, Id(1)));
            Offer("last offer", alice, 1, 100_000);
            Request("last request", admin, 21, 0, 500);
            w.Step("owner leaves", alice.Leave);
        });
        Add("screen share", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            const string control = BasisScreenShareProtocol.ControlMessage;
            object[] info = [u(1280), u(720), b(30), false, "Desk"], pose = [0f, 1f, 2f, 0f, 0f, 0f, 1f, 1f], far = [5f, 1f, 2f, 0f, 0f, 0f, 1f, 2f];
            void Frame(string step, uint number, bool isKey, int index, int count, byte kind = 0) => w.Step(step, () =>
                alice.SendPlugin(BasisScreenShareProtocol.MediaMessage, [number, b(kind), b(isKey ? 1 : 0), u(index), u(count), .. index == 0 ? new object[] { 0L.ToBytes(), (count - 1) * BasisScreenShareProtocol.MaxChunkPayload + 3 } : [], new byte[] { 1, 2, 3 }]));
            w.Step("start", () => alice.SendPlugin(control, [BasisScreenShareProtocol.StartSub, .. info, .. pose]));
            w.Step("start with nonsense", () => bob.SendPlugin(control, [BasisScreenShareProtocol.StartSub, .. info, 0f, 0f, 0f, 0f, 0f, 0f, 0f, 0f]));
            w.Step("late arrival", () => w.Arrive("carol", World.Carol));
            Frame("nobody watches", 1, true, 0, 1);
            w.Step("bob watches", () => bob.SendPlugin(control, BasisScreenShareProtocol.WatchSub, u(1), true));
            Frame("not a whole picture", 2, false, 0, 1);
            Frame("a whole picture", 3, true, 0, 2);
            Frame("its other half", 3, true, 1, 2);
            Frame("the next", 4, false, 0, 1);
            Frame("sound", 1, false, 0, 1, BasisScreenShareProtocol.KindAudio);
            Frame("wrong count", 5, false, 3, 2);
            w.Step("bob wants a whole picture", () => bob.SendPlugin(control, BasisScreenShareProtocol.KeyframeSub, u(1)));
            w.Step("other size", () => alice.SendPlugin(control, [BasisScreenShareProtocol.InfoSub, u(640), u(480), b(60), true, new string('t', 100)]));
            w.Step("moved by the sharer", () => alice.SendPlugin(control, [BasisScreenShareProtocol.PoseSub, .. far]));
            w.Step("moved by bob", () => bob.SendPlugin(control, [BasisScreenShareProtocol.MoveSub, u(1), .. pose]));
            w.Step("subscribing", () => bob.Subscribe(control, BasisScreenShareProtocol.MediaMessage));
            w.Step("bob stops watching", () => bob.SendPlugin(control, BasisScreenShareProtocol.WatchSub, u(1), false));
            w.Step("lock without permission", () => bob.SendPlugin(control, BasisScreenShareProtocol.LockSub, true));
            w.Step("lock", () => admin.SendPlugin(control, BasisScreenShareProtocol.LockSub, true));
            w.Step("start while locked", () => alice.SendPlugin(control, [BasisScreenShareProtocol.StartSub, .. info, .. pose]));
            w.Step("unlock", () => admin.SendPlugin(control, BasisScreenShareProtocol.LockSub, false));
            w.Step("start again", () => alice.SendPlugin(control, [BasisScreenShareProtocol.StartSub, .. info, .. pose]));
            w.Step("bob watches again", () => bob.SendPlugin(control, BasisScreenShareProtocol.WatchSub, u(1), true));
            w.Step("viewer leaves", bob.Leave);
            w.Step("stop", () => alice.SendPlugin(control, BasisScreenShareProtocol.StopSub));
            foreach (byte op in new[] { BasisScreenShareProtocol.AcceptedSub, BasisScreenShareProtocol.RefusedSub, BasisScreenShareProtocol.AnnounceSub, BasisScreenShareProtocol.EndedSub, BasisScreenShareProtocol.ViewersSub, BasisScreenShareProtocol.PolicySub, BasisScreenShareProtocol.CongestionSub })
                w.Step($"operation {op}", () => alice.SendPlugin(control, op, u(1)));
        });
        Add("screen share limit", w =>
        {
            var (_, alice, bob) = w.Crowd();
            foreach (var (name, client) in new[] { ("first", alice), ("second", bob) })
                w.Step(name, () => client.SendPlugin(BasisScreenShareProtocol.ControlMessage, BasisScreenShareProtocol.StartSub, u(1280), u(720), b(30), false, "Desk", 0f, 1f, 2f, 0f, 0f, 0f, 1f, 1f));
        }, ("ScreenShareMaxConcurrent", "1"));
        Add("downloads in progress", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            const string name = BasisPredownloadProtocol.MessageName;
            // Progress is sent four times a second, so each step gets its own turn.
            void Step(string step, Action act) => w.Step(step, () => { act(); w.PumpFor(400); });
            Step("two listen", () => { admin.Subscribe(name); alice.Subscribe(name); });
            Step("unlock worlds", () => Ask(admin, AdminRequestMode.GlobalToggleWorlds));
            Step("download", () => Load(alice, "d1", strategy: 3));
            Step("admin has it", () => admin.SendPlugin(name, BasisPredownloadProtocol.OpDone, "d1", true));
            Step("alice failed", () => alice.SendPlugin(name, BasisPredownloadProtocol.OpDone, "d1", false));
            Step("bob is not asked", () => bob.SendPlugin(name, BasisPredownloadProtocol.OpDone, "d1", true));
            Step("bob listens", () => bob.Subscribe(name));
            Step("bob listens again", () => bob.Subscribe(name));
            Step("bob cancels", () => bob.SendPlugin(name, BasisPredownloadProtocol.OpCancel, "d1"));
            Step("alice cancels", () => alice.SendPlugin(name, BasisPredownloadProtocol.OpCancel, "d1"));
            Step("another download", () => Load(alice, "d2", strategy: 3));
            Step("the same again", () => Load(bob, "d3", strategy: 3));
            Step("loaded for real", () => Load(alice, "w1"));
            Step("synchronized", () => Load(alice, "s1", strategy: BasisPredownloadProtocol.StrategySynchronized));
            Step("status", () => bob.SendPlugin(name, BasisPredownloadProtocol.OpStatus, "s1"));
            Step("one ready", () => alice.Send(N.PreloadReadyChannel, ReliableOrdered, "s1", true));
            Step("bob leaves", bob.Leave);
            Step("the last fails", () => admin.Send(N.PreloadReadyChannel, ReliableOrdered, "s1", false));
            Step("synchronized again", () => Load(alice, "s2", strategy: BasisPredownloadProtocol.StrategySynchronizedKeepAll));
            Step("admin cancels it", () => admin.SendPlugin(name, BasisPredownloadProtocol.OpCancel, "s2"));
            Step("progress from a client", () => alice.SendPlugin(name, BasisPredownloadProtocol.OpProgress, "s2"));
            Step("end from a client", () => alice.SendPlugin(name, BasisPredownloadProtocol.OpClosed, "s2"));
        });
        Add("downloads and silence", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            const string name = BasisPredownloadProtocol.MessageName;
            w.Step("everybody listens", () => { foreach (var client in new[] { admin, alice, bob }) client.Subscribe(name); });
            w.Step("synchronized", () => { Load(alice, "s1", mode: 0, strategy: BasisPredownloadProtocol.StrategySynchronized); w.PumpFor(400); });
            w.PumpFor(15_000);
            w.Step("only bob is heard of", () => bob.SendPlugin(name, BasisPredownloadProtocol.OpStatus, "s1"));
            w.Step("the others are given up on", () => w.PumpFor(8000));
            w.Step("alice is back", () => { alice.SendPlugin(name, BasisPredownloadProtocol.OpStatus, "s1"); w.PumpFor(400); });
        });
    }

    // ------------------------------------------------------------------ pictures and clips

    private static byte[] Picture(byte id, int chunks, float x = 0) => Payload.Of(b(1), Id(id), u(1), b(5), Encoding.UTF8.GetBytes("alice"), 64, 32, 300, chunks, x, 1f, 2f, 0f, 0f, 0f, 1f, 7);
    private static byte[] Piece(byte op, byte id, int index) => Payload.Of(op, Id(id), index, 100, Enumerable.Repeat(b(index + 1), 100).ToArray());
    private static byte[] Animation(byte id, int chunks) => Payload.Of(b(6), Id(id), b(1), 200, chunks, 0L.ToBytes());
    private static byte[] Clip(byte id, int bytes, byte flags = 0, string name = "clip") => Payload.Of(b(1), Id(id), bytes, b(0), flags, 0f, 1f, 2f, 0f, 0f, 0f, 1f, 1f, u(name.Length), Encoding.UTF8.GetBytes(name));
    private static byte[] ClipPiece(byte id, int index, int length) => Payload.Of(b(2), Id(id), index, Enumerable.Repeat(b(index + 1), length).ToArray());

    private static void SharedMedia()
    {
        const string images = BasisNetworkImageCache.ImageManagerIdentifier, clips = BasisNetworkClipCache.ClipShareIdentifier;
        void Name(World w, Client client, string name) => w.Step("name", () => client.Send(N.netIDAssignChannel, ReliableOrdered, name));
        Add("pictures", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            ushort[] all = [], near = [0], self = [2];
            Name(w, alice, images);
            void Say(string step, Client from, ushort[] to, byte[] payload) => w.Step(step, () => from.Share(images, to, payload));
            Say("header", alice, near, Picture(1, 2));
            Say("second half", alice, near, Piece(2, 1, 1));
            Say("somebody else's half", bob, near, Piece(2, 1, 0));
            Say("first half", alice, near, Piece(2, 1, 0));
            Say("moved by the admin", admin, all, Payload.Of(b(3), Id(1), 9f, 9f, 9f, 0f, 0f, 0f, 1f, 2f));
            Say("bob wants it", bob, self, Payload.Of(b(10), Id(1)));
            Say("bob wants it again", bob, self, Payload.Of(b(10), Id(1)));
            Say("animation", alice, near, Animation(1, 1));
            Say("animation data", alice, near, Piece(7, 1, 0));
            Say("to everybody", alice, all, Picture(2, 1));
            Say("all of it", alice, all, Piece(2, 2, 0));
            w.Step("late arrival", () => w.Arrive("carol", World.Carol));
            w.Step("animations locked", () => Ask(admin, AdminRequestMode.GlobalToggleGifs));
            Say("animation while locked", alice, near, Animation(2, 1));
            Say("admin may", admin, near, Picture(3, 1));
            w.Step("animations unlocked", () => Ask(admin, AdminRequestMode.GlobalToggleGifs));
            Say("bob removes it", bob, all, Payload.Of(b(4), Id(2)));
            Say("alice removes it", alice, all, Payload.Of(b(4), Id(2)));
            foreach (byte op in new byte[] { 8, 9, 11 }) Say($"operation {op}", bob, all, Payload.Of(op, Id(1), b(1)));
            Say("alice keeps hers here", alice, [1], Payload.Of(b(12), Id(0), true));
            w.Step("alice leaves", alice.Leave);
            Say("bob is far", bob, all, Payload.Of(b(4), Id(1)));
            Say("bob does not keep his", bob, self, Payload.Of(b(12), Id(0), false));
            Say("bob shares", bob, near, Picture(5, 1));
            Say("bob's data", bob, near, Piece(2, 5, 0));
            w.Step("bob leaves", bob.Leave);
        });
        Add("clips", w =>
        {
            var (admin, alice, bob) = w.Crowd();
            const int bytes = 16 * 1024 + 10;
            ushort[] all = [], me = [1], self = [2];
            Name(w, alice, clips);
            void Say(string step, Client from, ushort[] to, byte[] payload) => w.Step(step, () => from.Share(clips, to, payload));
            Say("bob is ready", bob, self, Payload.Of(b(9), Id(0)));
            Say("offer", alice, me, Clip(1, bytes));
            Say("end", alice, me, ClipPiece(1, 1, 10));
            Say("wrong length", alice, me, ClipPiece(1, 0, 10));
            Say("bob asks too early", bob, self, Payload.Of(b(8), Id(1)));
            Say("beginning", alice, me, ClipPiece(1, 0, 16 * 1024));
            Say("bob asks", bob, self, Payload.Of(b(8), Id(1)));
            Say("bob misses something", bob, self, Payload.Of(b(5), Id(1), u(2), 1, 7));
            Say("moved", bob, all, Payload.Of(b(4), Id(1), 5f, 5f, 5f, 0f, 0f, 0f, 1f, 1f));
            Say("admin is ready", admin, [0], Payload.Of(b(9), Id(0)));
            Say("too long a name", alice, me, Clip(2, 5, name: new string('n', 200)));
            Say("unknown flags", alice, me, Clip(2, 5, flags: 4));
            Say("protected", alice, me, Clip(2, 5, flags: 1));
            Say("bob removes the protected one", bob, all, Payload.Of(b(3), Id(2)));
            Say("alice removes it", alice, all, Payload.Of(b(3), Id(2)));
            for (byte id = 10; id < 13; id++) Say($"offer {id}", alice, me, Clip(id, 5));
            w.Step("clips locked", () => Ask(admin, AdminRequestMode.GlobalToggleVideoClips));
            Say("offer while locked", bob, self, Clip(20, 5));
            w.Step("clips unlocked", () => Ask(admin, AdminRequestMode.GlobalToggleVideoClips));
            foreach (byte op in new byte[] { 6, 7, 10 }) Say($"operation {op}", bob, all, Payload.Of(op, Id(1), b(1)));
            Say("alice keeps hers here", alice, me, Payload.Of(b(11), Id(0), true));
            w.Step("alice leaves", alice.Leave);
            Say("bob offers", bob, self, Clip(30, 5));
            Say("bob's data", bob, self, ClipPiece(30, 0, 5));
            w.Step("everybody keeps", () => Ask(admin, AdminRequestMode.GlobalToggleKeepSharedMediaOnLeave));
            w.Step("bob is kicked", () => Ask(admin, AdminRequestMode.Kick, World.Bob.Did, "enough"));
        });
    }

    // ------------------------------------------------------------------ direct links

    private static void DirectLinks()
    {
        Add("introduction", w =>
        {
            var (_, alice, bob) = w.Crowd();
            void Signal(string step, Client from, byte op, int other) => w.Step(step, () => from.Send(N.P2PChannel, ReliableOrdered, Wire(writer => { writer.Put(op); new BasisP2PSignalMessage { otherPlayerId = u(other), sessionToken = "token" }.Serialize(writer); })));
            var sockets = new List<(string Name, LiteNetLib.NetManager Net)>();
            var seen = new List<string>();
            LiteNetLib.NetManager Open(string name)
            {
                var listener = new LiteNetLib.EventBasedNatPunchListener();
                var net = new LiteNetLib.NetManager(new LiteNetLib.EventBasedNetListener()) { NatPunchEnabled = true };
                listener.NatIntroductionSuccess += (from, type, token) => seen.Add($"{name} reached by {sockets.First(s => s.Net.LocalPort == from.Port).Name} at a {(IPAddress.IsLoopback(from.Address) ? "loopback" : "network")} address, {type} {token}");
                net.Start();
                net.NatPunchModule.Init(listener);
                sockets.Add((name, net));
                return net;
            }
            var (a, b, c) = (Open("alice"), Open("bob"), Open("carol"));
            void Punch(string step, params (LiteNetLib.NetManager Net, string Token)[] who)
            {
                foreach (var (net, token) in who) net.NatPunchModule.SendNatIntroduceRequest("127.0.0.1", w.Port, token);
                for (int i = 0; i < 25; i++)
                {
                    w.PumpFor(20);
                    foreach (var (_, net) in sockets) net.NatPunchModule.PollEvents();
                }
                w.Record(step, seen.Distinct().Order(StringComparer.Ordinal));
                seen.Clear();
            }
            try
            {
                Punch("no session", (a, "token"), (b, "token"));
                Signal("request", alice, N.P2PSub_Request, 2);
                Punch("not accepted", (a, "token"), (b, "token"));
                Signal("accept", bob, N.P2PSub_Accept, 1);
                Punch("one", (a, "token"));
                Punch("the same again", (a, "token"));
                Punch("both", (b, "token"));
                Punch("a third", (c, "token"));
                Punch("again", (a, "token"), (b, "token"));
                Signal("link lost", alice, N.P2PSub_LinkLost, 2);
                Punch("one after the loss", (a, "token"));
                Punch("other token", (b, "tokem"));
                Punch("both after the loss", (b, "token"));
            }
            finally
            {
                foreach (var (_, net) in sockets) net.Stop();
            }
        });
    }

    /// What exactly the server tells players on the same or on different networks. The second address
    /// of this machine stands for another network.
    private static void Introductions()
    {
        foreach (var (name, address, inner) in new[] { ("one machine", "127.0.0.1", "10.0.0.1"), ("one network", "127.0.0.1", "10.0.0.2"), ("two networks", "127.0.0.2", "10.0.0.1") })
            Add($"addresses told on {name}", w =>
            {
                var (_, alice, bob) = w.Crowd();
                void Signal(Client from, byte op, int other) => from.Send(N.P2PChannel, ReliableOrdered, Wire(writer => { writer.Put(op); new BasisP2PSignalMessage { otherPlayerId = u(other), sessionToken = "token" }.Serialize(writer); }));
                w.Step("request", () => Signal(alice, N.P2PSub_Request, 2));
                w.Step("accept", () => Signal(bob, N.P2PSub_Accept, 1));
                using var a = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
                using var b = new UdpClient(new IPEndPoint(IPAddress.Parse(address), 0));
                string Known(IPEndPoint at) => at.Equals(a.Client.LocalEndPoint) ? "alice" : at.Equals(b.Client.LocalEndPoint) ? "bob" : at.ToString();
                void Ask(UdpClient from, string inside, int port)
                {
                    var request = new LiteNetLib.Utils.NetDataWriter();
                    request.Put((byte)16);
                    request.Put("LiteNetLib.NatPunchModule+NatIntroduceRequestPacket".Aggregate(14695981039346656037UL, (hash, c) => (hash ^ c) * 1099511628211UL));
                    request.Put(new IPEndPoint(IPAddress.Parse(inside), port));
                    request.Put("token");
                    from.Send(request.Data, request.Length, new IPEndPoint(IPAddress.Loopback, w.Port));
                }
                IEnumerable<string> Heard(string who, UdpClient by)
                {
                    while (by.Available > 0)
                    {
                        IPEndPoint? from = null;
                        var answer = new LiteNetLib.Utils.NetDataReader(by.Receive(ref from));
                        yield return $"{who} <- {answer.GetByte()} {answer.GetULong():x} inside {answer.GetIPEndPoint()} outside {Known(answer.GetIPEndPoint())} {answer.GetString()} +{answer.GetByte()} left={answer.AvailableBytes}";
                    }
                }
                foreach (var step in new[] { "first", "again" })
                {
                    Ask(a, "10.0.0.1", 1111);
                    w.PumpFor(100);
                    Ask(b, inner, 2222);
                    w.PumpFor(300);
                    w.Record(step, Heard("alice", a).Concat(Heard("bob", b)).ToList());
                }
            });
    }

    // ------------------------------------------------------------------ connections

    private static void Connections()
    {
        Add("change of address", w =>
        {
            using var road = new Relay(w.Port);
            var bob = w.Join("bob", World.Bob);
            var alice = w.Join("alice", World.Alice, port: road.Port);
            void Say(Client from, string text) => from.Send(N.ChatChannel, ReliableOrdered, u(2), Encoding.UTF8.GetBytes(text), true);
            w.Step("before", () => { Say(alice, "one"); Say(bob, "two"); });
            w.Step("alice moves", () => { road.Move(); w.PumpFor(3000); });
            w.Step("after", () => { Say(alice, "three"); Say(bob, "four"); });
        });
        // A small change to a player who stores much is sent in one packet, but has the server write all
        // of it. So most of these are still in progress when the first is answered and the address changes.
        Add("change of address while storing", w =>
        {
            using var road = new Relay(w.Port);
            var alice = w.Join("alice", World.Alice, port: road.Port);
            w.PumpFor(300);
            ushort id = 1;
            void Store(string key, int bytes, byte value) => alice.Send(N.StorageChannel, ReliableOrdered,
                Wire(writer => BasisStorageProtocol.WriteRequest(writer, new BasisStorageRequest { Op = BasisStorageOp.Set, RequestId = id++, Scope = "s", Key = key, Value = Enumerable.Repeat(value, bytes).ToArray() })));
            void Rush(Func<bool> done, int most)
            {
                for (var clock = System.Diagnostics.Stopwatch.StartNew(); !done() && clock.ElapsedMilliseconds < most;) alice.Pump();
            }
            for (int part = 0; part < 2; part++)
                w.Step($"fill {part}", () =>
                {
                    for (int key = 0; key < 8; key++) Store($"{part}{key}", 60_000, 1);
                    w.PumpFor(4500);
                });
            for (byte round = 1; round <= 5; round++)
                w.Step($"answers {round}", () =>
                {
                    for (int i = 0; i < 9; i++) Store("small", 1, (byte)(10 * round + i));
                    Rush(() => alice.Pending > 0, 5000);
                    road.Move();
                    alice.Send(N.ChatChannel, ReliableOrdered, u(2), Encoding.UTF8.GetBytes("hi"), true);
                    Rush(() => false, 300);
                    w.PumpFor(4700);
                });
        }, ("StorageMaxBytesPerPlayer", "1048576"));
        Add("change of address refused", w =>
        {
            w.SetTransport("AllowPeerAddressChange", "false");
            w.Restart();
            using var road = new Relay(w.Port);
            w.Join("bob", World.Bob);
            w.Join("alice", World.Alice, port: road.Port);
            w.Step("alice moves", () => { road.Move(); w.PumpFor(3000); });
        });
        Add("server gone and back", w =>
        {
            w.Step("alice arrives", () => w.Join("alice", World.Alice));
            w.Step("alice learns that she is unknown", () => { w.Replace(); w.PumpFor(4000); });
        });
        Add("packet size", w =>
        {
            var alice = w.Join("alice", World.Alice);
            w.PumpFor(9000);
            w.Record("found by the client", [$"{alice.Peer.Mtu}"]);
        });
        // Every kind of packet the transport has, from somebody the server does not know.
        Add("packets of strangers", w =>
        {
            w.Join("alice", World.Alice);
            var kinds = typeof(LiteNetLib.NetManager).Assembly.GetType("LiteNetLib.PacketProperty", true)!;
            var sent = new List<(string Name, UdpClient From)>();
            foreach (var kind in Enum.GetValues(kinds).Cast<object>().Append((byte)20).Append((byte)31))
                foreach (int length in new[] { 1, 2, 3, 4, 9, 11, 15, 18, 25, 40, 1200 })
                    foreach (bool fragmented in new[] { false, true })
                    {
                        // The one deliberate difference, see `handle_stranger`.
                        if ($"{kind}" == "PeerNotFound" && length == 2) continue;
                        var stranger = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
                        var packet = new byte[length];
                        packet[0] = (byte)(Convert.ToByte(kind) | (fragmented ? 0x80 : 0));
                        stranger.Send(packet, length, new IPEndPoint(IPAddress.Loopback, w.Port));
                        // On Linux the official server reads many packets at once. One of these that it
                        // cannot read makes it drop the others.
                        if ($"{kind}" == "NatMessage") w.PumpFor(50);
                        sent.Add(($"{kind}, {length} bytes{(fragmented ? ", fragmented" : "")}", stranger));
                    }
            w.PumpFor(1000);
            foreach (var (name, stranger) in sent)
            {
                var answers = new List<string>();
                IPEndPoint? from = null;
                while (stranger.Available > 0) answers.Add(Text.Bytes(stranger.Receive(ref from)));
                w.Record(name, answers);
                stranger.Dispose();
            }
        });
    }

    /// Passes packets on between one client and the server, which only sees the address of this.
    private sealed class Relay : IDisposable
    {
        private readonly UdpClient _client = new(new IPEndPoint(IPAddress.Loopback, 0));
        private readonly IPEndPoint _server;
        private volatile UdpClient _outer = new(new IPEndPoint(IPAddress.Loopback, 0));
        private volatile IPEndPoint? _player;
        private volatile bool _done;
        private readonly Thread _thread;

        public Relay(int server)
        {
            _server = new IPEndPoint(IPAddress.Loopback, server);
            _thread = new Thread(Run) { IsBackground = true };
            _thread.Start();
        }

        public int Port => ((IPEndPoint)_client.Client.LocalEndPoint!).Port;

        /// From now on the player has another address. The former one is dead.
        public void Move() => _outer = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));

        private void Run()
        {
            while (!_done)
            {
                bool idle = true;
                try
                {
                    IPEndPoint? from = null;
                    var outer = _outer;
                    while (_client.Available > 0) { var data = _client.Receive(ref from); _player = from; outer.Send(data, data.Length, _server); idle = false; }
                    while (outer.Available > 0 && _player != null) { var data = outer.Receive(ref from); _client.Send(data, data.Length, _player); idle = false; }
                }
                catch (SocketException)
                {
                    // Whoever it was for has closed.
                }
                // Sleeping takes up to 15 ms on Windows, longer than most answers.
                if (idle) Thread.Sleep(0);
            }
        }

        public void Dispose()
        {
            _done = true;
            _thread.Join();
            _client.Dispose();
            _outer.Dispose();
        }
    }

    // ------------------------------------------------------------------ restarts

    /// What a server keeps on disk must mean the same to the next one, whoever wrote it.
    private static void Restarts()
    {
        foreach (var (name, next) in new (string, Kind?)[] { ("restart", null), ("taken over by the Rust server", Kind.Rust), ("taken over by the official server", Kind.CSharp) })
        {
            Add(name, w =>
            {
                var (admin, alice, bob) = w.Crowd();
                void Store(BasisStorageOp op, string key, byte[]? value = null) =>
                    alice.Send(N.StorageChannel, ReliableOrdered, Wire(writer => BasisStorageProtocol.WriteRequest(writer, new BasisStorageRequest { Op = op, RequestId = 9, Scope = "game \u00E9\u4E16", Key = key, Value = value })));
                void Modify(ModifyResource change) => admin.Send(N.ModifyResourceChannel, ReliableOrdered, Wire(change.Serialize));
                void Save(string id) => Modify(new ModifyResource { LoadedNetID = id, Op = ModifyResource.OpSaveToDisk, HasTransform = true, PositionX = 1.5f, PositionY = -1e-7f, PositionZ = 12345678f, QuaternionW = 1, ScaleX = 2, ScaleY = 2, ScaleZ = 2 });
                const string odd = "../<odd> & \u4E16", team = "R&D \"<\u00E9>\" '1'\t&amp;";
                w.Step("store", () => { Store(BasisStorageOp.Set, "score", [1, 2, 3]); Store(BasisStorageOp.Set, "\uD83D\uDE00", new byte[300]); });
                w.Step("props", () => { Load(alice, "prop-1", mode: 0); Load(alice, odd, mode: 0); });
                w.Step("save them", () => { Save("prop-1"); Save(odd); });
                w.Step("freeze", () => Modify(new ModifyResource { LoadedNetID = "prop-1", Static = true, StaticAdminLocked = true }));
                w.Step("rights", () => { Ask(admin, AdminRequestMode.CreateGroup, team); Ask(admin, AdminRequestMode.SetGroupNode, team, "basis.moderation.kick", true); Ask(admin, AdminRequestMode.SetUserGroup, World.Bob.Did, team, true); });
                w.Step("mute", () => Ask(admin, AdminRequestMode.SetTextMute, World.Alice.Did, true));
                w.Step("settings", () => { Ask(admin, AdminRequestMode.GlobalToggleProps); Ask(admin, AdminRequestMode.SetServerMotd, "a <b> & \"c\""); Ask(admin, AdminRequestMode.SetProtectionSettings, u(2), "ConnectAttemptBurstPerAddress", 33d, "MaxPendingLogins", 100d); });
                w.Step("library", () => Ask(admin, AdminRequestMode.AddDefaultLibraryItem, b(2), "https://a/item?x=1&y=2", "pw"));
                w.Step("allow", () => Ask(admin, AdminRequestMode.AddAllowlist, World.Bob.Did));
                w.Step("ban", () => { w.Join("carol", World.Carol); Ask(admin, AdminRequestMode.Ban, World.Carol.Did, "a <reason> & more"); });
                w.PumpFor(1500);
                w.Restart(next);
                w.Step("admin arrives", () => admin = w.Join("admin", World.Admin));
                w.Step("alice arrives", () => alice = w.Join("alice", World.Alice));
                w.Step("bob arrives", () => bob = w.Join("bob", World.Bob));
                w.Step("carol arrives", () => w.Arrive("carol", World.Carol));
                w.Step("alice reads", () => { Store(BasisStorageOp.Get, "score"); Store(BasisStorageOp.Keys, ""); Store(BasisStorageOp.Usage, ""); });
                w.Step("alice speaks", () => alice.Send(N.ChatChannel, ReliableOrdered, u(2), Encoding.UTF8.GetBytes("hi"), true));
                w.Step("lists", () => { Ask(admin, AdminRequestMode.GetPermissions); Ask(admin, AdminRequestMode.GetProtectionSettings); Ask(admin, AdminRequestMode.GetAllowlist); });
                w.Step("more rights", () => { Ask(admin, AdminRequestMode.SetGroupNode, team, "basis.moderation.mute", true); Ask(admin, AdminRequestMode.GetPermissions); });
                w.Step("remove a prop", () => admin.Send(N.UnloadResourceChannel, ReliableOrdered, b(0), "prop-1"));
                w.PumpFor(1500);
                w.Restart(next);
                w.Step("one prop is left", () => w.Join("alice", World.Alice));
            });
        }
    }
}

/// What whoever runs the server sees of it: `/health`, `basisctl`, the log and the files.
public static partial class Scenarios
{
    private static void Operators()
    {
        foreach (var statistics in new[] { "true", "false" })
            Add($"what is shown of the settings, statistics {statistics}", w =>
            {
                var (admin, _, bob) = w.Crowd();
                void Look(string step)
                {
                    using var health = System.Text.Json.JsonDocument.Parse(w.Http(w.HealthPort, "GET", "/health", authorization: null).Body);
                    // The other fields are figures of the process or of its transport.
                    var fields = health.RootElement.EnumerateObject().Where(p => p.Name is "listening" or "ready" or "visitors" or "capacity" or "version" or "sent" or "recv" or "packetsSent" or "packetsRecv" or "currentTime" or "startTime");
                    w.Record($"{step}: health", fields.Select(p => p.Name is "listening" or "ready" or "visitors" or "capacity" or "version" ? $"{p.Name} = {p.Value.GetRawText()}" : p.Name).Order(StringComparer.Ordinal));
                    w.Record($"{step}: status", w.Control("run /status"));
                    w.Record($"{step}: players", w.Control("run /players"));
                }
                Look("before");
                w.Step("change", () => { Ask(admin, AdminRequestMode.SetGlobalPeerLimit, 50); Ask(admin, AdminRequestMode.SetServerName, "New <name>"); Ask(admin, AdminRequestMode.RenamePlayer, u(1), "Alicia"); });
                Look("after");
                w.Step("bob leaves", bob.Leave);
                Look("without bob");
            }, ("EnableStatistics", statistics));
        Add("control", w =>
        {
            w.Crowd();
            foreach (var request in new[] { "run /help", "run /STATUS now", "run status", "run //status", "run /nope", "run ", "run", "nonsense", "" })
                w.Record($"'{request}'", w.Control(request));
            w.Step("everybody hears of the end", () => { w.Record("shutdown", w.Control("run /shutdown")); w.PumpFor(1500); });
            w.Record("end", [w.Ending()]);
        });
        Add("repeated log lines", w =>
        {
            var (admin, alice, _) = w.Crowd();
            string[] lines = ["Unknown EventsChannel", "over the length limit", "Already have Object", "Nothing to unload", "network-id limit", "table is full", "Rejected"];
            void Provoke(string step, int guests)
            {
                w.Step(step, () =>
                {
                    for (int i = 0; i < 10; i++)
                    {
                        Tell(alice, 200);
                        Load(admin, "w", url: "https://a/world");
                        Load(admin, new string('n', 300));
                        admin.Send(N.UnloadResourceChannel, ReliableOrdered, b(1), "nothing");
                        alice.Send(N.netIDAssignChannel, ReliableOrdered, $"{step} {i}");
                    }
                });
                for (int i = 0; i < guests; i++) w.Step($"{step}, guest {i}", () => w.Join("carol", World.Carol, wait: false, password: "wrong"));
                w.Record($"{step}: log", w.Logged(lines).Order(StringComparer.Ordinal));
            }
            Provoke("at first", 3);
            w.PumpFor(4000);
            Provoke("later", 1);
            w.Step("all of them", () => Ask(admin, AdminRequestMode.SetProtectionSettings, u(1), "RepeatedLogIntervalSeconds", 0d));
            w.PumpFor(4000);
            Provoke("without limit", 3);
        }, ("RepeatedLogIntervalSeconds", "4"), ("MaxNetworkIdsPerPlayer", "3"));
        // A file that is overwritten where it is is lost if the server dies meanwhile. Whoever opened it
        // before the change then sees the new content; if it is replaced, the former.
        Add("how files are changed", w =>
        {
            var (admin, _, _) = w.Crowd();
            void Change(int number)
            {
                w.Step($"change {number}", () =>
                {
                    Ask(admin, AdminRequestMode.SetServerMotd, $"motd {number}");
                    Ask(admin, AdminRequestMode.SetProtectionSettings, u(1), "ConnectAttemptBurstPerAddress", 30d + number);
                    Ask(admin, AdminRequestMode.AddAllowlist, $"did:key:{number}");
                });
                w.PumpFor(1500);
            }
            Change(1);
            var files = new[] { "config.xml", "transports/litenetlib.xml", "BasisAllowList.txt" }.Select(name => (Name: name, Path: Path.Combine(w.Directory, "config", name))).ToList();
            var open = files.Select(f => new StreamReader(new FileStream(f.Path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))).ToList();
            Change(2);
            w.Record("files", files.Zip(open, (file, former) =>
            {
                using (former) return $"{file.Name}: {(File.ReadAllText(file.Path) == former.ReadToEnd() ? "overwritten" : "replaced")}";
            }).ToList());
            w.Record("left over", Directory.GetFiles(Path.Combine(w.Directory, "config"), "*.tmp", SearchOption.AllDirectories).Select(f => Path.GetFileName(f)).ToList());
        });
    }
}

/// Content files as the SDK makes them, on a web server of our own.
public static class Bee
{
    public const string Password = "open sesame";
    private static readonly HttpListener Listener = Start();

    public static string Url(string name) => $"{Listener.Prefixes.First()}{name}";

    private static HttpListener Start()
    {
        var file = File();
        for (int port = 19_000; ; port++)
        {
            var listener = new HttpListener { Prefixes = { $"http://127.0.0.1:{port}/" } };
            try
            {
                listener.Start();
            }
            catch (HttpListenerException) when (port < 20_000)
            {
                continue;
            }
            new Thread(() => Serve(listener, file)) { IsBackground = true }.Start();
            return listener;
        }
    }

    private static void Serve(HttpListener listener, byte[] file)
    {
        while (true)
        {
            var context = listener.GetContext();
            var range = context.Request.Headers["Range"]!["bytes=".Length..].Split('-').Select(int.Parse).ToArray();
            context.Response.StatusCode = 206;
            context.Response.Close(file[range[0]..Math.Min(file.Length, range[1] + 1)], true);
        }
    }

    /// [length of the description][description][section]..., each part starting with its salt.
    private static byte[] File()
    {
        byte[] salt = Enumerable.Repeat((byte)11, 16).ToArray(), iv = new byte[16];
        using var aes = Aes.Create();
        aes.Key = BasisServerBeeKeys.Key(Password, salt);
        var json = """{"Value":{"BasisBundleGenerated":[{"Platform":"x\u0041","EndByte":100,"GraphicsStatePayloads":[{"Length":5,"Offset":50}]},{"EndByte":40}]}}""";
        byte[] description = [.. salt, .. iv, .. aes.EncryptCbc(Encoding.UTF8.GetBytes(json), iv)];
        return [.. BitConverter.GetBytes((long)description.Length), .. description, .. Enumerable.Range(0, 140).Select(i => (byte)i)];
    }
}
