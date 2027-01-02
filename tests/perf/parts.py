#!/usr/bin/env python3
"""Where does the time go? python3 tests/perf/parts.py [--where] [part...]

Each program in parts/ works one part of the language hard, next to the same program in
Go. Medians of 5 runs, in turns. With --where: the functions where Typhoon spends its
time, from `sample` on macOS and from `perf` on Linux. Ignore __psynch_cvwait there: those
are the workers that sleep.

Part `compiler` times the compiler on a generated program of 4,000 functions.
"""

import os
import platform
import re
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
TYC = os.environ.get("TY_BIN", str(ROOT / "target" / "release" / "tyc"))
MAC = platform.system() == "Darwin"


def measure(cmd: list[str], cwd: str | Path) -> tuple[float, ...]:
    """Seconds, seconds of processor time, MB, and on macOS billions of instructions."""
    start = time.perf_counter()
    # Instructions vary much less between runs than time does.
    prog = subprocess.Popen((["/usr/bin/time", "-l"] if MAC else []) + cmd, cwd=cwd,
                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    err = prog.stderr.read()
    _, status, used = os.wait4(prog.pid, 0)
    seconds = time.perf_counter() - start
    if status:
        sys.exit(f"{cmd} failed:\n{err[-2000:]}")
    number = lambda what: float(re.search(rf"([\d.]+)\s+{what}", err)[1])
    mb = number("maximum resident") / 1e6 if MAC else used.ru_maxrss / 1e3
    return seconds, used.ru_utime + used.ru_stime, mb, number("instructions retired") / 1e9 if MAC else 0.0


def where(prog: str, cwd: str) -> str:
    if MAC:
        running = subprocess.Popen([prog], cwd=cwd, stdout=subprocess.DEVNULL)
        text = subprocess.run(["sample", str(running.pid), "5", "1", "-mayDie"], capture_output=True, text=True).stdout
        running.wait()
        return text.partition("Sort by top of stack")[2].partition("Binary Images")[0]
    # cpu-clock: virtual machines have no counters.
    subprocess.run(["perf", "record", "-q", "-F", "7000", "-e", "cpu-clock", "-o", "perf.data", prog], cwd=cwd, stdout=subprocess.DEVNULL, check=True)
    text = subprocess.run(["perf", "report", "-i", "perf.data", "--stdio", "-F", "overhead,symbol"], cwd=cwd, capture_output=True, text=True).stdout
    return "\n".join([line for line in text.splitlines() if "%" in line][:15])


def compiler(tmp: str) -> None:
    f = "fn f{0}(x: Int32) -> Int32 {{ let p = P {{ a: x, b: {0} }}; let mut s = 0; let mut i = 0; while i < 10 {{ if i % 2 == 0 {{ s = s + p.a }} else {{ s = s + p.b }} i = i + 1 }} s }}\n"
    source = Path(tmp) / "many.ty"
    source.write_text("namespace main\nstruct P { a: Int32, b: Int32 }\n" + "".join(f.format(i) for i in range(4000)) + "fn main() { let t = f0(1) }\n")
    runs = [measure([TYC, "build", str(source), f"{tmp}/many", "--compile"], ROOT) for _ in range(5)]
    print("compiler, 4,000 functions: {:.2f} s, {:.2f} s of processor, {:.0f} MB, {:.1f} billion instructions".format(*map(statistics.median, zip(*runs))))


def main() -> None:
    args = sys.argv[1:]
    look = "--where" in args
    parts = [a for a in args if a != "--where"] or sorted(p.stem for p in (HERE / "parts").glob("*.ty")) + ["compiler"]
    with tempfile.TemporaryDirectory() as tmp:
        print(f"{'':10}{'Typhoon s':>10}{'cpu':>6}{'MB':>5}{'Ginstr':>8} |{'Go s':>6}{'cpu':>6}{'MB':>5}{'Ginstr':>8} | times Go")
        for part in parts:
            if part == "compiler":
                compiler(tmp)
                continue
            ty, go = f"{tmp}/{part}-ty", f"{tmp}/{part}-go"
            for cmd in [TYC, "build", str(HERE / "parts" / f"{part}.ty"), ty], ["go", "build", "-o", go, str(HERE / "parts" / f"{part}.go")]:
                subprocess.run(cmd, cwd=ROOT, check=True, capture_output=True)
            runs = [(measure([ty], tmp), measure([go], tmp)) for _ in range(5)]
            t, g = ([statistics.median(x) for x in zip(*side)] for side in zip(*runs))
            print("{:10}{:10.2f}{:6.2f}{:5.0f}{:8.2f} |{:6.2f}{:6.2f}{:5.0f}{:8.2f} | {:.1f}".format(part, *t, *g, t[1] / g[1]), flush=True)
            if look:
                print(where(ty, tmp))


main()
