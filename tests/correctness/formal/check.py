#!/usr/bin/env python3
"""Check the models with TLC: TLA_JAR=/path/to/tla2tools.jar python3 check.py

TLC tries every order in which the steps can happen. Each model is checked twice:
as the runtime works, which must be free of errors, and with a known bug switched
on, which TLC must find. A model that misses its bug proves nothing.
"""

import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
# Model: its constants, the constant that switches the bug on, liveness property.
MODELS = {
    "Park": ("Workers = {w1, w2, w3}\nRounds = 3", "EnqueueEarly", "Ends"),
    "Idle": ("Workers = {w1, w2, w3}\nProducers = {p1, p2}", "SkipLastLook", "AllTaken"),
    "Channel": ("Tasks = {t1, t2, t3, t4}\nMaxSends = 3", "CountLate", None),
}


def check(job: tuple[str, bool]) -> bool:
    name, bug = job
    constants, switch, live = MODELS[name]
    with tempfile.TemporaryDirectory(prefix="ty-tla-") as tmp:
        cfg = Path(tmp) / f"{name}.cfg"
        cfg.write_text(f"SPECIFICATION Spec\nCONSTANTS\n{constants}\n{switch} = {str(bug).upper()}\nINVARIANT Safe\n" + (f"PROPERTY {live}\n" if live else ""))
        cmd = ["java", "-XX:+UseParallelGC", "-jar", os.environ["TLA_JAR"], "-deadlock", "-workers", "2", "-metadir", tmp, "-config", str(cfg), str(HERE / f"{name}.tla")]
        done = subprocess.run(cmd, capture_output=True, text=True, cwd=tmp)
    # 0: no error. 12: an invariant is violated. 13: a liveness property is.
    good = done.returncode in ((12, 13) if bug else (0,))
    states = re.findall(r"([\d,]+) distinct states found", done.stdout)[-1:]
    broken = re.findall(r"(?:Invariant|property) \w+|[Tt]emporal properties were violated", done.stdout)[:1]
    print("ok  " if good else "FAIL", name + (f" with {switch}" if bug else ""), *states, "states:", *(broken or ["no error"]), flush=True)
    if not good:
        print(done.stdout[-3000:], done.stderr[-1000:])
    return good


if __name__ == "__main__":
    if not os.environ.get("TLA_JAR"):
        sys.exit("NOT CHECKED: set TLA_JAR to tla2tools.jar (github.com/tlaplus/tlaplus/releases); it needs Java 11 or later")
    with ThreadPoolExecutor(3) as pool:
        sys.exit(not all(list(pool.map(check, [(m, bug) for m in MODELS for bug in (False, True)]))))
