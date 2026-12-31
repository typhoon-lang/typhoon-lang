"""What a newcomer writes, and what the language should do about it."""

# Programs somebody coming from Go, Rust or Python would try, and what they
# should print. `main` returns 0 unless it says otherwise.
FIRST_TRIES = {
    "hello world": ('let out = Stdout{} out.println("hi")', "hi"),
    "print a number": ('let out = Stdout{} let n = 5 out.println("{n}")', "5"),
    "join text": ('let out = Stdout{} let name = "you" out.println("hi " + name)', "hi you"),
    "compare text": ('let out = Stdout{} let name = "you" if name == "you" { out.println("yes") }', "yes"),
    "use a value twice": ('let out = Stdout{} let name = "you" out.println(name) out.println(name)', "you\nyou"),
    "read an array twice": ('let xs = [1, 2]; let Some(a) = xs[0] else { return 1; }; let Some(b) = xs[1] else { return 1; }; return a + b - 3;', ""),
    "loop over an array twice": ('let xs = [1, 2]; let mut t = 0; for x in xs { t += x } for x in xs { t += x } return t - 6;', ""),
    "count with a range": ("let mut t = 0; for i in 0..4 { t += i } return t - 6;", ""),
    "use a number in one branch": ("let mut t = 0; for x in [1, 5] { if x > 3 { t = x } } return t - 5;", ""),
    "add to a 64-bit number": ("let mut n: Int64 = 1; n += 1; if n == 2 { return 0; } return 1;", ""),
    "compare a length": ('let s = "abc"; if s.length() == 3 { return 0; } return 1;', ""),
    "decimals": ("let half = 0.5; if half < 1.0 { return 0; } return 1;", ""),
    "and": ("let n = 5; if n > 1 && n < 9 { return 0; } return 1;", ""),
    "if as a value": ("let n = if true { 0 } else { 1 }; return n;", ""),
    "add to an array element": ("let mut xs = [1, 2]; xs[0] += 1; let Some(n) = xs[0] else { return 1; }; return n - 2;", ""),
    "append to an array": ("let mut xs = [1]; xs += 2; let Some(n) = xs[1] else { return 1; }; return n - 2;", ""),
    "a | b & c, as in Go, Rust and C": ("let n = 8 | 6 & 3; return n - 10;", ""),
    "last value is returned": ("return seven() - 7;", "", "fn seven() -> Int32 { 7 }"),
    "return None": ("let Some(n) = none() else { return 0; }; return 1;", "", "fn none() -> Option<Int32> { return None; }"),
    "generic function": ("return first(0, 1);", "", "fn first<T>(a: T, b: T) -> T { return a; }"),
    "own enum": ("let s = Square(4); match s { Square(n) => { return n - 4; } Dot => { return 1; } } return 1;", "", "enum Shape { Square(Int32), Dot }"),
    "call two methods": ("let p = P { a: 1 }; return p.get() + p.get() - 2;", "", "struct P { a: Int32 } impl P { fn get(self) -> Int32 { return self.a; } }"),
    "anonymous function": ("let double = |x: Int32| x * 2; return double(0);", ""),
    "start tasks and collect": ("let c = chan<Int32>(); for n in [1, 2, 3] { conc { c.send(n); } } let mut t = 0; let mut i = 0; while i < 3 { let Some(n) = c.recv() else { return 1; }; t += n; i += 1 } return t - 6;", ""),
}

# Mistakes. `^` marks the line with the mistake; the message must point there and
# contain every word listed.
MISTAKES = {
    "misspelt variable": ("let count = 1;\n^return cuont;", ["cuont"]),
    "misspelt variable, suggestion": ("let count = 1;\n^return cuont;", ["count"]),
    "misspelt function": ("^return helpr(1);", ["helpr"]),
    "misspelt field": ('let p = P { a: 1, s: "x" };\n^return p.b;', ["b", "P"]),
    "misspelt method": ('let p = P { a: 1, s: "x" };\n^return p.nothing();', ["nothing", "P"]),
    "misspelt type": ("^let n: Int23 = 1;\nreturn 0;", ["Int23"]),
    "text where a number belongs": ('^let n: Int32 = "five";\nreturn n;', ["Int32", "Str"]),
    "wrong type returned": ('^return "zero";', ["Int32", "Str"]),
    "wrong type of argument": ('^return helper("one");', ["Int32", "Str"]),
    "too few arguments": ("^return helper();", ["1", "0", "argument"]),
    "too many arguments": ("^return helper(1, 2);", ["1", "2", "argument"]),
    "missing struct field": ("^let p = P { a: 1 };\nreturn p.a;", ["s"]),
    "number as a condition": ("^if 1 { return 0; }\nreturn 1;", ["Bool", "Int32"]),
    "= instead of ==": ("let mut n = 1;\n^if n = 1 { return 0; }\nreturn 1;", ["=="]),
    "change a let": ("let n = 1;\n^n = 2;\nreturn 0;", ["n", "mut"]),
    "use after move": ('let p = P { a: 1, s: "x" };\nlet q = p;\n^let r = p;\nreturn 0;', ["p", "moved"]),
    "match leaves out a case": ("let o = Some(1);\n^match o { Some(n) => { return 0; } }\nreturn 1;", ["None"]),
    "forgotten import": ("^let input = Stdin{};\nreturn 0;", ["Stdin", "use"]),
    "variant of another type": ("let o = chan<Int32>();\n^let Ok(n) = o.recv() else { return 1; };\nreturn n;", ["Ok", "Option"]),
    "forgotten return": ("return nothing();", ["return"]),
    "number too large for its type": ("^let n: Int32 = 3000000000;\nreturn 0;", ["Int32"]),
    "number too large for any type": ("^let n = 99999999999999999999;\nreturn 0;", ["large"]),
    "break outside a loop": ("^break;\nreturn 0;", ["break", "loop"]),
    "missing bracket": ("^return helper(1;", [")"]),
    "missing brace": ("^if true { return 0;\nreturn 1;", ["}"]),
    "text without an end": ('^let s = "abc;\nreturn 0;', ["\""]),
    "calling a number": ("let n = 1;\n^return n(2);", ["n", "function"]),
}

PROLOGUE = """namespace main
use std::io::Stdout;
use std::option::Option;
use std::option::Some;
use std::option::None;
"""
MISTAKE_DECLS = """struct P { a: Int32, s: Str }
fn helper(n: Int32) -> Int32 { return n; }
"""
