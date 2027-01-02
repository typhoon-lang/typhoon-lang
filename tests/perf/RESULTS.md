# Benchmark results

2027-01-02, Apple M4 Pro, macOS 15.8, Go 1.27.1, Rust 1.101, tokio 1.55.1. Middle of 5 runs, with the
range (echo server: middle of 3). Made by `python3 tests/perf/run.py`.

| Per step | Typhoon | Go | Rust | Rust, tokio |
|---|---|---|---|---|
| an empty program | 16.5 ms | 10.7 ms | 10.0 ms | 9.9 ms |
| start a task and get its result | 332.5 ns (284.7 ns to 344.9 ns) | 300.2 ns (283.4 ns to 306.4 ns) | 7.84 µs (7.69 µs to 8.14 µs) | 735.7 ns (693.0 ns to 746.4 ns) |
| round trip between two tasks | 178.4 ns (160.2 ns to 225.2 ns) | 190.1 ns (153.0 ns to 236.6 ns) | 3.72 µs (3.67 µs to 3.87 µs) | 199.7 ns (154.5 ns to 219.2 ns) |
| message, 4 senders to 1 receiver | 34.3 ns (29.3 ns to 37.3 ns) | 40.2 ns (38.8 ns to 41.7 ns) | 63.1 ns (52.0 ns to 84.1 ns) | 120.2 ns (118.2 ns to 124.4 ns) |
| function call | 1.1 ns (1.1 ns to 1.2 ns) | 0.7 ns (0.7 ns to 0.8 ns) | 0.5 ns (0.5 ns to 0.5 ns) |  |
| element of a 20,000,000 prime sieve | 9.3 ns (9.1 ns to 9.4 ns) | 2.7 ns (2.5 ns to 2.8 ns) | 2.8 ns (2.5 ns to 2.8 ns) |  |

| Echo server, 64 bytes | Typhoon | Go | Rust | Rust, tokio |
|---|---|---|---|---|
| 1 connection: requests/s | 55,647 | 78,909 | 64,099 | 64,632 |
| 1 connection: half are faster than | 17 µs | 12 µs | 15 µs | 15 µs |
| 1 connection: 99% are faster than | 34 µs | 21 µs | 21 µs | 27 µs |
| 50 connections: requests/s | 167,940 | 149,782 | 158,549 | 172,192 |
| 50 connections: half are faster than | 292 µs | 328 µs | 310 µs | 284 µs |
| 50 connections: 99% are faster than | 529 µs | 626 µs | 485 µs | 510 µs |
