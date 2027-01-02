# What we tried to make Typhoon faster

Also what did not work, so that nobody tries it again without a reason. Add a row for each new attempt.
The rule for all of them: no `-O` for Typhoon programs.

Compare figures within a row only. They come from different days, and runs differ by some 5 to 10%.
**Mac** is an M4 Pro with 12 workers, **VM** is Linux 6.12 on that Mac with 4 processors, **CI** is GitHub's
machine. Echo figures are requests per second, where higher is better.

## Echo server and sockets

| Attempt | Where | Before | After | Result |
|---|---|---|---|---|
| Try a read or write at once, and register each socket with epoll or kqueue only once. Was: one io_uring ring for all workers, one call per operation, under a lock | VM, 50 connections | 321,453 | 688,631 | **Kept** |
| The same | VM, 1 connection | 23,098 | 23,796 | No difference |
| The same | CI Linux, 50 connections | 100,788 (Go 220,916) | 186,544 (Go 183,415) | Two runs on different computers: compare with Go |
| The same | Mac, 1 and 50 connections | 55,670 and 164,954 | 56,235 and 168,304 | No difference |
| Its drawback: one quiet connection beside 8 that send without a pause, median wait | VM | 0.06 ms | 9.87 ms | Had to be fixed, next row |
| Give way after 16 reads or writes that did not wait | VM | 9.87 ms | 0.06 ms | **Kept**, and as fast with 50 connections |
| Give way after 64 | VM | 9.87 ms | 0.16 ms | 16 is better and as fast |
| Turn io_uring off, with the old epoll code | VM, 50 connections | 305,510 | 387,767 | Led to the first row |
| Write to the socket at once, read through io_uring | VM, 50 connections | 308,650 | 266,326 | Slower on Linux, kept on macOS only until the first row |
| The same | Mac, 50 connections | 140,800 | 166,400, with the lock and search below | **Kept** |
| On macOS, look for events once more before sleeping | Mac, 1 connection | 49,000 | 55,900, with the same | **Kept** |
| A worker without work looks around 500 times before it sleeps | VM, 1 connection | 23,228 | 23,347 | No difference |
| 3,000 times | VM, 1 connection | 23,228 | 26,627 (Go 26,498) | Dropped: 1.2 processors instead of 0.47 |
| Do not replace the worker that watches the network while it runs a task | Mac, 1 connection | 55,900 | 66,500 | Dropped: other connections may wait up to 10 ms |
| Without `EV_VANISHED`, reads first, longer polling | Mac, 1 connection | | | No difference |

### Is io_uring slow?

No, our use of it was. Three small servers in C, 4 threads, against ours in the VM:

| | 50 connections | 1 connection |
|---|---|---|
| C, io_uring, a ring per thread, all operations of a round in one call | 739,393 | 28,486 |
| Typhoon, epoll | 720,482 | 23,378 |
| C, io_uring, a ring per thread, a call per operation | 702,395 | 28,430 |
| C, epoll | 701,237 | 28,527 |
| Typhoon, one ring for all workers | 304,020 | 23,098 (another run) |

A ring per worker could be some 5% faster than epoll, which is within the noise here. It makes moving tasks
between workers harder, and the port of a killed server stays taken for some 10 ms. Files still use the ring:
epoll cannot wait for them.

With 1 connection we make 3 `futex` calls per request, C none and Go 0.47: the worker that gets the data
wakes another one to watch the network. The last rows of the first table are about that.

## Tasks and channels

| Attempt | Where | Before | After | Result |
|---|---|---|---|---|
| Hand the memory of finished tasks on in batches; look at a counter before locking the global queue | Mac, start a task | 2.65 µs | 1.02 µs | **Kept** |
| The same | Mac, round trip | 644 ns | 366 ns | **Kept** |
| One worker searches at a time, leaves a lone task for a moment and takes half of a longer queue | Mac, start a task | 1,294 ns | 737 ns | **Kept** |
| The same | Mac, round trip | 462 ns | 273 ns | **Kept** |
| The same | VM, round trip | 303 ns | 227 ns | **Kept** |
| Search 60 rounds instead of 10 | VM, 50 connections | | 8% slower | Dropped |
| `os_unfair_lock` with a short spin instead of a pthread mutex | Mac, message | 85 ns | 43 ns | **Kept** |
| A semaphore as the lock | Mac | | 20 times slower | Dropped |
| A cache line of its own for each worker, the global queue and the idle counters | Mac, round trip | 359 ns | 282 ns | **Kept**. Before, unrelated changes moved it between 299 and 359 ns |
| The same | VM | 238 ns | 233 ns | No difference |
| The same room in the channels of all languages in the benchmark | Mac, start a task | 1.02 µs | 0.79 µs | **Kept**: a fairer benchmark, not a faster Typhoon |
| Pages of 512 bytes that double, not 16 KB, for small messages | Mac, 100,000 waiting texts | 1.57 GB, 0.22 s | 57 MB, 0.02 s | **Kept** |
| Channels grow with what waits in them | Mac, 1,000 nearly empty ones | 420 MB | 18 MB | **Kept** |
| Channels give back half when three quarters are empty | VM, 300 channels after a burst | 72 MB | under 40 MB | **Kept**, messages cost the same |
| jemalloc or tcmalloc | Mac | `malloc` and `free` take 14 to 19 ns | | Not tried: some 4% of the cheapest socket round trip |

## Calls and arrays

| Attempt | Where | Before | After | Result |
|---|---|---|---|---|
| A function compares the clock itself instead of calling `ty_safepoint()` | Mac, call | 2.33 ns | 1.11 ns | **Kept** |
| Read, write and append to arrays without a call, appends in the order that stays fast | Mac, sieve | 16.0 ns | 8.7 ns | **Kept** |
| The size of an element as a constant, not read from the array | Mac, sieve | 9.80 ns | 11.31 ns | Slower, dropped |
| And do not read the address of the array again | Mac, sieve | 9.80 ns | 11.71 ns | Slower, dropped |
| And one test less for shared arrays | Mac, sieve | 9.80 ns | 12.24 ns | Slower, dropped |

Go takes 2.8 ns for the sieve. Without `-O`, clang keeps every variable in memory and reads it back.
Why less code was slower is not known; a guess is that it reads values back too soon after writing them.

## Part by part

Measured with `parts.py`, which also shows where the time goes. Figures are billions of processor cycles
on the Mac unless the row says otherwise. Less is better.

| Attempt | Where | Before | After | Result |
|---|---|---|---|---|
| The compiler stops searching outer scopes once it has found every type variable | 4,000 functions | 0.49 s | 0.40 s | **Kept**. It was quadratic: nearly half the time with 20,000 functions |
| Change an array inside a struct in place, and do not count a read as a second owner | Append 40,000 elements | 10.4 billion instructions | 0.02 | **Kept**. It copied the whole array for each append |
| Loops that allocate nothing do not check their memory. Found from what the functions they call do | With the next four | | | **Kept**. The check was 9 to 19% of most parts |
| Small functions without a loop do not look at the clock, and are put into the loops that call them | | | | **Kept** |
| `if let Some(x) = xs[i]` and `match` read the element without making an Option | | | | **Kept** |
| Read a field without loading the whole struct | | | | **Kept** |
| Append a byte to a `Buf` without a call | bytes | 0.33 | 0.29 (Go 0.31) | **Kept** |
| All of these: structs | structs | 0.26 | 0.19 (Go 0.05) | |
| matrix | matrix | 0.51 | 0.39 (Go 0.11) | |
| sort | sort | 2.27 | 1.95 (Go 0.88) | |
| closures and interfaces | iface | 0.39 | 0.32 (Go 0.11) | |
| The same, but without telling that reading an element does not allocate | sort | 6.9 billion instructions | 8.7 | A mistake: one missing name in `NO_ALLOC` and loops keep their check |
| Write numbers as text without `snprintf` | text | 0.73 | 0.30 (Go 0.27), with the above | **Kept** |
| Read and write files on disk at once, without io_uring or looking up their kind each time | VM, file | 2,003 ms | 80 ms (Go 74 to 162) | **Kept**. On Linux a read that has to wait for the disk still goes through io_uring |
| The same, and blocks up to 128 KB from `malloc` instead of the system | Mac, file | 2.1 times Go | 1.1 times Go | **Kept** |
| Ask whether a recursion should free memory without a call | tree | 0.48 | 0.51 | No difference, kept because one C function less |
| Try a lock 5 times before sleeping | VM, message | 54 ns | 66 ns | Slower: too short to help, and it costs |
| 10 times | VM, message | 54 ns | 44 ns | |
| 40 times, as on the Mac | VM, message | 54 ns | 37 ns (Go 33) | **Kept**. Starting tasks and round trips cost the same |
| Use a fiber again instead of making one for each task | Windows, start a task | 18 µs (Go 0.58, tokio 0.74) | not measured | **Kept**, CI has to show it |

What is left: structs, matrix, tree and interface calls take 2.4 to 3.5 times as long as Go. In `matrix` all the
time is in the program's own code, where every value goes through memory without `-O`. In `tree` it is mostly
making arrays of one element.

Not marking an array as shared when a pattern binds it, which is part of the rows above, gave wrong answers at
first: `let mut Some(row) = rows[1]` may change `row`, and that changed `rows`. 858 programs passed, and a sample
found it. All ways from an array that is only read to a variable that changes it are in `language/cases.py` now.

## Mistakes in measuring

- Do not measure while test suites run, and run the versions in turns, not one after the other.
- `cargo` and CMake do not rebuild the runtime when a copied file has an older date. A comparison then
  compares a version with itself: `touch` the files, and look for a new symbol with `nm`.
- The position of code and data in memory alone changed results by 20%. Shift it, and measure again.
