#!/usr/bin/env python3
"""Compare Typhoon with Go and Rust, without and with tokio: python3 tests/perf/run.py [--quick]

Every workload is the same program in each language, and each checks its own
answer. Typhoon has no clock, so programs are timed from outside, and the time of
an empty program is subtracted. Rounds alternate between languages, so that a busy
moment on the computer does not hit only one of them. The table goes to stdout,
and in CI also to the page of the run.

--quick runs everything once, to check that it works. Its times mean nothing.
"""

import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
TOKIO = HERE / "tokio"
EXE = ".exe" if os.name == "nt" else ""
# Workload: what one step is, and how many steps the program takes.
WORK = {
    "spawn": ("start a task and get its result", 50_000),
    "pingpong": ("round trip between two tasks", 100_000),
    "channel": ("message, 4 senders to 1 receiver", 1_000_000),
    "calls": ("function call", 126_491_971),
    "arrays": ("element of a 20,000,000 prime sieve", 20_000_000),
}


def tyc() -> str:
    # The release build, because it also builds the runtime with optimisation.
    return os.environ.get("TY_BIN", str(ROOT / "target" / "release" / f"tyc{EXE}"))


LANGUAGES = {
    "Typhoon": lambda src, out: [tyc(), "build", f"{src}.ty", out],
    "Go": lambda src, out: ["go", "build", "-o", out, f"{src}.go"],
    "Rust": lambda src, out: ["rustc", "-O", "-o", out, f"{src}.rs"],
    "Rust, tokio": lambda src, out: ["cargo", "build", "--release", "--manifest-path", str(TOKIO / "Cargo.toml"), "--bin", src.name],
}


def build(job: tuple[str, str], out: Path) -> None:
    lang, name = job
    # The Typhoon compiler looks for its standard library in the current directory.
    cmd_out = str(out / f"{name}-{lang}{EXE}")
    cmd = LANGUAGES[lang](HERE / name, cmd_out)
    done = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True, errors="replace")
    if done.returncode:
        sys.exit(f"cannot build {name} in {lang}:\n{done.stderr[-2000:]}")
    if lang == "Rust, tokio":
        shutil.copy(TOKIO / "target" / "release" / f"{name}{EXE}", cmd_out)


def run_once(exe: str) -> float:
    start = time.perf_counter()
    proc = subprocess.Popen([exe], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    # Not wait(timeout=60): that only looks every 50 ms whether the program has ended.
    limit = threading.Timer(60, proc.kill)
    limit.start()
    code = proc.wait()
    took = time.perf_counter() - start
    limit.cancel()
    if code:
        sys.exit(f"{exe} gave a wrong answer (exit {code})")
    return took


def echo_once(server: str, load: str, connections: int, seconds: float) -> list[float]:
    proc = subprocess.Popen([server], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        done = subprocess.run([load, str(connections), str(seconds)], capture_output=True, text=True, timeout=60)
        if done.returncode or proc.poll() is not None:
            sys.exit(f"{server} with {connections} connections: {done.stderr.strip() or 'the server stopped'}")
        return [float(x) for x in done.stdout.split()]
    finally:
        proc.kill()
        proc.wait()


def computer() -> str:
    if sys.platform == "darwin":
        name = subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True).stdout.strip()
    elif sys.platform == "linux":
        found = re.search(r"^model name\s*: (.*)", Path("/proc/cpuinfo").read_text(), re.M)  # ARM has none
        name = found[1] if found else platform.machine()
    else:
        name = platform.processor()
    return f"{name}, {os.cpu_count()} processors, {platform.platform()}"


def show(line: str) -> None:
    print(line, flush=True)
    if page := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(page, "a", encoding="utf-8") as f:
            f.write(line + "\n")


def human(ns: float) -> str:
    return f"{ns / 1000:.2f} µs" if ns >= 1000 else f"{ns:.1f} ns"


def main() -> None:
    quick = "--quick" in sys.argv[1:]
    rounds, echo_rounds, seconds = (1, 1, 0.2) if quick else (5, 3, 1.0)
    langs = [lang for lang, tool in (("Typhoon", tyc()), ("Go", "go"), ("Rust", "rustc"), ("Rust, tokio", "cargo")) if shutil.which(tool)]
    if "Typhoon" not in langs:
        sys.exit("build the compiler first: cargo build --release -p typhoon-cli && cargo build -p typhoon-stdlib")
    if len(langs) < len(LANGUAGES):
        print("not installed, left out:", *(set(LANGUAGES) - set(langs)), file=sys.stderr)
    with tempfile.TemporaryDirectory(prefix="ty-perf-") as tmp:
        out = Path(tmp)
        jobs = [(lang, name) for name in ["startup", *WORK, "echo"] for lang in langs
                # Without tasks it would be the same program as in Rust.
                if lang != "Rust, tokio" or (TOKIO / "src" / "bin" / f"{name}.rs").exists()]
        if "Go" in langs:
            jobs.append(("Go", "load"))
        with ThreadPoolExecutor(4) as pool:
            list(pool.map(lambda job: build(job, out), jobs))

        exe = lambda name, lang: str(out / f"{name}-{lang}{EXE}")
        times = {job: [] for job in jobs if job[1] not in ("echo", "load")}
        for lang, name in times:
            run_once(exe(name, lang))  # macOS checks a new program on its first run
        for n in range(rounds):
            print(f"round {n + 1} of {rounds}", file=sys.stderr)
            for lang, name in times:
                times[lang, name].append(run_once(exe(name, lang)))

        show(computer() + "\n")
        show("| Per step | " + " | ".join(langs) + " |\n|---|" + "---|" * len(langs))
        mid = {job: statistics.median(t) for job, t in times.items()}
        show("| an empty program | " + " | ".join(f"{mid[lang, 'startup'] * 1000:.1f} ms" for lang in langs) + " |")
        for name, (step, count) in WORK.items():
            cells = []
            for lang in langs:
                if (lang, name) not in times:
                    cells.append("")
                    continue
                per = [max(t - mid[lang, "startup"], 0) / count * 1e9 for t in times[lang, name]]
                cells.append(f"{human(statistics.median(per))} ({human(min(per))} to {human(max(per))})")
            show(f"| {step} | " + " | ".join(cells) + " |")

        if "Go" not in langs:
            return
        show("\n| Echo server, 64 bytes | " + " | ".join(langs) + " |\n|---|" + "---|" * len(langs))
        for connections in (1, 50):
            runs = {lang: [] for lang in langs}
            for _ in range(echo_rounds):
                for lang in langs:
                    runs[lang].append(echo_once(exe("echo", lang), exe("load", "Go"), connections, seconds))
            for i, what in enumerate(("requests/s", "half are faster than", "99% are faster than")):
                got = [statistics.median(r[i] for r in runs[lang]) for lang in langs]
                cells = [f"{x:,.0f}" if i == 0 else f"{x:.0f} µs" for x in got]
                show(f"| {connections} connection{'s' * (connections > 1)}: {what} | " + " | ".join(cells) + " |")


if __name__ == "__main__":
    main()
