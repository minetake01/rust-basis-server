# Basis Server (Rust)

A Rust implementation of the server in [BasisVR/Basis](https://github.com/BasisVR/Basis) ("Basis
Server"). The aim is a drop-in replacement: the same clients, messages, `config.xml`, folders, REST
API and rules. `parity/upstream.txt` names the official commit it is compared with.

日本語の説明: [COMPATIBILITY-ja.md](COMPATIBILITY-ja.md)

## Build and run

```sh
cargo build --release -p basis-server
target/release/basis-server-rs --port=4296
```

The first start writes `config/config.xml` next to the program, with the same settings, defaults and
comments as the official server (schema 20). Older files get the missing settings added. In a
terminal a wizard asks for the basics; otherwise name the admin with the environment variable
`BasisFirstAdmin=did:key:...`. A setting of `config.xml` can also be given as an environment variable
of the same name. Command-line options win over both:

```text
--config=config/config.xml  config.xml to load
--port=4296                 UDP port
--bind=0.0.0.0              bind address
--peer-limit=65535          most players at once
--password=...              password checked when auth is enabled
--no-auth / --use-auth      password check
--no-auth-identity          skip the login signature (development only)
--auth-timeout-ms=...       time to log in
--initial-world=URL#PASS    world every player gets on arrival
--health-host=localhost     health bind host
--health-port=10666         health TCP port; 0 disables it
--health-path=/health       health request path
--no-control / --control    basisctl control socket
--allow-headless / --disallow-headless
--no-file-support           keep nothing on disk
--log-dir=Logs              log directory
--log-connection-handshake  log each step of a login
--no-avatar-reduction       send full quality to everybody
```

The REST API is off by default. It listens on its own port (`ApiPort`, 10667) and needs `ApiKey`.

Kept next to the program:

| Path | Content |
|---|---|
| `config/` | `config.xml`, `permissions.xml`, bans, mutes, allowlist, `admins.xml`, word list |
| `config/transports/litenetlib.xml` | settings of the UDP transport |
| `defaultlibrary/` | items offered to every player, one XML file each |
| `initialresources/` | worlds and objects loaded at every start, and those saved by admins |
| `storage/` | what content stores for each player |
| `Logs/`, `CrashReports/` | daily logs and errors reported by clients |

The scenarios below include one server taking over the folder of the other, in both directions.

## What is not the same

- No port mapping on routers (UPnP). Open the port by hand.
- Player storage is kept in files or in memory, not in a database (`StorageBackend` `sqlite` and others).
- No commands typed into the server window; use `basisctl`. It knows `status`, `players`, `help` and
  `shutdown`, but not `config`, `perm`, `storage`, `restart`, `packages` and `clear`.
- LiteNetLib is the only transport.
- Distances are not computed on a GPU, and settings that tune the .NET runtime or the C# scheduler
  do nothing. `/health` and the periodic log lines report figures of this process instead.
- Unreliable packets are sent at once: they are neither merged nor queued. A bad network cannot be
  simulated.
- Two faults of the official server are not copied: when a player stops, others can be left with a
  slightly older pose, and on Linux an unreadable packet can take others with it that arrive at the
  same moment.

`NOT_USED` in `crates/basis-config/src/config.rs` lists every setting without effect and why, and the
server says so at the start if you change one. A test fails if a setting of the official files is
not listed although no code reads it, or if it is only passed on to clients and not marked as such.
That a setting does the same as in the official server is only certain where a scenario changes it.

## How this is checked

```sh
cargo test --workspace      # unit tests, and end-to-end tests of the real program
parity/run.sh               # this server against the official one
python3 parity/mutate.py    # does that comparison notice faults?
verification/run.sh         # proofs
```

**Comparison (`parity/`).** Starts both servers, drives each through the same scenarios with the
official C# network client, and compares what the clients receive, REST answers, `basisctl`, the
fields of `/health` that both have, settings files, and the log lines of which repeats are left out.
Any difference fails unless `gaps.txt` gives a reason; the missing commands of `basisctl` are the only
entry.

- *Is everything covered?* The list of message kinds is read from the official assemblies, not
  written by hand: channels, admin requests, event types, plugin messages and operations on shared
  pictures and clips. The run fails if one of them is never sent, so an update of the official server
  that adds one is noticed. This says nothing about unusual values in a message, or about two
  features at work at the same time: those are only covered as far as a scenario tries them.
- *Pure functions* (text filters, codecs, number formats, link checks and so on) are fed the same
  large set of generated inputs in both languages.
- *Would it notice?* `mutate.py` puts faults into a copy of this server, one at a time. Each has to be
  reported. It only shows that the scenarios there are work, not that none is missing.

What is left out of the comparison on purpose: random ids, the time in file names, the order in
which independent objects are listed, and how an avatar pose is packed (the pose the client ends up
with is compared instead), and all other log lines. On Linux the official server now and then never
answers a new client; there, and only for the official server, the client may try again.

Needs the .NET 10 SDK and `Basis Server/` of the official repository at the commit in
`parity/upstream.txt`, either in `parity/upstream/` or wherever `BASIS_SERVER_DIR` points. Add
`--only=chat` for some scenarios. What the servers did in a failed scenario is in `parity/work/runs/`.

**Proofs (`verification/`).**

| Tool | What it shows |
|---|---|
| Kani | reading any value from a message cannot crash or leave the message, the unchecked reads agree with checked ones, and the sequence numbers and acknowledgements of the transport are those of LiteNetLib; on the code itself |
| Dafny | a compressed (LZ4) block of any length is unpacked within its limits and comes back as it was; on a transcript of `lz4.rs` whose hash is checked |
| TLA+ | in whatever order logins happen, nobody gets in without the key and nobody without it can keep the owner out; on a model with three owners' sessions and two attackers |

What this does not show: a finite number of scenarios cannot prove two programs equal for every
input and timing. Covered are every kind of message and the situations written down as scenarios,
not every combination of them. Performance under load and the Unity client itself are not part of it.

CI runs all of this: the tests on Linux, Windows and macOS, the comparison and the proofs on Linux.

### Following the official server

Put the new commit in `parity/upstream.txt`, delete `parity/work/` and run `parity/run.sh`. It names
new message kinds, changed behaviour and new settings.

## Layout

```text
bin/basis-server/        program and end-to-end tests
crates/
  basis-wire/            reading and writing of LiteNetLib data
  basis-crypto/          key exchange, login transcript, packet encryption
  basis-protocol/        messages, compression, word filter
  basis-avatar/          avatar poses: quality levels and deltas
  basis-config/          config.xml and environment
  basis-permissions/     permissions.xml
  basis-setup/           first-start wizard
  basis-logging/         console and log files
  basis-health/          health endpoint and REST API
  basis-control/         basisctl control socket
  basis-p2p/             direct links between players
  basis-telemetry/       figures of this process
  basis-transport/       UDP transport and server state
parity/                  comparison with the official server
verification/            proofs
```

`unsafe` is limited to three files: `basis-wire/src/fast.rs`, `basis-protocol/src/zstd_dict.rs` and
`basis-transport/src/path_mtu.rs`.
