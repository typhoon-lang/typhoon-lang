# Samples

Run the compute samples with `python3 script/run_ty_samples.py tests/correctness/samples/<name>/main.ty`.
Each fails on a non-zero exit or when its output differs from `expected.txt`.

## Elapsed time

Measured 2026-12-29 on an Apple M4 Pro (macOS), debug builds, one test at a time,
runtime log discarded. Use these to spot large regressions, not as benchmarks.

| Sample | Build | Run (median) | Run (range) | CPU time |
|---|---|---|---|---|
| array_test | 102 ms | 12 ms | 10-22 ms | 5 ms |
| names_test | 90 ms | 13 ms | 11-19 ms | 5 ms |
| grep_test | 96 ms | 50 ms | 44-58 ms | 14 ms |
| lz4_test | 97 ms | 51 ms | 45-61 ms | 18 ms |
| zlib_test | 101 ms | 51 ms | 41-64 ms | 19 ms |
| lz4_compress_test | 99 ms | 61 ms | 51-65 ms | 30 ms |
| regex_test | 100 ms | 63 ms | 53-67 ms | 31 ms |
| task_values_test | 93 ms | 83 ms | 73-85 ms | 82 ms |
| network_integration_test | - | 78 ms | 77-81 ms | - |

Run times are wall-clock over 20 runs (3 for the network sample, which used port 28471
instead of 8080). An empty program takes 11 ms.

| Test suite | Time |
|---|---|
| Compiler, 76 tests | 0.01 s |
| Runtime, 21 tests, one thread | 9.5 s |
| - `test_sched_races` alone | 2,774 ms |
| - `test_coro_stress` alone (added 2026-12-30) | 1,090 ms |
| - `test_memory_lifetime` alone (added 2026-12-30) | 110 ms |
| - `test_net_stress` alone | 1,940 ms |
| - `test_phase4_macos_coroutine_loopback` alone | 171 ms |
| - `test_phase2_into_chan` alone | 135 ms |
| - `test_stack_overflow` alone | 30 ms |
| - each of the other 14 alone | 69-87 ms |

Open question: the samples from grep_test down spend about half or more of their time off
the CPU. Printing and `-O2` make little difference. The scheduler's idle loop, which polls
for I/O about every 10 µs, is a suspect but not confirmed.
