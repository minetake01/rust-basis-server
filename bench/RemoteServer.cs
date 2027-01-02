using System.Diagnostics;
using System.Text;
using System.Text.Json;

namespace Bench;

/// A server on another machine, started and watched by agent.py there.
public sealed class RemoteServer : IServer
{
    private readonly Process _ssh;
    private readonly StringBuilder _problems = new();
    public string Host { get; }
    public int Port { get; }
    public double StartSeconds { get; }

    /// `login`: what ssh calls the machine. `program`: relative to the folder of the agent there.
    public RemoteServer(string login, string host, int port, string agent, string program, int[] cpus, IEnumerable<(string Name, string Value)> settings)
    {
        Host = host;
        var utf8 = new UTF8Encoding(false);
        var start = new ProcessStartInfo("ssh", ["-T", "-o", "BatchMode=yes", "-o", "ServerAliveInterval=5", login, $"python3 {agent} serve"])
        {
            RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true, StandardInputEncoding = utf8, StandardOutputEncoding = utf8,
        };
        _ssh = Process.Start(start)!;
        _ssh.ErrorDataReceived += (_, e) => { lock (_problems) _problems.AppendLine(e.Data); };
        _ssh.BeginErrorReadLine();
        try
        {
            var answer = Ask(JsonSerializer.Serialize(new { program, port, cpus, settings = IServer.Settings(settings).ToDictionary(s => s.Name, s => s.Value), transport = IServer.Transport }));
            Port = answer.GetProperty("port").GetInt32();
            StartSeconds = answer.GetProperty("seconds").GetDouble();
        }
        catch
        {
            Dispose();
            throw;
        }
    }

    private JsonElement Ask(string line)
    {
        string? answer = null;
        try
        {
            _ssh.StandardInput.WriteLine(line);
            _ssh.StandardInput.Flush();
            answer = _ssh.StandardOutput.ReadLine();
        }
        catch (IOException)
        {
        }
        // That the connection broke says nothing about the server.
        if (answer == null) lock (_problems) throw new InvalidOperationException($"the crowd failed: no connection to {Host}\n{_problems}");
        var read = JsonDocument.Parse(answer).RootElement;
        return read.TryGetProperty("error", out var error) ? throw new InvalidOperationException(error.GetString()) : read;
    }

    public Usage Look(bool last = false)
    {
        var answer = Ask(last ? "last" : "look");
        return new Usage(answer.GetProperty("processor").GetDouble(), answer.GetProperty("memory").GetInt64(), answer.GetProperty("busy").GetDouble(),
            answer.GetProperty("dropped").GetInt64(), answer.TryGetProperty("throttled", out var throttled) ? throttled.GetString() : null);
    }

    public void Dispose()
    {
        try
        {
            _ssh.StandardInput.Close();
        }
        catch (IOException)
        {
        }
        if (!_ssh.WaitForExit(20_000)) _ssh.Kill(true);
        _ssh.Dispose();
    }
}
