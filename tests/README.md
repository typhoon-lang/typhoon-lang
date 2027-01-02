# Tests

| Kind | Question | Where | Run |
|---|---|---|---|
| Correctness | Does the runtime keep its promises in every order of events? Do programs give the right answer? | `correctness/` | below |
| Fuzzing | Does every combination of syntax work? | `fuzz/` | `typhoon-fuzz combine`, `typhoon-fuzz mutate SEED` |
| Performance | How fast is it next to Go and Rust? | `perf/` | `python3 tests/perf/run.py` |
| Ergonomics | Is it good to its users? | `ergonomics/` | `python3 tests/ergonomics/run.py` |

Build first: `cargo build && cargo build -p typhoon-stdlib && cargo build --release -p typhoon-cli`.
`typhoon-fuzz` is then in `target/debug/`. Run everything from the root of the repository.

## Correctness

- `correctness/formal/`: TLA+ models of the parts of the runtime where the order of
  events matters: a coroutine that parks while it is being woken (`Park`), workers that
  go to sleep while work arrives (`Idle`), stealing work (`Deque`), sending, receiving
  and closing (`Queue`), waiting on several channels (`Select`), when a channel is freed (`Channel`), several tasks that accept
  on one listener (`Accept`), and when a socket is closed (`Socket`).
  `TLA_JAR=tla2tools.jar python3 tests/correctness/formal/check.py` tries every order.
  It needs Java 11 or later; without one, run it in a container of the `eclipse-temurin`
  image that also has Python. `Idle` also covers how the runtime finds out that all tasks wait
  for each other. Each model must also find the bugs that are switched on in it.
  A model describes the C code, it is not made from it: change both together.
- `correctness/samples/`: whole programs with a known result.
  `python3 script/run_ty_samples.py tests/correctness/samples/NAME/main.ty`
- `correctness/language/`: small programs, one per rule of the language, with the exit code
  each must give, or that the compiler must reject it.
  `python3 tests/correctness/language/run.py [NAME ...]`. A bug gets its case here first.
  `features.py` holds generics, interfaces, closures, tuples, patterns, `select` and `join`.
  `ownership.py` holds the programs that tried to break the ownership rules (spec section 10).
  `memory.py` holds long loops that must not need more and more memory, and values that must
  survive while a loop frees its rounds (spec section 4). A debug build frees them as often as
  it can and overwrites or unmaps what it freed, so a lost pointer shows. It also holds
  files and sockets that nobody closes. Ports are below 32768: Linux gives the others to
  outgoing connections.
  `random_programs.py FIRST END` writes programs of loops, recursion and values that live
  across rounds, one per seed, and works out in Python what each must print.
- Unit and stress tests stay in the crates that build them:
  `cargo test -p typhoon-compiler` and `cargo test -p typhoon-runtime -- --test-threads=1`
  (sources in `crates/runtime/test/`).
  `script/stress.sh SEED [address|thread]` builds the stress tests to stall at random inside
  race windows, and looks for memory errors or data races. Windows has only the stalls.

CI (`.github/workflows/test.yml`) uses one machine each for Linux, macOS and Windows. Formal
models, fuzzing and ergonomics do not depend on the system: Linux only.

## Fuzzing

`combine` writes each value form in each place a value can go, each form inside each
other, each pattern in each kind of match, and each type inside each other. It works out
the result itself, in `fuzz/src/grammar.rs`, and compares. To cover new syntax, add one
line there. `mutate` damages real programs. The compiler may refuse them but not crash.

## Performance

`perf/RESULTS.md` (what was tried is in `perf/ATTEMPTS.md`) has the last full run. The compiler does not optimise Typhoon code yet
(clang gets no `-O`). Rust is there twice: with threads, as its standard library has no
tasks, and with the tasks of tokio, where a program uses any. CI
measures too, on the page of each run, but no time fails it: its computers are shared, so
compare languages within a run, not one run with another.

`python3 tests/perf/parts.py` measures each part of the language by itself (bytes, text, structs,
arrays, allocation, interfaces, printing, files, the compiler), and with `--where` shows the
functions that take the time. Start there before changing something to make it faster.

## Ergonomics

Counts how many first tries of a newcomer work, how many mistakes get a helpful message,
how many examples in `llm/spec.md` parse, and how long programs are next to Go and Rust.
That guards what a program can measure. Whether people like the language needs people.

## Known failures

`fuzz/known.txt` and `ergonomics/known.txt` list what does not work yet. A new failure
fails the run. So does a listed one that now works: delete its line. The lists are the
to-do list for the language.
