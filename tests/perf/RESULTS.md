# Benchmark results

2027-01-01, Apple M4 Pro, macOS 15.8, Go 1.27.1, Rust 1.101, tokio 1.55.1. Middle of 5 runs, with the
range (echo server: middle of 3). Made by `python3 tests/perf/run.py`.

| Per step | Typhoon | Go | Rust | Rust, tokio |
|---|---|---|---|---|
| an empty program | 15.7 ms | 10.8 ms | 10.1 ms | 10.2 ms |
| start a task and get its result | 2.65 µs (2.60 µs to 2.67 µs) | 302.5 ns (280.7 ns to 331.6 ns) | 7.65 µs (7.50 µs to 7.96 µs) | 763.0 ns (723.9 ns to 778.5 ns) |
| round trip between two tasks | 643.9 ns (616.8 ns to 678.8 ns) | 188.7 ns (161.2 ns to 201.1 ns) | 3.73 µs (3.66 µs to 3.88 µs) | 207.1 ns (185.8 ns to 220.5 ns) |
| message, 4 senders to 1 receiver | 79.9 ns (78.7 ns to 81.3 ns) | 38.8 ns (33.3 ns to 41.7 ns) | 60.5 ns (58.5 ns to 73.2 ns) | 122.5 ns (118.6 ns to 123.6 ns) |
| function call | 1.1 ns (1.1 ns to 1.2 ns) | 0.7 ns (0.7 ns to 0.7 ns) | 0.5 ns (0.5 ns to 0.6 ns) |  |
| element of a 20,000,000 prime sieve | 16.0 ns (14.8 ns to 16.3 ns) | 2.8 ns (2.6 ns to 2.9 ns) | 2.7 ns (2.6 ns to 2.9 ns) |  |

| Echo server, 64 bytes | Typhoon | Go | Rust | Rust, tokio |
|---|---|---|---|---|
| 1 connection: requests/s | 49,385 | 79,354 | 64,152 | 65,233 |
| 1 connection: half are faster than | 18 µs | 12 µs | 15 µs | 15 µs |
| 1 connection: 99% are faster than | 43 µs | 21 µs | 21 µs | 25 µs |
| 50 connections: requests/s | 141,778 | 151,349 | 157,648 | 172,735 |
| 50 connections: half are faster than | 345 µs | 320 µs | 311 µs | 283 µs |
| 50 connections: 99% are faster than | 633 µs | 632 µs | 491 µs | 508 µs |
