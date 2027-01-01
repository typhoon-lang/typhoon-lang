# Benchmark results

2027-01-01, Apple M4 Pro, macOS 15.8, Go 1.27.1, Rust 1.101, tokio 1.55.1. Middle of 5 runs, with the
range (echo server: middle of 3). Made by `python3 tests/perf/run.py`.

| Per step | Typhoon | Go | Rust | Rust, tokio |
|---|---|---|---|---|
| an empty program | 16.2 ms | 10.9 ms | 7.9 ms | 10.1 ms |
| start a task and get its result | 1.02 µs (950.4 ns to 1.04 µs) | 275.7 ns (271.3 ns to 300.6 ns) | 7.90 µs (7.79 µs to 8.41 µs) | 767.1 ns (745.5 ns to 808.3 ns) |
| round trip between two tasks | 365.5 ns (355.1 ns to 403.3 ns) | 210.4 ns (136.3 ns to 234.4 ns) | 3.74 µs (3.54 µs to 3.90 µs) | 200.7 ns (167.0 ns to 216.2 ns) |
| message, 4 senders to 1 receiver | 77.2 ns (74.6 ns to 78.6 ns) | 39.4 ns (33.8 ns to 40.2 ns) | 68.4 ns (57.3 ns to 81.1 ns) | 121.9 ns (120.2 ns to 124.3 ns) |
| function call | 1.1 ns (1.1 ns to 1.1 ns) | 0.7 ns (0.7 ns to 0.8 ns) | 0.5 ns (0.5 ns to 0.6 ns) |  |
| element of a 20,000,000 prime sieve | 8.7 ns (8.5 ns to 9.0 ns) | 2.7 ns (2.6 ns to 2.8 ns) | 2.9 ns (2.8 ns to 2.9 ns) |  |

| Echo server, 64 bytes | Typhoon | Go | Rust | Rust, tokio |
|---|---|---|---|---|
| 1 connection: requests/s | 49,132 | 79,635 | 64,214 | 65,258 |
| 1 connection: half are faster than | 18 µs | 12 µs | 15 µs | 15 µs |
| 1 connection: 99% are faster than | 42 µs | 21 µs | 21 µs | 27 µs |
| 50 connections: requests/s | 142,497 | 150,550 | 158,300 | 172,818 |
| 50 connections: half are faster than | 344 µs | 323 µs | 310 µs | 283 µs |
| 50 connections: 99% are faster than | 629 µs | 631 µs | 493 µs | 503 µs |
