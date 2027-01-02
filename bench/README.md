# Benchmark

Measures this server against the official one: what people in an instance get from it, and what it
costs. Both run as released and with their default settings, one after the other on the same
machine, and deal with the same people doing the same things at the same time.

```sh
python3 bench/run.py          # everything, more than an hour
python3 bench/run.py --quick  # shows that it works; the figures mean nothing
python3 bench/run.py --same   # the official server against itself: what is found is noise
python3 bench/run.py --check  # checks the instruments and the arithmetic
```

The report and the raw figures end up in `bench/results/`. It needs what `parity/run.py` needs, see
the [main README](../README.md). The beginning of `run.py` lists all options.

For figures worth showing to others: close everything else, use a machine of its own rather than a
shared one, name the result with `--name=`, and publish the `.json` file with the report. Run
`--same` with the same options first. If that finds differences, the machine is not quiet enough.

## On a machine of its own

```sh
python3 bench/run.py --remote=raspberrypi5
```

runs the servers on another machine and the crowd here. This is the better way: nothing here takes
time from the server, packets cross a real network, and others can get the same machine. Use one
with 64-bit Linux and Python 3 that has little else to do, connected by cable. `ssh` must get in without a
password, and its firewall must let UDP port 24296 through from here. This machine needs Docker, to
build for the other one. Everything there is in the folder `basis-bench`, which can be deleted afterwards.

The report also says whether that machine had other work, got too hot, or threw packets away, and
whether the network was the limit. Ratios still depend on the machine, mostly on how many cores it
has and how fast they are. Results from several machines say more than one.

## Scenarios

| Name | What happens |
|---|---|
| `idle` | nobody is there |
| `friends` | 8 people in two groups |
| `hangout` | 30 people in groups of five |
| `party` | 80 people within 12 m, and every 30 seconds most of them cheer for four |
| `event` | 250 people within 40 m |
| `rush` | 250 people connect at the same moment, as after a restart |
| `crowd-N` | like `event` and as dense, with N people |

In a group one person speaks after the other. Now and then somebody walks to another group, writes
in the chat, or leaves and comes back. One in five has face tracking, and one in ten (one in fifty at
an event) moves a synced object. Who does what and when is drawn from a seed, see `Script.cs`. How
many people there are, and how they behave, are assumptions, not observations of real instances.

After the scenarios, the benchmark looks for the largest `crowd-N` each server can host.

## The people

Each is a connection of its own made with the official C# network client: logins are signed, packets
encrypted, and poses packed as usual. What is sent, and how often, follows the Unity client:

- a pose every 50 ms, less often if nobody is near, as a delta with a keyframe every 500 ms,
- 50 voice packets per second of 60 to 100 bytes while speaking, for everybody within 25 m,
- objects 20 times per second, every tenth update reliably.

## What is measured

- **Voice, objects and chat**: whether each message reached each person who should get it, and how
  long it took. Sender and receiver share one clock.
- **Poses**: how many arrive compared with what the settings promise for that distance, and how old
  the pose is in which people within 10 m are shown. Up to 40 people look at this.
- **Logins**: from the wish to come in to being in, and to knowing of everybody else.
- **Cost**: processor time and memory of the server process, seen from outside, and what each player
  downloads.

Nothing is taken from what a server says about itself. Each message carries its sender and number, so
a wrong or mixed-up one is noticed.

**Keeping up comes first.** A server that drops half of its messages needs less processor time.
`LIMITS` in `run.py` says what people would notice, such as voice that is missing or 100 ms late. If
a server fails that, the report says so and that the costs cannot be compared.

**Ratios** are geometric means over pairs of measurements with the same seed, with a 95 % confidence
interval. The order within the pairs alternates. Where the interval contains 1, no difference is
shown. With this many figures, one in twenty misses by chance.

**The crowd must not be the limit.** Server and crowd get separate cores. If the crowd falls behind,
the measurement is repeated, and if that does not help, the report says so.

## What this does not show

- Without `--remote`, everything stays on one machine. There is no network card, and the crowd shares
  memory and cache with the server. With it, there is still no distance and hardly any loss.
- The official server runs without its GPU support and without the tuning its own benchmark offers.
- Limits for each address are off in both servers, as the whole crowd has the same one.
- Pictures, clips, screen sharing, direct connections, storage and the REST API are left out.
- What the Unity client makes of all this is not measured.
- Windows and Linux differ a lot. A result holds for the system it was measured on.
