#!/usr/bin/env python3
"""Measure how Typhoon treats its users: python3 tests/ergonomics/run.py [--update]

1. First tries: programs a newcomer would write. They should just work.
2. Mistakes: the compiler should name the problem, on the right line, in words the
   user knows.
3. Spec: every example in llm/spec.md should at least parse.
4. Size: the same programs in Typhoon, Go and Rust.

Whether people like the language still needs people. This only guards what a
program can measure. Failures that are already known are in known.txt: a new one
fails the run, and so does a listed one that now works.
"""

import os
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from cases import FIRST_TRIES, MISTAKE_DECLS, MISTAKES, PROLOGUE

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
EXE = ".exe" if os.name == "nt" else ""
TYC = os.environ.get("TY_BIN", str(ROOT / "target" / "debug" / f"tyc{EXE}"))
# Names from inside the compiler that mean nothing to a user.
INTERNAL = re.compile(r'Con\(|App\(|Var\(|TypeVarId|\bmain__\w+|\b(?:L|R)(?:Brace|Paren|Bracket)\b|\bIntLit\b|\bSemicolon\b|\bSpan\b|__ty_\w+|<unknown>|\.ll:')


def compile_ty(tmp: Path, name: str, source: str) -> tuple[int, str, Path]:
    file = tmp / (re.sub(r"\W+", "_", name) + ".ty")
    file.write_text(source, encoding="utf-8")
    exe = file.with_suffix(EXE or ".bin")
    done = subprocess.run([TYC, "build", str(file), str(exe)], cwd=ROOT, capture_output=True, timeout=60)
    text = done.stderr.decode("utf-8", "replace")
    return done.returncode, re.sub(r"\x1b\[[0-9;]*m", "", text), exe


def first_try(tmp: Path, name: str) -> str | None:
    body, prints, *decls = FIRST_TRIES[name]
    source = PROLOGUE + "".join(decls) + f"\nfn main() -> Int32 {{\n{body}\nreturn 0;\n}}\n"
    code, log, exe = compile_ty(tmp, "try " + name, source)
    if code:
        return "does not compile"
    try:
        done = subprocess.run([exe], capture_output=True, timeout=20, stdin=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        return "does not finish"
    if done.returncode or done.stdout.decode("utf-8", "replace").strip() != prints:
        return "compiles, but gives a wrong result"
    return None


def mistake(tmp: Path, name: str) -> str | None:
    body, words = MISTAKES[name]
    head = PROLOGUE + MISTAKE_DECLS
    if name == "forgotten return":
        head += "^fn nothing() -> Int32 { }\n"
    source = head + "fn main() -> Int32 {\n" + body + "\n}\n"
    line = source[: source.index("^")].count("\n") + 1
    code, log, _ = compile_ty(tmp, "mistake " + name, source.replace("^", ""))
    if not code:
        return "accepted without a word"
    if "panicked" in log:
        return "the compiler crashes"
    at = re.search(r"\.ty:(\d+):\d+: error", log)
    if not at:
        return "not caught until the generated code fails to build"
    # Drop the quoted source lines: naming the problem must come from the compiler.
    said = "\n".join(l for l in log.splitlines() if not re.match(r"\s*\d*\s*\|", l) and l.strip() not in source)
    said = re.sub(r"\S*\.ty\S*", "", said)
    problems = []
    if int(at.group(1)) != line:
        problems.append("points at another line")
    missing = [w for w in words if not re.search(rf"(?<!\w){re.escape(w)}(?!\w)", said)]
    if missing:
        problems.append("does not mention " + ", ".join(missing))
    internal = sorted({m.group(0) for m in INTERNAL.finditer(said)})
    if internal:
        problems.append("shows internal names: " + ", ".join(internal))
    return "; ".join(problems) or None


def spec_examples() -> dict[str, str]:
    text = (ROOT / "llm" / "spec.md").read_text(encoding="utf-8")
    out, title = {}, ""
    for m in re.finditer(r"^#+ ([^\n]+)$|^```typhoon\n(.*?)^```", text, re.M | re.S):
        if m.group(1):
            title = m.group(1).strip()
        elif title.startswith("Tier ") or re.match(r"\.|_ |fn name<", m.group(2)):
            continue  # a list of signatures or patterns, not a program
        elif "..." not in re.sub(r"\.\.\.\w", "", m.group(2)):  # `{ ... }` stands for code left out
            n = sum(k.startswith(f"{title} #") for k in out) + 1
            out[f"{title} #{n}"] = m.group(2)
    return out


def spec_example(tmp: Path, name: str, code: str) -> str | None:
    log = ""
    whole = code if "\nnamespace " in "\n" + code else f"namespace main\n{code}"
    for i, source in enumerate((whole, f"namespace main\nfn main() {{\n{code}\n}}\n")):
        status, log, _ = compile_ty(tmp, f"spec {i} {name}", source)
        if status == 0 or "panicked" not in log and "parse error" not in log:
            return None
    return "does not parse"


def size(path: Path) -> tuple[int, int]:
    code = re.sub(r"//.*", "", path.read_text(encoding="utf-8"))
    lines = [l for l in code.splitlines() if l.strip()]
    return len(lines), len(re.findall(r'"[^"]*"|\w+|[^\w\s]', code))


def main() -> int:
    examples = spec_examples()
    with tempfile.TemporaryDirectory(prefix="ty-ergo-") as d, ThreadPoolExecutor(8) as pool:
        tmp = Path(d)
        jobs = {f"first try: {n}": pool.submit(first_try, tmp, n) for n in FIRST_TRIES}
        jobs |= {f"mistake: {n}": pool.submit(mistake, tmp, n) for n in MISTAKES}
        jobs |= {f"spec: {n}": pool.submit(spec_example, tmp, n, c) for n, c in examples.items()}
        failed = {name: why for name, job in jobs.items() if (why := job.result())}

    for kind, what in (("first try", "first tries work"), ("mistake", "mistakes are explained well"), ("spec", "spec examples parse")):
        total = sum(n.startswith(kind + ":") for n in jobs)
        bad = sum(n.startswith(kind + ":") for n in failed)
        print(f"{total - bad} of {total} {what}")

    print("\nSize in lines / words and symbols:\n\n| Program | Typhoon | Go | Rust |\n|---|---|---|---|")
    for ty in sorted((HERE.parent / "perf").glob("*.ty")):
        if ty.stem != "startup":
            print(f"| {ty.stem} | " + " | ".join("%d / %d" % size(ty.with_suffix(s)) for s in (".ty", ".go", ".rs")) + " |")

    file = HERE / "known.txt"
    head = "# What is not good yet, one per line: name => reason. After fixing one, delete\n# its line. Rebuild the list: python3 tests/ergonomics/run.py --update\n"
    if "--update" in sys.argv[1:]:
        file.write_text(head + "".join(f"{n} => {w}\n" for n, w in sorted(failed.items())), encoding="utf-8")
        return 0
    known = dict(l.split(" => ", 1) for l in file.read_text(encoding="utf-8").splitlines() if " => " in l and not l.startswith("#"))
    changed = [f"NEW      {n}: {w}" for n, w in failed.items() if n not in known]
    changed += [f"CHANGED  {n}: {w} (was: {known[n]})" for n, w in failed.items() if known.get(n, w) != w]
    changed += [f"FIXED    {n}: remove it from known.txt" for n in known if n not in failed]
    print(f"\n{len(failed)} known failures" if not changed else "\n" + "\n".join(changed))
    return bool(changed)


if __name__ == "__main__":
    raise SystemExit(main())
