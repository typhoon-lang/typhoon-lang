# Benchmark results

2026-12-31, Apple M4 Pro, macOS 15.8, Go 1.27.1, Rust 1.101. Middle of 5 runs, with the
range (echo server: middle of 3). Made by `python3 tests/perf/run.py`.

| Per step | Typhoon | Go | Rust |
|---|---|---|---|
| an empty program | 20.0 ms | 19.8 ms | 19.7 ms |
| start a task and get its result | 3.03 µs (3.01 µs to 3.12 µs) | 348.1 ns (283.5 ns to 385.8 ns) | 8.70 µs (7.51 µs to 9.79 µs) |
| round trip between two tasks | 1.01 µs (966.3 ns to 1.07 µs) | 187.4 ns (180.5 ns to 495.9 ns) | 3.80 µs (3.74 µs to 3.82 µs) |
| message, 4 senders to 1 receiver | 102.3 ns (101.1 ns to 104.3 ns) | 51.2 ns (47.1 ns to 54.3 ns) | 57.4 ns (56.7 ns to 112.2 ns) |
| function call | 2.6 ns (2.6 ns to 2.6 ns) | 0.9 ns (0.9 ns to 0.9 ns) | 0.9 ns (0.8 ns to 0.9 ns) |
| element of a 20,000,000 prime sieve | 19.0 ns (18.8 ns to 21.6 ns) | 2.6 ns (2.6 ns to 5.4 ns) | 2.8 ns (2.5 ns to 2.9 ns) |

| Echo server, 64 bytes | Typhoon | Go | Rust |
|---|---|---|---|
| 1 connection: requests/s | 43,230 | 79,502 | 64,488 |
| 1 connection: half are faster than | 22 µs | 12 µs | 15 µs |
| 1 connection: 99% are faster than | 46 µs | 20 µs | 20 µs |
| 50 connections: requests/s | 128,222 | 150,284 | 158,065 |
| 50 connections: half are faster than | 382 µs | 324 µs | 310 µs |
| 50 connections: 99% are faster than | 716 µs | 619 µs | 489 µs |
