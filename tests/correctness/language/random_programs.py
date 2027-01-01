"""Random programs of loops, recursion and values that live across rounds.

Python runs the same statements next to the generator, so the right output is known. A
value that was freed too early, or moved without its parts, prints something else.

  TY_BIN=target/debug/tyc python3 tests/correctness/language/random_programs.py 0 200

tries the seeds 0 to 199. A debug build frees after every round."""
import os
import random
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

import memory

MAX_OUTPUT = 30_000_000
DECLARATIONS = """
fn mix(a: Str, b: Str, n: Int32) -> Str { let mut x = a; let mut y = b; let mut i = 0; while i < n { let t = x; x = y; y = t; if i % 3 == 1 { y = num(i); } let junk = long(i); i += 1; } return x; }
fn fill(b: Buf, s: Str, n: Int32) { let mut i = 0; while i < n { b.push_str(s); b.push_str(num(i)); i += 1; } }
fn rev(xs: [Str]) -> [Str] { let mut r: [Str] = []; let mut i = xs.len() - 1; while i >= 0 { if let Some(s) = xs[i] { r += s; } i -= 1; } return r; }
fn nest(s: Str, n: Int32) -> Str { let junk = long(n); if n == 0 { return s; } let inner = nest(s, n - 1); let b = Buf {}; b.push_str(num(n)); b.push_str(inner); return b.toStr(); }
fn count(xs: [Str], s: Str, n: Int32) -> [Str] { let junk = long(n); if n == 0 { return xs; } return count(xs + [s, num(n)], s, n - 1); }
fn tree(b: Buf, s: Str, n: Int32) -> [Str] { let junk = long(n); if n == 0 { b.push_str(s); return [s]; } let l = tree(b, s, n - 1); return l + tree(b, num(n), n - 1); }
"""
START = 'let out = Stdout {}; let table = [long(7), "seven", num(7)]; let z = 3; let mut s0 = "a"; let mut s1 = long(1); let mut s2 = ""; let mut xs = ["p", long(2)]; let mut ys: [Str] = []; let mut zz: [[Str]] = []; let mut p = Page { items: [], title: "t" }; let mut o: Option<Str> = None; let b = Buf {}; '
PRINT = ' for s in [s0, s1, s2] + xs + ys { out.println(s); } for r in zz { for x in r { out.println(x); } } for x in p.items { out.println(x.name); out.println(num(x.n)); } out.println(p.title); if let Some(t) = o { out.println(t); } out.println(b.toStr()); for s in table { out.println(s); } return 0; '


def long(n):
    return "0123456789" * 70 + str(n)


def mix(a, b, n):
    for i in range(n):
        a, b = b, a
        if i % 3 == 1:
            b = str(i)
    return a


def tree(v, s, n):
    if n == 0:
        v["b"] += s
        return [s]
    left = tree(v, s, n - 1)
    return left + tree(v, str(n), n - 1)


class Break(Exception):
    pass


class Continue(Exception):
    pass


class Program:
    """Each statement is its code, and a function that does the same to the values `v`."""

    def __init__(self, seed):
        self.r = random.Random(seed)
        self.names = 0
        self.depth = 0
        self.loop_texts = []  # variables of the `for` loops around
        code, run = self.block(["z"], 9)
        v = dict(z=3, s0="a", s1=long(1), s2="", xs=["p", long(2)], ys=[], zz=[], items=[], title="t", o=None, b="", table=[long(7), "seven", "7"])
        run(v)
        self.source = memory.PROLOGUE + DECLARATIONS + "fn main() -> Int32 { " + START + code + PRINT + "}\n"
        items = [line for name, n in v["items"] for line in (name, str(n))]
        lines = [v["s0"], v["s1"], v["s2"], *v["xs"], *v["ys"], *(x for row in v["zz"] for x in row), *items, v["title"]]
        self.output = "\n".join(lines + [v["o"]] * (v["o"] is not None) + [v["b"]] + v["table"]) + "\n"

    def block(self, numbers, n):
        parts = [self.statement(numbers) for _ in range(n)]

        def run(v):
            for _, effect in parts:
                effect(v)
        return " ".join(code for code, _ in parts), run

    def text(self):
        return self.r.choice(["s0", "s1", "s2"] + self.loop_texts)

    def new_name(self, letter):
        self.names += 1
        return letter + str(self.names)

    def statement(self, numbers):
        simple = [self.number, self.long_text, self.copy, self.append, self.append, self.array_copy, self.literal, self.set_element, self.get_element,
                  self.add_row, self.get_row, self.add_item, self.set_title, self.get_title, self.set_option, self.get_option, self.push, self.call_mix,
                  self.read_table, self.recurse, self.recurse]
        nested = [self.reverse, self.call_fill, self.for_loop, self.while_loop, self.while_loop] + [self.leave] * (self.depth > 0)
        return self.r.choice(simple + nested * (self.depth < 3))(numbers)

    # Each takes the numbers in scope.
    def number(self, numbers):
        to, i, k = self.r.choice(["s0", "s1", "s2"]), self.r.choice(numbers), self.r.randrange(7)
        return f"{to} = num({i} * 7 + {k});", lambda v: v.update({to: str(v[i] * 7 + k)})

    def long_text(self, numbers):
        to, i = self.r.choice(["s0", "s1", "s2"]), self.r.choice(numbers)
        return f"{to} = long({i});", lambda v: v.update({to: long(v[i])})

    def copy(self, _):
        to, s = self.r.choice(["s0", "s1", "s2"]), self.text()
        return f"{to} = {s};", lambda v: v.update({to: v[s]})

    def append(self, _):
        to, s = self.r.choice(["xs", "ys"]), self.text()
        return f"if {to}.len() > 9 {{ {to} = []; }} {to} += {s};", lambda v: v.update({to: ([] if len(v[to]) > 9 else v[to]) + [v[s]]})

    def array_copy(self, _):
        return self.r.choice([("xs = ys;", lambda v: v.update(xs=v["ys"])), ("ys = xs;", lambda v: v.update(ys=v["xs"]))])

    def literal(self, _):
        to, s, t = self.r.choice(["xs", "ys"]), self.text(), self.text()
        return f"{to} = [{s}, {t}, {s}];", lambda v: v.update({to: [v[s], v[t], v[s]]})

    def set_element(self, _):
        to, k, s = self.r.choice(["xs", "ys"]), self.r.randrange(7), self.text()
        return f"if {to}.len() > {k} {{ {to}[{k}] = {s}; }}", lambda v: v.update({to: [v[s] if i == k else x for i, x in enumerate(v[to])]})

    def get(self, array, to, k):
        return f"if let Some(t) = {array}[{k}] {{ {to} = t; }}", lambda v: v.update({to: v[array][k]} if k < len(v[array]) else {})

    def get_element(self, _):
        return self.get(self.r.choice(["xs", "ys"]), self.r.choice(["s0", "s1", "s2"]), self.r.randrange(7))

    def read_table(self, _):
        return self.get("table", self.r.choice(["s0", "s1", "s2"]), self.r.randrange(4))

    def get_row(self, _):
        return self.get("zz", self.r.choice(["xs", "ys"]), self.r.randrange(7))

    def add_row(self, _):
        row = self.r.choice(["xs", "ys"])
        return f"if zz.len() > 6 {{ zz = []; }} zz = zz + [{row}];", lambda v: v.update(zz=([] if len(v["zz"]) > 6 else v["zz"]) + [v[row]])

    def add_item(self, numbers):
        s, i = self.text(), self.r.choice(numbers)
        code = f'if p.items.len() > 8 {{ p = Page {{ items: [], title: "" }}; }} p = Page {{ items: p.items + Item {{ name: {s}, n: {i} }}, title: {s} }};'
        return code, lambda v: v.update(items=([] if len(v["items"]) > 8 else v["items"]) + [(v[s], v[i])], title=v[s])

    def set_title(self, _):
        s = self.text()
        return f"p.title = {s};", lambda v: v.update(title=v[s])

    def get_title(self, _):
        return "s0 = p.title;", lambda v: v.update(s0=v["title"])

    def set_option(self, _):
        s = self.text()
        return f"o = Some({s});", lambda v: v.update(o=v[s])

    def get_option(self, _):
        return "if let Some(t) = o { s1 = t; }", lambda v: v.update(s1=v["s1"] if v["o"] is None else v["o"])

    def push(self, _):
        s = self.text()
        return f"b.push_str({s});", lambda v: v.update(b=v["b"] + v[s])

    def call_mix(self, _):
        to, s, t, k = self.r.choice(["s0", "s1", "s2"]), self.text(), self.text(), self.r.randrange(7)
        return f"{to} = mix({s}, {t}, {k});", lambda v: v.update({to: mix(v[s], v[t], k)})

    def recurse(self, _):
        to, s, k = self.r.choice(["xs", "ys"]), self.text(), self.r.randrange(4)
        return self.r.choice([
            (f"s2 = nest(num({k}), {k * 5});", lambda v: v.update(s2="".join(map(str, range(k * 5, 0, -1))) + str(k))),
            (f"{to} = count([], {s}, {k});", lambda v: v.update({to: [x for n in range(k, 0, -1) for x in (v[s], str(n))]})),
            (f"{to} = tree(b, {s}, {k});", lambda v: v.update({to: tree(v, v[s], k)})),
        ])

    def reverse(self, _):
        to, array = self.r.choice(["xs", "ys"]), self.r.choice(["xs", "ys", "table"])
        return f"{to} = rev({array});", lambda v: v.update({to: v[array][::-1]})

    def call_fill(self, _):
        s, k = self.text(), self.r.randrange(7)
        return f"fill(b, {s}, {k});", lambda v: v.update(b=v["b"] + "".join(v[s] + str(j) for j in range(k)))

    def leave(self, numbers):
        i, k = self.r.choice(numbers), self.r.randrange(4)
        word, error = self.r.choice([("break", Break), ("continue", Continue)])

        def run(v):
            if v[i] % 4 == k:
                raise error
        return f"if {i} % 4 == {k} {{ {word}; }}", run

    def loop_body(self, numbers):
        self.depth += 1
        code, run = self.block(numbers, self.r.randrange(1, 6))
        self.depth -= 1

        def go_on(v):
            try:
                run(v)
            except Continue:
                pass
            except Break:
                return False
            return True
        return code, go_on

    def for_loop(self, numbers):
        array, s = self.r.choice(["xs", "ys", "table"]), self.new_name("t")
        self.loop_texts.append(s)
        code, go_on = self.loop_body(numbers)
        self.loop_texts.remove(s)
        return f"for {s} in {array} {{ {code} }}", lambda v: all(v.update({s: x}) or go_on(v) for x in list(v[array]))

    def while_loop(self, numbers):
        rounds, i = self.r.randrange(1, 7) if self.depth else self.r.randrange(5, 25), self.new_name("i")
        code, go_on = self.loop_body(numbers + [i])
        return f"let mut {i} = 0; while {i} < {rounds} {{ {i} += 1; {code} }}", lambda v: all(v.update({i: n}) or go_on(v) for n in range(1, rounds + 1))


def check(seed, folder):
    program = Program(seed)
    if len(program.output) > MAX_OUTPUT:
        return None
    path = os.path.join(folder, f"random{seed}")
    with open(path + ".ty", "w") as f:
        f.write(program.source)
    built = subprocess.run([os.environ["TY_BIN"], "build", path + ".ty", path], capture_output=True, text=True)
    exe = next((e for e in (path, path + ".exe") if os.path.exists(e)), None)
    if built.returncode or not exe:
        return f"not built: {(built.stdout + built.stderr)[-500:]}"
    try:
        ran = subprocess.run([exe], capture_output=True, timeout=30)
    except subprocess.TimeoutExpired:
        return "no end after 30 s"
    finally:
        os.remove(exe)
    if ran.returncode:
        return f"exit code {ran.returncode}: {ran.stderr.decode(errors='replace')[-300:]}"
    return None if ran.stdout.decode(errors="replace") == program.output else "wrong output"


def main():
    first, end = int(sys.argv[1]), int(sys.argv[2])
    os.environ["TY_BIN"] = os.path.abspath(os.environ["TY_BIN"])
    with tempfile.TemporaryDirectory() as folder, ThreadPoolExecutor(max_workers=min(6, os.cpu_count())) as pool:
        bad = [(seed, error) for seed, error in zip(range(first, end), pool.map(check, range(first, end), [folder] * (end - first))) if error]
    for seed, error in bad:
        print(f"FAILED seed {seed}: {error}")
    print(f"{end - first} random programs, {len(bad)} failed")
    sys.exit(bool(bad))


if __name__ == "__main__":
    main()
