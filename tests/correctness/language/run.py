"""Runs each program in cases.py. A program that must be rejected needs a message, not a
crash or an error from clang. Usage: python3 tests/correctness/language/run.py [NAME ...]"""
import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

from cases import CASES, PROLOGUE, REJECT

TYC = os.path.abspath(os.environ.get("TY_BIN", "target/debug/tyc"))


def run(folder, number, body, declarations):
    source, program = os.path.join(folder, f"c{number}.ty"), os.path.join(folder, f"c{number}.exe")
    with open(source, "w") as f:
        f.write(f"{PROLOGUE}{declarations}\nfn main() -> Int32 {{\n{body}\n}}\n")
    try:
        built = subprocess.run([TYC, "build", source, program], capture_output=True, text=True, timeout=60)
        if built.returncode or not os.path.exists(program):
            message = re.sub(r"\x1b\[[0-9;]*m", "", built.stdout + built.stderr)
            if "panicked" in message:
                return "the compiler crashes", message
            return (REJECT if re.search(r"error \[E\d+\]", message) else "clang fails"), message
        ran = subprocess.run([program], capture_output=True, text=True, timeout=10)
        return ran.returncode, ran.stdout + ran.stderr
    except subprocess.TimeoutExpired as e:
        return f"no end after {e.timeout} s", ""


names = sys.argv[1:] or list(CASES)
failed = 0
with tempfile.TemporaryDirectory() as folder, ThreadPoolExecutor() as pool:
    jobs = [(name, pool.submit(run, folder, i, CASES[name][0], CASES[name][2])) for i, name in enumerate(names)]
    for name, job in jobs:
        got, output = job.result()
        if got != CASES[name][1]:
            failed += 1
            lines = [line for line in output.splitlines() if not line.startswith("resolve_module")]
            print(f"FAILED {name}: expected {CASES[name][1]}, got {got}", *lines[:6], sep="\n    ")
print(f"{len(names)} programs, {failed} failed")
sys.exit(failed > 0)
