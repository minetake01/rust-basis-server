using System.Net;
using System.Net.Sockets;

namespace Parity;

/// Passes packets on between one client and the server, which only sees the address of this. By
/// itself, or if that is not wanted whenever <see cref="Pass"/> is called.
public sealed class Relay : IDisposable
{
    private readonly UdpClient _client = Open();
    private readonly IPEndPoint _server;
    private volatile UdpClient _outer = Open();
    private volatile IPEndPoint? _player;
    private volatile bool _done;
    private readonly Thread? _thread;

    public Relay(int server, bool byItself)
    {
        _server = new IPEndPoint(IPAddress.Loopback, server);
        if (!byItself) return;
        _thread = new Thread(Run) { IsBackground = true };
        _thread.Start();
    }

    /// With simulated time a server sends all it has to before this is read, which can be more than the
    /// 64 KB the system holds by default. The official client asks for as much.
    private static UdpClient Open()
    {
        var socket = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
        socket.Client.ReceiveBufferSize = 32 * 1024 * 1024;
        return socket;
    }

    public int Port => ((IPEndPoint)_client.Client.LocalEndPoint!).Port;

    /// From now on the player has another address. The former one is dead.
    public void Move() => _outer = Open();

    private void Run()
    {
        // Sleeping takes up to 15 ms on Windows, longer than most answers.
        while (!_done) if (!Pass()) Thread.Sleep(0);
    }

    /// Whether there was anything to pass on.
    public bool Pass()
    {
        bool any = false;
        if (_done) return any;
        try
        {
            IPEndPoint? from = null;
            var outer = _outer;
            while (_client.Available > 0) { var data = _client.Receive(ref from); _player = from; outer.Send(data, data.Length, _server); any = true; }
            while (outer.Available > 0 && _player != null) { var data = outer.Receive(ref from); _client.Send(data, data.Length, _player); any = true; }
        }
        catch (SocketException)
        {
            // Whoever it was for has closed.
        }
        return any;
    }

    public void Dispose()
    {
        _done = true;
        _thread?.Join();
        _client.Dispose();
        _outer.Dispose();
    }
}
