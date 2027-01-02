# Benchmark of the Rust and the official Basis server

2027-01-02, 5 measurements of each server and scenario, 20 s to warm up and 30 s measured.

- processor: AMD Ryzen 7 7800X3D 8-Core Processor
- logical processors: 16
- system: Linux-6.18.58.1-microsoft-standard-WSL2-x86_64-with-glibc2.39
- rmem_max: 4194304
- wmem_max: 4194304
- this server: b35536de6fb3fb96cd4310b519212b14db00769b
- official server: c0d7d83d1d14802700a4baab4c68f13ce29023e6
- rustc: rustc 1.99.1 (58cf8f9c3 2026-10-13)
- .NET runtime: 10.0.16
- processors of the server: [0, 1, 2, 3, 4, 5, 6, 7], of the crowd: [8, 9, 10, 11, 12, 13, 14, 15]

## How many people a server can host

The largest event, always equally dense, in which nobody would notice that the server is busy.

| Server | People | |
|---|--:|---|
| Rust | 160 | not 175 (voice delay, 99th percentile: 737 ms; age of poses nearby, 95th percentile: 688 ms) |
| Official | at least 1000 | not tried with more |

## Does the server keep up?

| Scenario | Rust | Official |
|---|---|---|
| idle: nobody there | yes | yes |
| friends: 8 people in two groups | yes | yes |
| hangout: 30 people in groups of five | yes | yes |
| party: 80 people close together, who all cheer now and then | **no** (voice that arrives: 96.5 %; voice delay, 99th percentile: 1,136 ms; age of poses nearby, 95th percentile: 1,032 ms) | yes |
| event: 250 people spread over a large place | **no** (voice that arrives: 52.4 %; voice delay, 99th percentile: 1,212 ms; object updates that arrive: 61.1 %) | yes |
| rush: 250 people who all connect at once, as after a restart | yes | yes |

## Figures

Medians. The ratio is Rust to official, with its 95 % confidence interval: below 1 the Rust server needs
less or is faster, and "≈" means that the interval contains 1, so that no difference is shown.

### idle

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.001 | 0.010 | 0.10 (0.09 to 0.11) |
| Memory, MB | 7 | 83 | 0.08 (0.08 to 0.08) |
| Memory at most, MB | 7 | 83 | 0.08 (0.08 to 0.08) |
| Download per player, kbit/s | 0 | 0 |  |
| Packets to each player, 1/s | 0 | 0 |  |
| Start of the server, s | 0.01 | 0.18 | 0.08 (0.08 to 0.08) |

### friends

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.021 | 0.046 | 0.44 (0.40 to 0.49) |
| Memory, MB | 8 | 110 | 0.07 (0.07 to 0.08) |
| Memory at most, MB | 8 | 113 | 0.07 (0.07 to 0.07) |
| Download per player, kbit/s | 183 | 186 | ≈ 1.01 (0.97 to 1.06) |
| Packets to each player, 1/s | 126 | 101 | 1.31 (1.16 to 1.49) |
| Voice delay, median, ms | 4.6 | 6.9 | 0.66 (0.63 to 0.68) |
| Voice delay, 99th percentile, ms | 4.7 | 8.7 | 0.54 (0.54 to 0.54) |
| Object delay, 99th percentile, ms | 4.7 (3 of 5) | 8.7 (3 of 5) | 0.54 (0.54 to 0.54) |
| Age of poses nearby, median, ms | 61 | 61 | ≈ 0.99 (0.95 to 1.03) |
| Age of poses nearby, 95th percentile, ms | 102 | 102 | ≈ 1.00 (0.98 to 1.02) |
| Start of the server, s | 0.01 | 0.18 | 0.08 (0.08 to 0.08) |
| Voice that arrives, % | 100.0 | 100.0 | |
| Object updates that arrive, % | 100.0 | 100.0 | |
| Poses up to 10 m, % of promised | 86.8 | 87.8 | |
| Poses up to 20 m, % of promised | 89.6 | 97.6 | |

### hangout

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.124 | 0.176 | 0.72 (0.62 to 0.84) |
| Memory, MB | 8 | 127 | 0.06 (0.06 to 0.07) |
| Memory at most, MB | 8 | 129 | 0.06 (0.06 to 0.07) |
| Download per player, kbit/s | 556 | 522 | 1.08 (1.06 to 1.10) |
| Packets to each player, 1/s | 364 | 180 | 2.17 (1.84 to 2.56) |
| Voice delay, median, ms | 4.4 | 6.8 | 0.64 (0.63 to 0.66) |
| Voice delay, 99th percentile, ms | 5.1 | 9.2 | 0.56 (0.54 to 0.58) |
| Object delay, 99th percentile, ms | 5.2 | 9.2 | 0.58 (0.56 to 0.60) |
| Age of poses nearby, median, ms | 63 | 65 | 0.99 (0.98 to 1.00) |
| Age of poses nearby, 95th percentile, ms | 109 | 109 | ≈ 1.00 (0.99 to 1.01) |
| Login, median, ms | 4 | 9 | 0.45 (0.36 to 0.57) |
| Login, 99th percentile, ms | 4 | 9 | 0.45 (0.36 to 0.57) |
| Start of the server, s | 0.01 | 0.19 | 0.07 (0.06 to 0.09) |
| Voice that arrives, % | 100.0 | 100.0 | |
| Object updates that arrive, % | 100.0 | 100.0 | |
| Poses up to 10 m, % of promised | 90.8 | 92.2 | |
| Poses up to 20 m, % of promised | 93.2 | 93.6 | |
| Poses up to 40 m, % of promised | 95.2 | 96.2 | |

### party

Rust did not keep up, so **what the servers cost cannot be compared here**.

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.647 | 0.303 | 2.16 (2.09 to 2.24) |
| Memory, MB | 10 | 153 | 0.07 (0.06 to 0.07) |
| Memory at most, MB | 10 | 158 | 0.06 (0.06 to 0.07) |
| Download per player, kbit/s | 1,696 | 1,574 | 1.09 (1.07 to 1.11) |
| Packets to each player, 1/s | 1,159 | 253 | 4.72 (4.52 to 4.92) |
| Voice delay, median, ms | 7.2 | 6.4 | 1.09 (1.02 to 1.16) |
| Voice delay, 99th percentile, ms | 1,135.5 | 9.7 | 115.97 (111.17 to 120.98) |
| Object delay, 99th percentile, ms | 1,114.1 | 9.7 | 114.35 (109.38 to 119.55) |
| Age of poses nearby, median, ms | 74 | 65 | 1.14 (1.11 to 1.17) |
| Age of poses nearby, 95th percentile, ms | 1,032 | 109 | 9.50 (8.82 to 10.23) |
| Login, median, ms | 5 | 9 | 0.67 (0.56 to 0.81) |
| Login, 99th percentile, ms | 644 | 10 | 68.09 (53.35 to 86.91) |
| Start of the server, s | 0.01 | 0.18 | 0.08 (0.08 to 0.08) |
| Voice that arrives, % | 96.5 | 100.0 | |
| Object updates that arrive, % | 99.0 | 100.0 | |
| Poses up to 10 m, % of promised | 87.2 | 90.6 | |
| Poses up to 20 m, % of promised | 92.3 | 93.6 | |
| Poses up to 40 m, % of promised | 94.9 | 96.3 | |

### event

Rust did not keep up, so **what the servers cost cannot be compared here**.

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Processor, cores | 0.957 | 0.571 | 1.69 (1.65 to 1.74) |
| Memory, MB | 21 | 196 | 0.11 (0.10 to 0.11) |
| Memory at most, MB | 21 | 199 | 0.11 (0.10 to 0.11) |
| Download per player, kbit/s | 627 | 1,017 | 0.62 (0.59 to 0.66) |
| Packets to each player, 1/s | 280 | 194 | 1.44 (1.40 to 1.49) |
| Voice delay, median, ms | 1,032.2 | 7.2 | 144.78 (135.02 to 155.25) |
| Voice delay, 99th percentile, ms | 1,245.2 | 10.2 | 127.68 (115.61 to 141.02) |
| Object delay, 99th percentile, ms | 14,417.9 | 10.5 | 1222.48 (871.15 to 1715.50) |
| Age of poses nearby, median, ms | 1,245 | 68 | 18.23 (17.00 to 19.55) |
| Age of poses nearby, 95th percentile, ms | 2,294 | 111 | 20.63 (19.30 to 22.07) |
| Login, median, ms | 2,228 | 9 | 232.01 (194.18 to 277.21) |
| Login, 99th percentile, ms | 3,611 | 11 | 355.57 (198.26 to 637.71) |
| Start of the server, s | 0.01 | 0.18 | 0.07 (0.06 to 0.09) |
| Voice that arrives, % | 47.6 | 100.0 | |
| Object updates that arrive, % | 59.0 | 100.0 | |
| Poses up to 10 m, % of promised | 36.5 | 88.3 | |
| Poses up to 20 m, % of promised | 52.1 | 94.0 | |
| Poses up to 40 m, % of promised | 71.4 | 97.5 | |
| Poses up to any distance, % of promised | 92.1 | 99.1 | |

### rush

| | Rust | Official | Ratio |
|---|--:|--:|---|
| Memory, MB | 18 | 110 | 0.17 (0.16 to 0.18) |
| Memory at most, MB | 31 | 147 | 0.21 (0.20 to 0.22) |
| Login, median, ms | 967 | 262 | 3.67 (3.29 to 4.08) |
| Login, 99th percentile, ms | 3,860 | 449 | 8.75 (8.16 to 9.37) |
| Until everybody is in, s | 4.15 | 0.57 | 7.17 (6.89 to 7.45) |
| Start of the server, s | 0.01 | 0.19 | 0.08 (0.07 to 0.08) |

## Can these figures be trusted?

- The crowd was fast enough in 60 of 60 measurements.
- Everything else on the machine, the network in the kernel included, took 0.1 cores in the middle and 0.6 at most.
