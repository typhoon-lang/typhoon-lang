# Benchmark results

2027-01-02, Apple M4 Pro, macOS 15.8, Go 1.27.1, Rust 1.101, tokio 1.55.1. Middle of 5 runs, with the
range (echo server: middle of 3). Made by `python3 tests/perf/run.py`.

| Per step | Typhoon | Go | Rust | Rust, tokio |
|---|---|---|---|---|
| an empty program | 15.1 ms | 11.0 ms | 9.0 ms | 9.1 ms |
| start a task and get its result | 313.4 ns (249.1 ns to 346.8 ns) | 296.7 ns (270.8 ns to 314.1 ns) | 7.56 µs (7.40 µs to 8.23 µs) | 754.1 ns (724.7 ns to 762.2 ns) |
| round trip between two tasks | 254.0 ns (227.0 ns to 300.1 ns) | 195.9 ns (153.2 ns to 212.8 ns) | 3.82 µs (3.70 µs to 3.90 µs) | 209.8 ns (159.4 ns to 220.3 ns) |
| message, 4 senders to 1 receiver | 39.7 ns (38.0 ns to 43.9 ns) | 39.0 ns (36.5 ns to 39.3 ns) | 78.5 ns (56.8 ns to 83.9 ns) | 119.5 ns (118.2 ns to 122.2 ns) |
| function call | 1.1 ns (1.1 ns to 1.1 ns) | 0.7 ns (0.7 ns to 0.7 ns) | 0.5 ns (0.5 ns to 0.6 ns) |  |
| element of a 20,000,000 prime sieve | 8.8 ns (8.7 ns to 9.0 ns) | 2.8 ns (2.6 ns to 3.0 ns) | 2.8 ns (2.6 ns to 2.9 ns) |  |

| Echo server, 64 bytes | Typhoon | Go | Rust | Rust, tokio |
|---|---|---|---|---|
| 1 connection: requests/s | 55,686 | 80,043 | 64,102 | 67,510 |
| 1 connection: half are faster than | 17 µs | 12 µs | 15 µs | 15 µs |
| 1 connection: 99% are faster than | 36 µs | 21 µs | 21 µs | 24 µs |
| 50 connections: requests/s | 164,008 | 150,570 | 157,389 | 172,361 |
| 50 connections: half are faster than | 297 µs | 325 µs | 312 µs | 284 µs |
| 50 connections: 99% are faster than | 562 µs | 616 µs | 488 µs | 500 µs |
