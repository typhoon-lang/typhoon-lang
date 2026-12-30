# Benchmark results

2026-12-30, Apple M4 Pro, macOS 15.8, Go 1.27.1, Rust 1.101. Middle of 5 runs, with the
range (echo server: middle of 3). Made by `python3 tests/perf/run.py`.

| Per step | Typhoon | Go | Rust |
|---|---|---|---|
| an empty program | 20.2 ms | 19.7 ms | 19.5 ms |
| start a task and get its result | 35.61 µs (34.70 µs to 36.28 µs) | 369.0 ns (365.0 ns to 408.2 ns) | 8.59 µs (7.75 µs to 9.80 µs) |
| round trip between two tasks | 5.62 µs (5.20 µs to 5.68 µs) | 185.0 ns (153.4 ns to 192.6 ns) | 3.20 µs (2.73 µs to 3.21 µs) |
| message, 4 senders to 1 receiver | 418.2 ns (407.3 ns to 467.0 ns) | 51.5 ns (49.2 ns to 53.9 ns) | 56.6 ns (53.2 ns to 57.7 ns) |
| function call | 3.4 ns (3.4 ns to 3.4 ns) | 0.9 ns (0.8 ns to 0.9 ns) | 0.9 ns (0.8 ns to 0.9 ns) |
| element of a 20,000,000 prime sieve | 13.6 ns (13.2 ns to 13.8 ns) | 2.6 ns (2.5 ns to 2.7 ns) | 2.9 ns (2.7 ns to 2.9 ns) |

| Echo server, 64 bytes | Typhoon | Go | Rust |
|---|---|---|---|
| 1 connection: requests/s | 31,476 | 77,622 | 68,713 |
| 1 connection: half are faster than | 29 µs | 13 µs | 15 µs |
| 1 connection: 99% are faster than | 61 µs | 24 µs | 22 µs |
| 50 connections: requests/s | 22,290 | 148,049 | 157,592 |
| 50 connections: half are faster than | 2136 µs | 330 µs | 310 µs |
| 50 connections: 99% are faster than | 4587 µs | 642 µs | 508 µs |
