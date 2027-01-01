# Benchmark results

2027-01-01, Apple M4 Pro, macOS 15.8, Go 1.27.1, Rust 1.101. Middle of 5 runs, with the
range (echo server: middle of 3). Made by `python3 tests/perf/run.py`.

| Per step | Typhoon | Go | Rust |
|---|---|---|---|
| an empty program | 15.2 ms | 10.6 ms | 9.3 ms |
| start a task and get its result | 2.66 µs (2.62 µs to 2.72 µs) | 294.5 ns (278.8 ns to 330.4 ns) | 7.55 µs (7.37 µs to 8.10 µs) |
| round trip between two tasks | 636.3 ns (601.2 ns to 677.6 ns) | 189.5 ns (160.9 ns to 200.9 ns) | 3.80 µs (3.73 µs to 3.97 µs) |
| message, 4 senders to 1 receiver | 81.6 ns (78.4 ns to 83.6 ns) | 37.7 ns (33.7 ns to 38.8 ns) | 79.5 ns (58.6 ns to 90.7 ns) |
| function call | 2.3 ns (2.2 ns to 2.3 ns) | 0.7 ns (0.7 ns to 0.7 ns) | 0.5 ns (0.5 ns to 0.5 ns) |
| element of a 20,000,000 prime sieve | 14.6 ns (14.1 ns to 14.8 ns) | 2.7 ns (2.6 ns to 2.8 ns) | 2.6 ns (2.6 ns to 2.7 ns) |

| Echo server, 64 bytes | Typhoon | Go | Rust |
|---|---|---|---|
| 1 connection: requests/s | 47,585 | 78,402 | 63,827 |
| 1 connection: half are faster than | 19 µs | 12 µs | 15 µs |
| 1 connection: 99% are faster than | 44 µs | 22 µs | 22 µs |
| 50 connections: requests/s | 141,206 | 149,288 | 156,361 |
| 50 connections: half are faster than | 347 µs | 327 µs | 315 µs |
| 50 connections: 99% are faster than | 634 µs | 631 µs | 497 µs |
