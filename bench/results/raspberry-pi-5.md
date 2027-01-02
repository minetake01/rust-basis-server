# Benchmark of the Rust and the official Basis server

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

## How many people a server can host

The largest event, always equally dense, in which nobody would notice that the server is busy.

| Server | People | |
|---|--:|---|
| Rust | 90 | not 100 (voice that arrives: 95.1 %; voice delay, 99th percentile: 2,032 ms) |
| Official | 500 | not 550 (poses of people nearby: 64.2 % of what the settings promise) |

## Does the server keep up?

| Scenario | Rust | Official |
|---|---|---|
| idle: nobody there | yes | yes |
| friends: 8 people in two groups | yes | yes |
| hangout: 30 people in groups of five | yes | yes |
| party: 80 people close together, who all cheer now and then | **no** (voice that arrives: 69.0 %; voice delay, 99th percentile: 2,269 ms; object updates that arrive: 82.2 %) | yes |
| event: 250 people spread over a large place | **no** (voice that arrives: 9.0 %; voice delay, 99th percentile: 3,277 ms; object updates that arrive: 18.1 %) | yes |
| rush: 250 people who all connect at once, as after a restart | **no** (login, 99th percentile: 6,987 ms) | yes |

## Figures

Medians. The ratio is Rust to official, with its 95 % confidence interval: below 1 the Rust server needs
less or is faster, and "≈" means that the interval contains 1, so that no difference is shown.

### idle

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.001 | 0.008 | 0.09 (0.05 to 0.16) |
| Memory, MB | 5 | 82 | 0.06 (0.05 to 0.06) |
| Memory at most, MB | 5 | 82 | 0.06 (0.05 to 0.06) |
| Download per player, kbit/s | 0 | 0 |  |
| Packets to each player, 1/s | 0 | 0 |  |
| Start of the server, s | 0.01 | 0.42 | 0.03 (0.02 to 0.03) |

### friends

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.026 | 0.033 | 0.75 (0.68 to 0.83) |
| Memory, MB | 6 | 106 | 0.05 (0.05 to 0.06) |
| Memory at most, MB | 6 | 109 | 0.05 (0.04 to 0.05) |
| Download per player, kbit/s | 183 | 179 | 1.03 (1.00 to 1.05) |
| Packets to each player, 1/s | 126 | 107 | 1.23 (1.12 to 1.35) |
| Voice delay, median, ms | 6.0 | 8.1 | 0.75 (0.75 to 0.75) |
| Voice delay, 99th percentile, ms | 7.0 | 10.2 | 0.67 (0.64 to 0.69) |
| Object delay, 99th percentile, ms | 7.0 (3 of 5) | 10.2 (3 of 5) | 0.68 (0.66 to 0.70) |
| Age of poses nearby, median, ms | 62 | 63 | ≈ 0.99 (0.95 to 1.02) |
| Age of poses nearby, 95th percentile, ms | 102 | 104 | ≈ 0.99 (0.97 to 1.01) |
| Start of the server, s | 0.01 | 0.40 | 0.02 (0.02 to 0.03) |
| Voice that arrives, % | 100.0 | 100.0 | |
| Object updates that arrive, % | 100.0 | 100.0 | |
| Poses up to 10 m, % of promised | 86.5 | 86.4 | |
| Poses up to 20 m, % of promised | 90.1 | 88.1 | |

### hangout

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.215 | 0.108 | 1.98 (1.88 to 2.10) |
| Memory, MB | 6 | 134 | 0.04 (0.04 to 0.05) |
| Memory at most, MB | 6 | 137 | 0.04 (0.04 to 0.05) |
| Download per player, kbit/s | 557 | 509 | 1.10 (1.08 to 1.12) |
| Packets to each player, 1/s | 363 | 174 | 2.17 (1.87 to 2.51) |
| Voice delay, median, ms | 6.0 | 8.1 | 0.75 (0.75 to 0.75) |
| Voice delay, 99th percentile, ms | 8.7 | 10.8 | 0.82 (0.80 to 0.83) |
| Object delay, 99th percentile, ms | 8.7 | 10.8 | 0.81 (0.78 to 0.84) |
| Age of poses nearby, median, ms | 65 | 68 | 0.97 (0.96 to 0.98) |
| Age of poses nearby, 95th percentile, ms | 111 | 111 | ≈ 1.00 (0.99 to 1.01) |
| Login, median, ms | 6 | 14 | 0.45 (0.41 to 0.50) |
| Login, 99th percentile, ms | 6 | 14 | 0.45 (0.41 to 0.50) |
| Start of the server, s | 0.01 | 0.40 | 0.02 (0.01 to 0.04) |
| Voice that arrives, % | 100.0 | 100.0 | |
| Object updates that arrive, % | 100.0 | 100.0 | |
| Poses up to 10 m, % of promised | 90.9 | 87.5 | |
| Poses up to 20 m, % of promised | 93.2 | 93.5 | |
| Poses up to 40 m, % of promised | 95.2 | 94.7 | |

### party

Rust did not keep up, so **what the servers cost cannot be compared here**.

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 1.005 | 0.343 | 2.92 (2.86 to 2.97) |
| Memory, MB | 8 | 164 | 0.05 (0.05 to 0.05) |
| Memory at most, MB | 9 | 169 | 0.05 (0.04 to 0.06) |
| Download per player, kbit/s | 1,249 | 1,566 | 0.84 (0.76 to 0.92) |
| Packets to each player, 1/s | 904 | 241 | 3.71 (3.46 to 3.98) |
| Voice delay, median, ms | 1,867.8 | 8.1 | 220.16 (193.58 to 250.38) |
| Voice delay, 99th percentile, ms | 2,269.1 | 12.0 | 191.33 (167.03 to 219.15) |
| Object delay, 99th percentile, ms | 5,898.2 | 11.8 | 523.25 (388.79 to 704.20) |
| Age of poses nearby, median, ms | 1,933 | 68 | 27.01 (23.38 to 31.20) |
| Age of poses nearby, 95th percentile, ms | 2,753 | 111 | 24.00 (20.26 to 28.44) |
| Login, median, ms | 3,670 | 12 | 283.01 (221.68 to 361.31) |
| Login, 99th percentile, ms | 3,956 | 13 | 269.97 (202.92 to 359.18) |
| Start of the server, s | 0.01 | 0.38 | 0.02 (0.01 to 0.03) |
| Voice that arrives, % | 69.0 | 100.0 | |
| Object updates that arrive, % | 82.2 | 100.0 | |
| Poses up to 10 m, % of promised | 67.8 | 89.5 | |
| Poses up to 20 m, % of promised | 77.6 | 93.9 | |
| Poses up to 40 m, % of promised | 84.2 | 96.5 | |

### event

Rust did not keep up, so **what the servers cost cannot be compared here**.

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 1.003 | 0.953 | 1.06 (1.02 to 1.10) |
| Memory, MB | 22 | 205 | 0.11 (0.11 to 0.11) |
| Memory at most, MB | 22 | 209 | 0.11 (0.10 to 0.11) |
| Download per player, kbit/s | 192 | 1,016 | 0.19 (0.18 to 0.20) |
| Packets to each player, 1/s | 120 | 195 | 0.61 (0.60 to 0.63) |
| Voice delay, median, ms | 2,293.8 | 8.2 | 283.12 (272.06 to 294.63) |
| Voice delay, 99th percentile, ms | 3,075.7 | 13.1 | 233.18 (210.36 to 258.46) |
| Object delay, 99th percentile, ms | 3,060.6 | 13.3 | 229.44 (205.15 to 256.60) |
| Age of poses nearby, median, ms | 3,604 | 72 | 51.89 (48.98 to 54.97) |
| Age of poses nearby, 95th percentile, ms | 13,369 | 115 | 118.34 (113.08 to 123.86) |
| Login, median, ms | 5,374 | 12 | 441.92 (392.00 to 498.20) |
| Login, 99th percentile, ms | 7,031 | 14 | 624.82 (357.46 to 1092.14) |
| Start of the server, s | 0.01 | 0.37 | 0.02 (0.02 to 0.04) |
| Voice that arrives, % | 10.0 | 100.0 | |
| Object updates that arrive, % | 18.1 | 100.0 | |
| Poses up to 10 m, % of promised | 6.3 | 88.2 | |
| Poses up to 20 m, % of promised | 11.2 | 94.0 | |
| Poses up to 40 m, % of promised | 23.1 | 97.6 | |
| Poses up to any distance, % of promised | 44.9 | 99.0 | |

### rush

Rust did not keep up, so **what the servers cost cannot be compared here**.

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Memory, MB | 24 | 132 | 0.19 (0.17 to 0.20) |
| Memory at most, MB | 29 | 170 | 0.18 (0.16 to 0.20) |
| Login, median, ms | 3,539 | 623 | 5.62 (5.19 to 6.08) |
| Login, 99th percentile, ms | 7,133 | 1,737 | 6.58 (2.35 to 18.46) |
| Until everybody is in, s | 18.19 | 1.82 | 10.94 (6.17 to 19.41) |
| Start of the server, s | 0.01 | 0.37 | 0.02 (0.02 to 0.04) |

## Can these figures be trusted?

- The crowd was fast enough in 60 of 60 measurements.
- Everything else on the machine of the crowd, the network in the kernel included, took 0.8 cores in the middle and 2.2 at most.
- On the machine of the server, everything but the server, the network in the kernel included, took 0.3 cores in the middle and 0.4 at most.
- Rust: its system threw away packets that were not read in time in 15 of 30 measurements, 372,386 at most.
- Official: its system threw away packets that were not read in time in 6 of 30 measurements, 21,011 at most.
- That machine has never had to slow down.
- The network carried 353 of 1,000 Mbit/s at most.
