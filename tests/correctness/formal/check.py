#!/usr/bin/env python3
"""Check the models with TLC: TLA_JAR=/path/to/tla2tools.jar python3 check.py

TLC tries every order in which the steps can happen. Each model is checked as the
runtime works, which must be free of errors, and again with each of its known bugs
switched on, which TLC must find. A model that misses its bug proves nothing.
"""

import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
# Model, and perhaps which size of it: its constants, the constants that each switch a bug on, liveness property.
MODELS = {
    "Park": ("Workers = {w1, w2, w3}\nRounds = 3", ["EnqueueEarly", "DropFailure"], "Ends"),
    "Idle": ("Main = m\nWorkers = {w1}\nProducers = {p1, p2}\nNobody = nobody", ["SkipLastLook", "LeaveAnyway", "SkipLeft", "LeaveSearching"], None),
    "Idle small": ("Main = m\nWorkers = {w1}\nProducers = {p1}\nNobody = nobody", ["WakerCounts"], "AllDone"),
    "Channel": ("Tasks = {t1, t2, t3, t4}\nMaxSends = 3", ["CountLate"], None),
    "Queue": ("Senders = {s1, s2}\nReceivers = {r1, r2}\nEach = 2\nCap = 1", ["NoMoveUp"], "Ends"),
    "Select": ("Selects = {s1, s2}\nChannels = {a, b}\nEach = 2", ["NoSecondLook", "NoFlag"], "Ends"),
    "Deque": ("Thieves = {t1, t2}\nItems = 4\nCap = 2", ["NoFence"], None),
    "Accept": ("Tasks = {t1, t2, t3}\nClients = 3", ["OneSlot", "CloseForgets", "FreeAtClose"], "Served"),
    "Socket": ("Chunks = 3", ["CloseWithHalf"], "Ends"),
    "Watch": ("Chunks = 3\nStrays = 2", ["NoLook", "ClearLate"], "Ends"),
}


def check(job: tuple[str, str | None]) -> bool:
    name, bug = job
    constants, _, live = MODELS[name]
    spec = name.split()[0]
    switches = [s for model in MODELS if model.split()[0] == spec for s in MODELS[model][1]]
    with tempfile.TemporaryDirectory(prefix="ty-tla-") as tmp:
        cfg = Path(tmp) / f"{spec}.cfg"
        cfg.write_text(f"SPECIFICATION Spec\nCONSTANTS\n{constants}\n" + "".join(f"{s} = {str(s == bug).upper()}\n" for s in switches) + "INVARIANT Safe\n" + (f"PROPERTY {live}\n" if live else ""))
        cmd = ["java", "-XX:+UseParallelGC", "-jar", os.environ["TLA_JAR"], "-deadlock", "-workers", "2", "-metadir", tmp, "-config", str(cfg), str(HERE / f"{spec}.tla")]
        done = subprocess.run(cmd, capture_output=True, text=True, cwd=tmp)
    # 0: no error. 12: an invariant is violated. 13: a liveness property is.
    good = done.returncode in ((12, 13) if bug else (0,))
    states = re.findall(r"([\d,]+) distinct states found", done.stdout)[-1:]
    broken = re.findall(r"(?:Invariant|property) \w+|[Tt]emporal properties were violated", done.stdout)[:1]
    print("ok  " if good else "FAIL", name + (f" with {bug}" if bug else ""), *states, "states:", *(broken or ["no error"]), flush=True)
    if not good:
        print(done.stdout[-3000:], done.stderr[-1000:])
    return good


if __name__ == "__main__":
    if not os.environ.get("TLA_JAR"):
        sys.exit("NOT CHECKED: set TLA_JAR to tla2tools.jar (github.com/tlaplus/tlaplus/releases); it needs Java 11 or later")
    with ThreadPoolExecutor(3) as pool:
        sys.exit(not all(list(pool.map(check, [(m, bug) for m in MODELS for bug in (None, *MODELS[m][1])]))))
