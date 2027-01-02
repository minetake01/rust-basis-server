# Benchmark of the Rust and the official Basis server

2027-01-02, 5 measurements of each server and scenario, 20 s to warm up and 30 s measured.

- processor: AMD Ryzen 7 7800X3D 8-Core Processor
- logical processors: 16
- system: Windows-10-10.0.26300-SP0
- this server: b35536de6fb3fb96cd4310b519212b14db00769b
- official server: c0d7d83d1d14802700a4baab4c68f13ce29023e6
- rustc: rustc 1.99.0 (b940084d7 2026-09-28)
- .NET runtime: 10.0.16
- processors of the server: [0, 1, 2, 3, 4, 5, 6, 7], of the crowd: [8, 9, 10, 11, 12, 13, 14, 15]

## How many people a server can host

The largest event, always equally dense, in which nobody would notice that the server is busy.

| Server | People | |
|---|--:|---|
| Rust | 150 | not 160 (voice delay, 99th percentile: 262 ms; age of poses nearby, 95th percentile: 311 ms) |
| Official | at least 1000 | not tried with more |

## Does the server keep up?

| Scenario | Rust | Official |
|---|---|---|
| idle: nobody there | yes | yes |
| friends: 8 people in two groups | yes | yes |
| hangout: 30 people in groups of five | yes | yes |
| party: 80 people close together, who all cheer now and then | **no** (voice that arrives: 94.0 %; voice delay, 99th percentile: 1,335 ms; object updates that arrive: 98.1 %) | yes |
| event: 250 people spread over a large place | **no** (voice that arrives: 31.9 %; voice delay, 99th percentile: 1,933 ms; object updates that arrive: 39.3 %) | yes |
| rush: 250 people who all connect at once, as after a restart | **not in 1 of 5** (login, 99th percentile: 7,471 ms) | yes |

## Figures

Medians. The ratio is Rust to official, with its 95 % confidence interval: below 1 the Rust server needs
less or is faster, and "≈" means that the interval contains 1, so that no difference is shown.

### idle

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.001 | 0.004 | 0.18 (0.18 to 0.19) |
| Memory, MB | 14 | 54 | 0.27 (0.24 to 0.31) |
| Memory at most, MB | 14 | 54 | 0.26 (0.23 to 0.30) |
| Download per player, kbit/s | 0 | 0 |  |
| Packets to each player, 1/s | 0 | 0 |  |
| Start of the server, s | 0.14 | 0.75 | 0.19 (0.18 to 0.19) |

### friends

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.020 | 0.024 | 0.83 (0.76 to 0.92) |
| Memory, MB | 15 | 72 | 0.21 (0.21 to 0.21) |
| Memory at most, MB | 15 | 75 | 0.20 (0.19 to 0.21) |
| Download per player, kbit/s | 183 | 178 | 1.04 (1.00 to 1.07) |
| Packets to each player, 1/s | 127 | 93 | 1.42 (1.19 to 1.70) |
| Voice delay, median, ms | 6.0 | 8.7 | 0.71 (0.67 to 0.75) |
| Voice delay, 99th percentile, ms | 6.7 | 12.0 | 0.55 (0.55 to 0.55) |
| Object delay, 99th percentile, ms | 6.7 (3 of 5) | 12.0 (3 of 5) | 0.56 (0.54 to 0.57) |
| Age of poses nearby, median, ms | 62 | 66 | 0.95 (0.92 to 0.98) |
| Age of poses nearby, 95th percentile, ms | 104 | 106 | 0.98 (0.96 to 1.00) |
| Start of the server, s | 0.14 | 0.75 | 0.18 (0.18 to 0.19) |
| Voice that arrives, % | 100.0 | 100.0 | |
| Object updates that arrive, % | 100.0 | 100.0 | |
| Poses up to 10 m, % of promised | 86.9 | 87.7 | |
| Poses up to 20 m, % of promised | 89.8 | 89.1 | |

### hangout

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.135 | 0.106 | 1.27 (1.19 to 1.35) |
| Memory, MB | 16 | 102 | 0.16 (0.16 to 0.16) |
| Memory at most, MB | 16 | 105 | 0.15 (0.15 to 0.16) |
| Download per player, kbit/s | 557 | 507 | 1.11 (1.09 to 1.13) |
| Packets to each player, 1/s | 364 | 154 | 2.50 (2.17 to 2.89) |
| Voice delay, median, ms | 6.0 | 8.1 | 0.75 (0.75 to 0.75) |
| Voice delay, 99th percentile, ms | 6.9 | 12.0 | 0.57 (0.56 to 0.58) |
| Object delay, 99th percentile, ms | 6.8 | 12.0 | 0.57 (0.56 to 0.58) |
| Age of poses nearby, median, ms | 65 | 68 | 0.94 (0.93 to 0.96) |
| Age of poses nearby, 95th percentile, ms | 109 | 111 | 0.98 (0.98 to 0.98) |
| Login, median, ms | 6 | 10 | 0.58 (0.52 to 0.65) |
| Login, 99th percentile, ms | 6 | 10 | 0.58 (0.52 to 0.65) |
| Start of the server, s | 0.14 | 0.76 | 0.18 (0.17 to 0.19) |
| Voice that arrives, % | 100.0 | 100.0 | |
| Object updates that arrive, % | 100.0 | 100.0 | |
| Poses up to 10 m, % of promised | 90.9 | 89.0 | |
| Poses up to 20 m, % of promised | 93.2 | 93.4 | |
| Poses up to 40 m, % of promised | 95.5 | 95.9 | |

### party

Rust did not keep up, so **what the servers cost cannot be compared here**.

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.738 | 0.276 | 2.71 (2.60 to 2.82) |
| Memory, MB | 18 | 115 | 0.16 (0.16 to 0.16) |
| Memory at most, MB | 19 | 118 | 0.16 (0.16 to 0.16) |
| Download per player, kbit/s | 1,666 | 1,565 | 1.07 (1.05 to 1.10) |
| Packets to each player, 1/s | 1,135 | 246 | 4.80 (4.57 to 5.05) |
| Voice delay, median, ms | 9.7 | 7.7 | 1.24 (1.18 to 1.29) |
| Voice delay, 99th percentile, ms | 1,334.9 | 11.8 | 112.83 (111.08 to 114.61) |
| Object delay, 99th percentile, ms | 1,310.7 | 11.8 | 110.89 (108.13 to 113.73) |
| Age of poses nearby, median, ms | 76 | 68 | 1.13 (1.11 to 1.15) |
| Age of poses nearby, 95th percentile, ms | 1,311 | 111 | 11.64 (10.91 to 12.42) |
| Login, median, ms | 8 | 9 | ≈ 0.90 (0.62 to 1.32) |
| Login, 99th percentile, ms | 1,112 | 11 | 103.97 (94.47 to 114.43) |
| Start of the server, s | 0.14 | 0.75 | 0.18 (0.17 to 0.19) |
| Voice that arrives, % | 93.3 | 100.0 | |
| Object updates that arrive, % | 98.1 | 100.0 | |
| Poses up to 10 m, % of promised | 86.1 | 89.4 | |
| Poses up to 20 m, % of promised | 91.6 | 93.5 | |
| Poses up to 40 m, % of promised | 94.0 | 96.2 | |

### event

Rust did not keep up, so **what the servers cost cannot be compared here**.

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.999 | 0.591 | 1.71 (1.65 to 1.78) |
| Memory, MB | 33 | 162 | 0.20 (0.19 to 0.21) |
| Memory at most, MB | 34 | 168 | 0.20 (0.20 to 0.21) |
| Download per player, kbit/s | 460 | 1,018 | 0.45 (0.43 to 0.48) |
| Packets to each player, 1/s | 230 | 195 | 1.18 (1.16 to 1.20) |
| Voice delay, median, ms | 1,474.6 | 7.9 | 184.46 (175.81 to 193.54) |
| Voice delay, 99th percentile, ms | 1,900.5 | 12.0 | 153.45 (143.85 to 163.68) |
| Object delay, 99th percentile, ms | 19,398.7 | 12.0 | 1497.42 (1137.61 to 1971.03) |
| Age of poses nearby, median, ms | 1,835 | 68 | 27.04 (25.67 to 28.47) |
| Age of poses nearby, 95th percentile, ms | 3,932 | 111 | 34.20 (32.06 to 36.49) |
| Login, median, ms | 3,211 | 8 | 393.42 (319.30 to 484.75) |
| Login, 99th percentile, ms | 5,956 | 10 | 518.66 (371.07 to 724.96) |
| Start of the server, s | 0.14 | 0.76 | 0.18 (0.18 to 0.19) |
| Voice that arrives, % | 31.9 | 100.0 | |
| Object updates that arrive, % | 41.7 | 100.0 | |
| Poses up to 10 m, % of promised | 21.8 | 89.2 | |
| Poses up to 20 m, % of promised | 33.3 | 94.1 | |
| Poses up to 40 m, % of promised | 53.0 | 97.4 | |
| Poses up to any distance, % of promised | 79.7 | 99.1 | |

### rush

Rust did not keep up, so **what the servers cost cannot be compared here**.

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Memory, MB | 28 | 86 | 0.32 (0.29 to 0.36) |
| Memory at most, MB | 42 | 120 | 0.33 (0.31 to 0.36) |
| Login, median, ms | 1,409 | 623 | 2.48 (1.73 to 3.56) |
| Login, 99th percentile, ms | 4,053 | 786 | 5.83 (4.16 to 8.18) |
| Until everybody is in, s | 4.28 | 0.91 | 5.29 (3.79 to 7.39) |
| Start of the server, s | 0.13 | 0.76 | 0.18 (0.17 to 0.18) |

## Can these figures be trusted?

- The crowd was fast enough in 60 of 60 measurements.
- Everything else on the machine, the network in the kernel included, took 0.5 cores in the middle and 1.6 at most.
