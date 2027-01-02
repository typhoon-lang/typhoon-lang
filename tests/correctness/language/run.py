"""Runs each program in cases.py, features.py, ownership.py and memory.py. A program that must be rejected needs a message,
not a crash or an error from clang. Usage: python3 tests/correctness/language/run.py [NAME ...]"""
import ctypes
import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

import features
import memory
import ownership
from cases import CASES, PROLOGUE, REJECT

CASES = {name: (PROLOGUE, *case) for name, case in (CASES | features.CASES).items()}
CASES |= {f"attack: {name}": (ownership.PROLOGUE, *case) for name, case in ownership.CASES.items()}
CASES |= {f"stays: {name}": (memory.PROLOGUE, body, 0, *more) for name, (body, *more) in memory.STAYS.items()}
CASES |= {f"grows: {name}": (memory.PROLOGUE, body, 0, *more) for name, (body, *more) in memory.GROWS.items()}
CASES |= {f"closes: {name}": (memory.PROLOGUE, body, 0, *more) for name, (body, *more) in memory.CLOSES.items()}
MAX_MB = 40  # for the programs in memory.GROWS

if os.name != "nt":
    import resource
    resource.setrlimit(resource.RLIMIT_NOFILE, (256, resource.getrlimit(resource.RLIMIT_NOFILE)[1]))  # as on a Mac

TYC = os.path.abspath(os.environ.get("TY_BIN", "target/debug/tyc"))


# Linux counts the memory of the process that starts a program as the program's own, so a small one starts it.
SMALL = """import os, signal, sys
program = os.posix_spawn(sys.argv[1], sys.argv[1:], os.environ)
signal.signal(signal.SIGALRM, lambda *_: os.kill(program, signal.SIGKILL))
signal.alarm(60)
_, status, usage = os.wait4(program, 0)
print(os.waitstatus_to_exitcode(status), usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024))"""


def peak_mb(program):
    """Runs a program to its end: its exit code, and the most memory it had at any time."""
    if os.name != "nt":
        ran = subprocess.run([sys.executable, "-c", SMALL, program], capture_output=True, text=True)
        code, peak = map(int, ran.stdout.split())
        return code, peak // 2**20
    p = subprocess.Popen([program], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        p.wait(60)
    finally:
        p.kill()
    counters = (ctypes.c_size_t * 9)()  # PROCESS_MEMORY_COUNTERS; [1] is PeakWorkingSetSize
    ctypes.windll.psapi.GetProcessMemoryInfo(ctypes.c_void_p(int(p._handle)), counters, ctypes.sizeof(counters))
    return p.returncode, counters[1] // 2**20


def run(folder, number, prologue, body, want, declarations="", stdin=b"", check=None, peak=False):
    source, program = os.path.join(folder, f"c{number}.ty"), os.path.join(folder, f"c{number}.exe")
    path = os.path.join(folder, f"c{number}").replace("\\", "/")
    for file in "f", "g":
        body = body.replace(f"@{file.upper()}", f'let Ok({file}) = open("{path}{file}.txt", 4) else {{ return 99; }};')
    body, declarations = (code.replace("@P", f"{path}p.txt") for code in (body, declarations))
    with open(source, "w") as f:
        f.write(f"{prologue}{declarations}\nfn main() -> Int32 {{\n{body}\n}}\n")
    try:
        built = subprocess.run([TYC, "build", source, program], capture_output=True, text=True, timeout=60)
        if built.returncode or not os.path.exists(program):
            message = re.sub(r"\x1b\[[0-9;]*m", "", built.stdout + built.stderr)
            if "panicked" in message:
                return "the compiler crashes", message
            return (REJECT if re.search(r"error \[E\d+\]", message) else "clang fails"), message
        if peak:
            code, mb = peak_mb(program)
            return (f"{mb} MB of memory" if code == want and mb > MAX_MB else code), ""
        ran = subprocess.run([program], input=stdin, capture_output=True, timeout=60) # Windows in CI opens 9,000 files in some 10 s
        output = ran.stdout.decode(errors="replace")
        if ran.returncode == want and check and not check(output):
            return "wrong output", output
        return ran.returncode, output + ran.stderr.decode(errors="replace")
    except subprocess.TimeoutExpired as e:
        return f"no end after {e.timeout} s", ""


names = sys.argv[1:] or list(CASES)
failed = 0
with tempfile.TemporaryDirectory() as folder, ThreadPoolExecutor() as pool:
    jobs = [(name, pool.submit(run, folder, i, *CASES[name], peak=name.startswith("grows: "))) for i, name in enumerate(names)]
    for name, job in jobs:
        got, output = job.result()
        if got != CASES[name][2]:
            failed += 1
            lines = [line for line in output.splitlines() if not line.startswith("resolve_module")]
            print(f"FAILED {name}: expected {CASES[name][2]}, got {got}", *lines[:6], sep="\n    ")
print(f"{len(names)} programs, {failed} failed")
sys.exit(failed > 0)
