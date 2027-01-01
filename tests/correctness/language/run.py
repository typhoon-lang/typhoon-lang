"""Runs each program in cases.py and ownership.py. A program that must be rejected needs a message, not a
crash or an error from clang. Usage: python3 tests/correctness/language/run.py [NAME ...]"""
import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

import ownership
from cases import CASES, PROLOGUE, REJECT

CASES = {name: (PROLOGUE, *case) for name, case in CASES.items()}
CASES |= {f"attack: {name}": (ownership.PROLOGUE, *case) for name, case in ownership.CASES.items()}

TYC = os.path.abspath(os.environ.get("TY_BIN", "target/debug/tyc"))


def run(folder, number, prologue, body, want, declarations="", stdin=b"", check=None):
    source, program = os.path.join(folder, f"c{number}.ty"), os.path.join(folder, f"c{number}.exe")
    path = os.path.join(folder, f"c{number}").replace("\\", "/")
    for file in "f", "g":
        body = body.replace(f"@{file.upper()}", f'let Ok({file}) = open("{path}{file}.txt", 4) else {{ return 99; }};')
    declarations = declarations.replace("@P", f"{path}p.txt")
    with open(source, "w") as f:
        f.write(f"{prologue}{declarations}\nfn main() -> Int32 {{\n{body}\n}}\n")
    try:
        built = subprocess.run([TYC, "build", source, program], capture_output=True, text=True, timeout=60)
        if built.returncode or not os.path.exists(program):
            message = re.sub(r"\x1b\[[0-9;]*m", "", built.stdout + built.stderr)
            if "panicked" in message:
                return "the compiler crashes", message
            return (REJECT if re.search(r"error \[E\d+\]", message) else "clang fails"), message
        ran = subprocess.run([program], input=stdin, capture_output=True, timeout=10)
        output = ran.stdout.decode(errors="replace")
        if ran.returncode == want and check and not check(output):
            return "wrong output", output
        return ran.returncode, output + ran.stderr.decode(errors="replace")
    except subprocess.TimeoutExpired as e:
        return f"no end after {e.timeout} s", ""


names = sys.argv[1:] or list(CASES)
failed = 0
with tempfile.TemporaryDirectory() as folder, ThreadPoolExecutor() as pool:
    jobs = [(name, pool.submit(run, folder, i, *CASES[name])) for i, name in enumerate(names)]
    for name, job in jobs:
        got, output = job.result()
        if got != CASES[name][2]:
            failed += 1
            lines = [line for line in output.splitlines() if not line.startswith("resolve_module")]
            print(f"FAILED {name}: expected {CASES[name][2]}, got {got}", *lines[:6], sep="\n    ")
print(f"{len(names)} programs, {failed} failed")
sys.exit(failed > 0)
