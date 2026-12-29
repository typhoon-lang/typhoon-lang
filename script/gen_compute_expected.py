#!/usr/bin/env python3
"""Regenerate expected.txt for the compute samples from the real tools.

grep_test uses the system `grep`; regex_test uses Python's `re`. Neither uses
Typhoon, so a wrong compiler cannot approve its own output.
"""

import re
import subprocess
from pathlib import Path

SAMPLES = Path(__file__).resolve().parent.parent / "sample"


def grep_text() -> str:
    """Same generator as make_text() in grep_test/main.ty."""
    seed = 42

    def rand(n: int) -> int:
        nonlocal seed
        seed = (seed * 1103515245 + 12345) % 2147483648
        return (seed >> 16) % n

    return "".join(
        "".join("abcde "[rand(6)] for _ in range(rand(40))) + "\n" for _ in range(400)
    )


def grep_expected() -> str:
    patterns = re.findall(r'grep\(out, text, "(.*)"\)', source("grep_test"))
    out = ""
    for pat in patterns:
        hits = subprocess.run(
            ["grep", "-nF", "--", pat], input=grep_text(), capture_output=True, text=True
        )
        assert hits.returncode in (0, 1), hits.stderr
        out += f"== {pat}\n{hits.stdout}"
    return out


def regex_expected() -> str:
    def strings(name: str) -> list[str]:
        body = re.search(rf"let {name} = \[(.*)\]\n", source("regex_test")).group(1)
        return [s.replace("\\\\", "\\") for s in re.findall(r'"([^"]*)"', body)]

    out = ""
    for pat in strings("patterns"):
        for text in strings("texts"):
            m = re.search(pat, text)
            out += f"{pat}\t{text}\t{f'{m.start()}-{m.end()}' if m else '-'}\n"
    return out


def source(sample: str) -> str:
    return (SAMPLES / sample / "main.ty").read_text()


for sample, expected in (("grep_test", grep_expected()), ("regex_test", regex_expected())):
    (SAMPLES / sample / "expected.txt").write_text(expected)
