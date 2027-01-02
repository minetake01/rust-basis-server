# Benchmark of the Rust and the official Basis server

**The official server was measured against itself: "Rust" is the official server here too. Every difference below is noise.**

2027-01-02, 5 measurements of each server and scenario, 20 s to warm up and 30 s measured.

- processor: Raspberry Pi 5 Model B Rev 1.0
- logical processors: 4
- memory: 8 GB
- system: Linux-6.12.109+rpt-rpi-2712-aarch64-with-glibc2.36
- governor: ondemand
- rmem_max: 212992
- wmem_max: 212992
- network: 1000 Mbit/s
- the crowd runs on: AMD Ryzen 7 7800X3D 8-Core Processor, Windows-10-10.0.26300-SP0
- this server: b35536de6fb3fb96cd4310b519212b14db00769b
- official server: c0d7d83d1d14802700a4baab4c68f13ce29023e6
- rustc: rustc 1.101.0 (4fe83d837 2026-12-22)
- .NET runtime: 10.0.16
- processors of the server: all, of the crowd: half of its machine

## Does the server keep up?

| Scenario | Rust | Official |
|---|---|---|
| idle: nobody there | yes | yes |
| friends: 8 people in two groups | yes | yes |
| hangout: 30 people in groups of five | yes | yes |
| party: 80 people close together, who all cheer now and then | yes | yes |
| event: 250 people spread over a large place | yes | yes |
| rush: 250 people who all connect at once, as after a restart | yes | yes |

## Figures

Medians. The ratio is Rust to official, with its 95 % confidence interval: below 1 the Rust server needs
less or is faster, and "≈" means that the interval contains 1, so that no difference is shown.

### idle

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.008 | 0.009 | ≈ 0.97 (0.85 to 1.10) |
| Memory, MB | 81 | 81 | ≈ 1.01 (0.95 to 1.07) |
| Memory at most, MB | 81 | 81 | ≈ 1.01 (0.94 to 1.08) |
| Download per player, kbit/s | 0 | 0 |  |
| Packets to each player, 1/s | 0 | 0 |  |
| Start of the server, s | 0.38 | 0.37 | ≈ 1.04 (0.88 to 1.24) |

### friends

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.032 | 0.033 | 0.97 (0.95 to 0.99) |
| Memory, MB | 105 | 105 | ≈ 1.00 (0.98 to 1.03) |
| Memory at most, MB | 105 | 106 | ≈ 1.00 (0.97 to 1.04) |
| Download per player, kbit/s | 179 | 179 | ≈ 0.99 (0.98 to 1.00) |
| Packets to each player, 1/s | 105 | 108 | ≈ 0.93 (0.85 to 1.02) |
| Voice delay, median, ms | 8.1 | 8.1 | ≈ 1.00 (1.00 to 1.00) |
| Voice delay, 99th percentile, ms | 10.5 | 10.2 | ≈ 1.02 (0.98 to 1.06) |
| Object delay, 99th percentile, ms | 10.8 (3 of 5) | 10.5 (3 of 5) | ≈ 1.00 (0.94 to 1.06) |
| Age of poses nearby, median, ms | 65 | 65 | ≈ 1.00 (0.99 to 1.02) |
| Age of poses nearby, 95th percentile, ms | 104 | 104 | ≈ 0.99 (0.97 to 1.01) |
| Start of the server, s | 0.37 | 0.37 | ≈ 1.05 (0.94 to 1.19) |
| Voice that arrives, % | 100.0 | 100.0 | |
| Object updates that arrive, % | 100.0 | 100.0 | |
| Poses up to 10 m, % of promised | 86.5 | 86.7 | |
| Poses up to 20 m, % of promised | 88.4 | 88.1 | |

### hangout

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.110 | 0.109 | ≈ 1.02 (0.97 to 1.07) |
| Memory, MB | 133 | 136 | ≈ 0.99 (0.94 to 1.04) |
| Memory at most, MB | 141 | 141 | ≈ 0.99 (0.94 to 1.05) |
| Download per player, kbit/s | 513 | 509 | ≈ 1.00 (1.00 to 1.01) |
| Packets to each player, 1/s | 179 | 172 | ≈ 1.04 (0.95 to 1.13) |
| Voice delay, median, ms | 8.1 | 8.1 | ≈ 1.00 (1.00 to 1.00) |
| Voice delay, 99th percentile, ms | 10.8 | 10.8 | ≈ 1.00 (0.99 to 1.02) |
| Object delay, 99th percentile, ms | 10.8 | 10.8 | ≈ 1.00 (1.00 to 1.00) |
| Age of poses nearby, median, ms | 68 | 68 | ≈ 1.00 (1.00 to 1.00) |
| Age of poses nearby, 95th percentile, ms | 111 | 111 | ≈ 1.00 (0.98 to 1.02) |
| Login, median, ms | 12 | 13 | ≈ 0.91 (0.80 to 1.05) |
| Login, 99th percentile, ms | 12 | 13 | ≈ 0.91 (0.80 to 1.05) |
| Start of the server, s | 0.38 | 0.37 | ≈ 1.03 (0.88 to 1.20) |
| Voice that arrives, % | 100.0 | 100.0 | |
| Object updates that arrive, % | 100.0 | 100.0 | |
| Poses up to 10 m, % of promised | 87.5 | 87.5 | |
| Poses up to 20 m, % of promised | 93.5 | 93.5 | |
| Poses up to 40 m, % of promised | 94.6 | 94.4 | |

### party

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.357 | 0.354 | ≈ 0.99 (0.94 to 1.04) |
| Memory, MB | 167 | 168 | ≈ 0.98 (0.94 to 1.03) |
| Memory at most, MB | 172 | 191 | 0.92 (0.87 to 0.98) |
| Download per player, kbit/s | 1,565 | 1,564 | ≈ 1.00 (1.00 to 1.00) |
| Packets to each player, 1/s | 242 | 241 | ≈ 0.99 (0.98 to 1.01) |
| Voice delay, median, ms | 8.1 | 8.1 | ≈ 1.00 (1.00 to 1.00) |
| Voice delay, 99th percentile, ms | 12.0 | 12.0 | ≈ 1.00 (0.98 to 1.03) |
| Object delay, 99th percentile, ms | 12.0 | 11.8 | ≈ 1.02 (0.98 to 1.07) |
| Age of poses nearby, median, ms | 68 | 68 | ≈ 1.00 (1.00 to 1.00) |
| Age of poses nearby, 95th percentile, ms | 111 | 111 | ≈ 1.00 (1.00 to 1.00) |
| Login, median, ms | 12 | 12 | ≈ 1.05 (0.99 to 1.12) |
| Login, 99th percentile, ms | 15 | 12 | 1.17 (1.02 to 1.34) |
| Start of the server, s | 0.38 | 0.38 | ≈ 1.01 (0.94 to 1.09) |
| Voice that arrives, % | 100.0 | 100.0 | |
| Object updates that arrive, % | 100.0 | 100.0 | |
| Poses up to 10 m, % of promised | 89.6 | 89.7 | |
| Poses up to 20 m, % of promised | 93.9 | 93.9 | |
| Poses up to 40 m, % of promised | 96.5 | 96.5 | |

### event

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.966 | 0.973 | ≈ 1.00 (0.98 to 1.02) |
| Memory, MB | 207 | 204 | ≈ 1.01 (0.98 to 1.04) |
| Memory at most, MB | 210 | 211 | ≈ 0.99 (0.98 to 1.01) |
| Download per player, kbit/s | 1,015 | 1,015 | ≈ 1.00 (1.00 to 1.00) |
| Packets to each player, 1/s | 193 | 193 | ≈ 1.00 (0.98 to 1.01) |
| Voice delay, median, ms | 8.2 | 8.2 | ≈ 1.01 (0.99 to 1.02) |
| Voice delay, 99th percentile, ms | 12.8 | 13.1 | ≈ 0.99 (0.97 to 1.01) |
| Object delay, 99th percentile, ms | 13.3 | 13.6 | ≈ 0.97 (0.94 to 1.01) |
| Age of poses nearby, median, ms | 72 | 72 | ≈ 0.99 (0.98 to 1.01) |
| Age of poses nearby, 95th percentile, ms | 115 | 115 | ≈ 1.00 (0.99 to 1.01) |
| Login, median, ms | 12 | 12 | ≈ 0.99 (0.91 to 1.09) |
| Login, 99th percentile, ms | 14 | 14 | ≈ 0.97 (0.86 to 1.10) |
| Start of the server, s | 0.38 | 0.36 | ≈ 1.02 (0.95 to 1.10) |
| Voice that arrives, % | 100.0 | 100.0 | |
| Object updates that arrive, % | 100.0 | 100.0 | |
| Poses up to 10 m, % of promised | 88.2 | 88.2 | |
| Poses up to 20 m, % of promised | 93.9 | 94.0 | |
| Poses up to 40 m, % of promised | 97.6 | 97.5 | |
| Poses up to any distance, % of promised | 99.0 | 99.0 | |

### rush

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Memory, MB | 130 | 127 | ≈ 1.01 (0.92 to 1.11) |
| Memory at most, MB | 159 | 164 | ≈ 0.98 (0.88 to 1.10) |
| Login, median, ms | 639 | 623 | ≈ 1.06 (0.93 to 1.22) |
| Login, 99th percentile, ms | 2,048 | 1,791 | ≈ 1.10 (0.87 to 1.41) |
| Until everybody is in, s | 2.13 | 1.89 | ≈ 1.10 (0.86 to 1.41) |
| Start of the server, s | 0.38 | 0.37 | ≈ 1.03 (0.93 to 1.14) |

## Can these figures be trusted?

- The crowd was fast enough in 60 of 60 measurements.
- Everything else on the machine of the crowd, the network in the kernel included, took 0.7 cores in the middle and 2.1 at most.
- On the machine of the server, everything but the server, the network in the kernel included, took 0.3 cores in the middle and 0.6 at most.
- Rust: its system threw away packets that were not read in time in 7 of 30 measurements, 28,757 at most.
- Official: its system threw away packets that were not read in time in 6 of 30 measurements, 22,893 at most.
- That machine has never had to slow down.
- The network carried 359 of 1,000 Mbit/s at most.
