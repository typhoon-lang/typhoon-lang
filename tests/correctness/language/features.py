"""Programs for generics, interfaces, closures, tuples, patterns, constants and select. Same form as cases.py."""
from cases import TRAP, c

ORD = """
interface Ord { fn cmp(&self, other: &Self) -> Int32 }
impl Ord for Int32 { fn cmp(&self, other: &Int32) -> Int32 { if self < other { return 0 - 1; } if self > other { return 1; } return 0; } }
impl Ord for Two { fn cmp(&self, other: &Two) -> Int32 { return self.x.cmp(other.x); } }
fn largest<T: Ord>(a: T, b: T) -> T { if a.cmp(b) >= 0 { return a; } return b; }
"""
SHOW = """
use std::buf::Buf;
interface Show { fn show(&self) -> Str }
struct Dog { name: Str }
struct Cat { }
impl Show for Dog { fn show(&self) -> Str { return "dog " + self.name; } }
impl Show for Cat { fn show(&self) -> Str { return "cat"; } }
impl Show for Int32 { fn show(&self) -> Str { let b = Buf {}; b.push_int(self as Int64); return b.toStr(); } }
fn all(xs: [Show]) -> Str { let mut out = ""; for x in xs { out = out + x.show() + ";"; } return out; }
"""
LISTS = """
fn map<T, U>(xs: [T], f: (T) -> U) -> [U] { let mut out: [U] = []; for x in xs { out += f(x); } return out; }
fn filter<T>(xs: [T], f: (T) -> Bool) -> [T] { let mut out: [T] = []; for x in xs { if f(x) { out += x; } } return out; }
fn fold<T, A>(xs: [T], start: A, f: (A, T) -> A) -> A { let mut a = start; for x in xs { a = f(a, x); } return a; }
"""
SHAPE = """
enum Shape { Circle { r: Int32 }, Box { w: Int32, h: Int32 }, Line(Int32, Int32), Dot }
fn area(s: Shape) -> Int32 {
  match s { Shape::Circle { r } => { return 3 * r * r; } Shape::Box { w, h: tall } => { return w * tall; } Shape::Line(a, b) => { return b - a; } Dot => { return 0; } }
}
"""

GENERICS = {
    "generic function": c("return id(3) + id(4) - 7;", 0, "fn id<T>(x: T) -> T { return x; }"),
    "generic function for two types": c('if id("a") == "a" && id(true) { return id(0); } return 1;', 0, "fn id<T>(x: T) -> T { return x; }"),
    "generic struct": c('let p = Pair { a: 1, b: "x" }; if p.b == "x" { return p.a - 1; } return 2;', 0, "struct Pair<A, B> { a: A, b: B }"),
    "generic struct in itself": c("let p = Pair { a: Pair { a: 1, b: 2 }, b: 3 }; return p.a.b + p.b - 5;", 0, "struct Pair<A, B> { a: A, b: B }"),
    "generic struct as a type": c("return first(Pair { a: 0, b: true });", 0, "struct Pair<A, B> { a: A, b: B } fn first(p: Pair<Int32, Bool>) -> Int32 { return p.a; }"),
    "generic struct, wrong type": c('let p: Pair<Int32, Bool> = Pair { a: 0, b: "x" }; return p.a;', "reject", "struct Pair<A, B> { a: A, b: B }"),
    "generic struct, too few types": c("return 0;", "reject", "struct Pair<A, B> { a: A, b: B } fn f(p: Pair<Int32>) { }"),
    "generic enum": c("let l = Cons(Cell { head: 1, tail: [Cons(Cell { head: 2, tail: [Nil] })] }); return sum(l) - 3;", 0,
        "struct Cell<T> { head: T, tail: [List<T>] } enum List<T> { Cons(Cell<T>), Nil } fn sum(l: List<Int32>) -> Int32 { match l { Cons(c) => { let mut t = c.head; for x in c.tail { t += sum(x); } return t; } Nil => { return 0; } } }"),
    "generic method": c("return Holder { it: 5 }.get() - 5;", 0, "struct Holder<T> { it: T } extend Holder<T> { fn get(&self) -> T { return self.it; } }"),
    "method on any array": c("let xs = [4, 5, 6]; return xs.last_or(0) + [1].last_or(0) - 7;", 0, "extend [T] { fn last_or(&self, other: T) -> T { match self[self.len() - 1] { Some(x) => { return x; } None => { return other; } } } }"),
    "method on arrays with a bound": c("return [3, 9, 4].most(0) - 9;", 0, ORD + "extend [T] where T: Ord { fn most(&self, start: T) -> T { let mut m = start; for x in self { m = largest(m, x); } return m; } }"),
    "method on arrays, bound missing": c('return [true].most(false) as Int32;', "reject", ORD + "extend [T] where T: Ord { fn most(&self, start: T) -> T { return start; } }"),
    "generic calls generic": c("return twice(2) - 2;", 0, "fn id<T>(x: T) -> T { return x; } fn twice<T>(x: T) -> T { return id(id(x)); }"),
    "generic recursion": c("return count([1, 2, 3], 0) - 3;", 0, "fn count<T>(xs: [T], n: Int32) -> Int32 { if n == xs.len() { return n; } return count(xs, n + 1); }"),
    "types without end": c("return f(1, 3);", "reject", "struct W<T> { x: T } fn f<T>(x: T, n: Int32) -> Int32 { if n == 0 { return 0; } return f(W { x: x }, n - 1); }"),
    "generic body, wrong for the type": c("return add(true, false) as Int32;", "reject", "fn add<T>(a: T, b: T) -> T { return a + b; }"),
    "generic with an array of Option": c("match first([7]) { Some(n) => { return n - 7; } None => { return 1; } }", 0, "fn first<T>(xs: [T]) -> Option<T> { return xs[0]; }"),
    "generic through a channel": c("let ch = chan<Pair<Int32, Str>>(); ch.send(Pair { a: 4, b: \"x\" }); match ch.recv() { Some(p) => { return p.a - 4; } None => { return 1; } }", 0, "struct Pair<A, B> { a: A, b: B }"),
}

INTERFACES = {
    "bound": c("return largest(3, 5) - 5;", 0, ORD),
    "bound on a struct": c("return largest(Two { x: 1, y: 9 }, Two { x: 2, y: 0 }).y;", 0, ORD),
    "bound missing": c("return largest(true, false) as Int32;", "reject", ORD),
    "two bounds": c("return show_most(2, 1).length() as Int32 - 1;", 0, ORD + SHOW + "fn show_most<T: Ord + Show>(a: T, b: T) -> Str { return largest(a, b).show(); }"),
    "where": c("return f(4) - 4;", 0, ORD + "fn f<T>(x: T) -> T where T: Ord { return largest(x, x); }"),
    "impl without a method": c("return 0;", "reject", "interface Show { fn show(&self) -> Str } struct D { a: Int32 } impl Show for D { }"),
    "impl with a wrong type": c("return 0;", "reject", "interface Show { fn show(&self) -> Str } struct D { a: Int32 } impl Show for D { fn show(&self) -> Int32 { return 1; } }"),
    "impl of what is no interface": c("return 0;", "reject", "struct D { a: Int32 } impl Two for D { }"),
    "method twice": c("return 0;", "reject", "extend Two { fn f(&self) -> Int32 { return 1; } } extend Two { fn f(&self) -> Int32 { return 2; } }"),
    "interface values": c('if all([Dog { name: "rex" }, Cat {}, 7]) == "dog rex;cat;7;" { return 0; } return 1;', 0, SHOW),
    "interface value from let": c('let s: Show = Cat {}; if s.show() == "cat" { return 0; } return 1;', 0, SHOW),
    "interface value of another type": c("let s: Show = true; return 0;", "reject", SHOW),
    "interface value from a function": c('if make(true).show() + make(false).show() == "dog acat" { return 0; } return 1;', 0, SHOW + 'fn make(dog: Bool) -> Show { if dog { return Dog { name: "a" }; } return Cat {}; }'),
    "interface value in a struct": c('let h = Home { pet: Dog { name: "b" } }; if h.pet.show() == "dog b" { return 0; } return 1;', 0, SHOW + "struct Home { pet: Show }"),
    "interface value to a task": c('let ch = chan<Str>(); let s: Show = Dog { name: "c" }; conc { ch.send(s.show()); } match ch.recv() { Some(t) => { if t == "dog c" { return 0; } return 1; } None => { return 2; } }', 0, SHOW),
    "interface value for a bound": c('let s: Show = Cat {}; if twice(s) == "catcat" { return 0; } return 1;', 0, SHOW + "fn twice<T: Show>(x: T) -> Str { return x.show() + x.show(); }"),
    "interface with Self as a value": c("let o: Ord = 1; return 0;", "reject", ORD),
    "no such method": c("let s: Show = Cat {}; return s.bark();", "reject", SHOW),
    "From in ?": c('match run(1) { Err(App::Io(n)) => { return n - 7; } Err(App::Text(s)) => { return 1; } Ok(n) => { return 2; } }', 0,
        "interface From<T> { fn from(value: T) -> Self } enum App { Io(Int32), Text(Str) } impl From<Int32> for App { fn from(n: Int32) -> App { return App::Io(n); } } impl From<Str> for App { fn from(s: Str) -> App { return App::Text(s); } } fn read(n: Int32) -> Result<Int32, Int32> { if n == 1 { return Err(7); } return Ok(n); } fn run(n: Int32) -> Result<Int32, App> { let v = read(n)?; return Ok(v); }"),
    "From called by name": c("match App::from(7) { App::Io(n) => { return n - 7; } }", 0, "interface From<T> { fn from(value: T) -> Self } enum App { Io(Int32) } impl From<Int32> for App { fn from(n: Int32) -> App { return App::Io(n); } }"),
    "static method of a bound": c("let d: Two = fresh(); return d.x - 3;", 0, "interface Default { fn default() -> Self } impl Default for Two { fn default() -> Two { return Two { x: 3, y: 0 }; } } fn fresh<T: Default>() -> T { return T::default(); }"),
}

CLOSURES = {
    "closure": c("let double = |x: Int32| x * 2; return double(4) - 8;"),
    "closure without a type": c("let add = |a, b| a + b; return add(1, 2) - 3;"),
    "closure with a block": c("let f = |x: Int32| -> Int32 { let y = x + 1; return y * 2; }; return f(1) - 4;"),
    "closure takes a copy": c("let mut n = 5; let f = |x: Int32| x + n; n = 100; return f(1) - 6;"),
    "closure changes a capture": c("let mut n = 5; let f = || { n = 6; }; f(); return n;", "reject"),
    "map, filter, fold": c("let n = 10; let xs = [1, 2, 3, 4] |> filter(|x| x % 2 == 0) |> map(|x| x * n); return fold(xs, 0, |a, x| a + x) - 60;", 0, LISTS),
    "map to another type": c('let xs = map([1, 2], |x| x == 2); if let Some(true) = xs[1] { return 0; } return 1;', 0, LISTS),
    "function as a value": c("return fold(map([1, 2, 3], half), 0, |a, x| a + x) - 2;", 0, LISTS + "fn half(x: Int32) -> Int32 { return x / 2; }"),
    "generic function as a value": c("return fold(map([1, 2, 3], same), 0, |a, x| a + x) - 6;", 0, LISTS + "fn same<T>(x: T) -> T { return x; }"),
    "variant as a value": c("match map([5], Some)[0] { Some(Some(n)) => { return n - 5; } _ => { return 1; } }", 0, LISTS),
    "closure from a function": c("let add = adder(3); return add(4) - 7;", 0, "fn adder(n: Int32) -> (Int32) -> Int32 { return |x| x + n; }"),
    "closure in a closure": c("let f = |a: Int32| |b: Int32| a * b; let g = f(6); return g(7) - 42;"),
    "closure holds a closure": c("let f = |x: Int32| x + 1; let g = |x: Int32| f(f(x)); return g(0) - 2;"),
    "closures in an array": c("let k = 10; let fs = [|x: Int32| x + k, |x: Int32| x * k]; let mut t = 0; for f in fs { t += f(2); } return t - 32;"),
    "closure in a struct": c("let s = S { f: |x| x - 1 }; let f = s.f; return f(1) + (s.f)(1);", 0, "struct S { f: (Int32) -> Int32 }"),
    "closure to a task": c('let ch = chan<Int32>(); let n = 4; let f = |x: Int32| x + n; conc { ch.send(f(1)); } match ch.recv() { Some(v) => { return v - 5; } None => { return 1; } }'),
    "closure captures text": c('let name = text("bo"); let greet = |hi: Str| hi + name; if greet("yo ") == "yo bo" { return 0; } return 1;'),
    "closure without a result": c("let ch = chan<Int32>(); let put = |x: Int32| { ch.send(x); }; put(3); match ch.recv() { Some(v) => { return v - 3; } None => { return 1; } }"),
    "wrong number of arguments": c("let f = |x: Int32| x; return f(1, 2);", "reject"),
    "wrong type of argument": c('let f = |x: Int32| x; return f("a");', "reject"),
    "call of a number": c("let n = 1; return n(2);", "reject"),
    "two closures of one type": c("let mut f = |x: Int32| x + 1; let a = f(1); f = |x: Int32| x * 10; return f(a) - 20;"),
    "closure gives away a Buf": c("let b = Buf {}; let f = || b.toStr(); f(); return 0;", "reject", "use std::buf::Buf;"),
    "closure owns a Buf": c('let b = Buf {}; let f = |s: Str| { b.push_str(s); return b.length(); }; f("ab"); return f("c") as Int32 - 3;', 0, "use std::buf::Buf;"),
    "Buf after a closure took it": c('let b = Buf {}; let f = || b.length(); b.push_str("x"); return 0;', "reject", "use std::buf::Buf;"),
    "nested ? in a closure": c("let f = |n: Int32| -> Option<Int32> { let v = some(n)?; return Some(v + 1); }; match f(1) { Some(n) => { return n - 2; } None => { return 1; } }"),
}

TUPLES = {
    "tuple": c('let t = (1, "a"); if t.1 == "a" { return t.0 - 1; } return 2;'),
    "tuple let": c("let (a, b) = (3, 4); return a * b - 12;"),
    "tuple from a function": c("let (q, r) = divide(17, 5); return q * 10 + r - 32;", 0, "fn divide(a: Int32, b: Int32) -> (Int32, Int32) { return (a / b, a % b); }"),
    "nested tuple": c("let ((a, b), c) = ((1, 2), 3); let t = ((4, 5), 6); return a + b + c + t.0.1 - 11;"),
    "tuple match": c('match (1, true) { (1, false) => { return 1; } (1, true) => { return 0; } (_, _) => { return 2; } }'),
    "tuple match not complete": c("match (true, true) { (true, _) => { return 1; } (_, true) => { return 0; } }", "reject"),
    "tuple match complete": c("match (false, true) { (true, _) => { return 1; } (_, true) => { return 0; } (false, false) => { return 2; } }"),
    "for with tuples": c("let mut t = 0; for (a, b) in [(1, 2), (3, 4)] { t += a * b; } return t - 14;"),
    "tuple, wrong size": c("let (a, b) = (1, 2, 3); return a;", "reject"),
    "tuple has no such field": c("let t = (1, 2); return t.2;", "reject"),
    "empty tuple in Result": c("match f(1) { Ok(u) => { return 1; } Err(n) => { if let Ok(u) = f(0) { return n - 1; } return 2; } }", 0, "fn f(n: Int32) -> Result<(), Int32> { if n == 1 { return Err(1); } return Ok(()); }"),
    "empty tuple for a type parameter": c("id(()); let p = W { x: (), n: 4 }; let xs = [(), ()]; return p.n + xs.len() - 6;", 0, "fn id<T>(x: T) -> T { return x; } struct W<T> { x: T, n: Int32 }"),
    "empty tuple": c("let ch = chan<()>(); ch.send(()); match ch.recv() { Some(u) => { return 0; } None => { return 1; } }"),
}

PATTERNS = {
    "named fields": c("return area(Shape::Box { w: 2, h: 3 }) + area(Shape::Circle { r: 1 }) + area(Shape::Line(1, 4)) + area(Shape::Dot) - 12;", 0, SHAPE),
    "named fields, one missing": c("return area(Shape::Box { w: 2 });", "reject", SHAPE),
    "same variant in two enums": c("let a = A::On; let b = B::On; match a { A::On => { } A::Off => { return 1; } } match b { B::On => { return 0; } B::Other => { return 2; } }", 0, "enum A { On, Off } enum B { On, Other }"),
    "same variant without a path": c("let a = On; return 0;", "reject", "enum A { On, Off } enum B { On, Other }"),
    "variant named like its struct": c("let s = Shape::Circle(Circle { r: 2 }); match s { Shape::Circle(c) => { return c.r - 2; } Shape::Dot => { return 1; } }", 0, "enum Shape { Circle(Circle), Dot } struct Circle { r: Int32 }"),
    "function written twice": c("return a();", "reject", "fn a() -> Int32 { return 1; } fn a() -> Int32 { return 2; }"),
    "no such variant": c("let a = A::Up; return 0;", "reject", "enum A { On, Off }"),
    "variant not handled": c("match Shape::Dot { Shape::Dot => { return 0; } Shape::Line(a, b) => { return 1; } Shape::Box { .. } => { return 2; } }", "reject", SHAPE),
    "struct pattern": c("let Two { x, y } = Two { x: 1, y: 2 }; return x + y - 3;"),
    "struct pattern with ..": c('match (P { a: 4, s: "x" }) { P { a, .. } => { return a - 4; } }'),
    "struct pattern, field missing": c("let Two { x } = Two { x: 1, y: 2 }; return x;", "reject"),
    "struct pattern with a value": c("match (Two { x: 1, y: 2 }) { Two { x: 2, .. } => { return 1; } Two { x: 1, y } => { return y - 2; } _ => { return 3; } }"),
    "array pattern": c("match [1, 2, 3] { [] => { return 1; } [a] => { return 2; } [first, ..rest] => { return first + rest.len() - 3; } }"),
    "array pattern of a length": c("match [1, 2] { [a, b] => { return a + b - 3; } _ => { return 1; } }"),
    "array pattern at the end": c("match [1, 2, 3, 4] { [a, ..mid, b] => { return a + b + mid.len() - 7; } _ => { return 1; } }"),
    "array pattern not complete": c("match [1] { [a] => { return 0; } [a, b, ..rest] => { return 1; } }", "reject"),
    "rest is its own array": c("let xs = [1, 2, 3]; match xs { [_, ..rest] => { let mut r = rest; r[0] = 9; if let Some(2) = xs[1] { return 0; } return 1; } [] => { return 2; } }"),
    "array of text": c('match ["get", "a"] { ["get", key] => { if key == "a" { return 0; } return 1; } _ => { return 2; } }'),
    "sum by recursion": c("return sum([1, 2, 3, 4]) - 10;", 0, "fn sum(xs: [Int32]) -> Int32 { match xs { [] => { return 0; } [x, ..rest] => { return x + sum(rest); } } }"),
}

SMALL = {
    "use of several": c("return f(2) - 2;", 0, "use std::{io::{File, open}, buf::Buf} fn f(n: Int32) -> Int32 { return n; }"),
    "arm that leaves": c("let mut n = 0; while true { match n { 5 => break, 2 => { n += 2; continue; } _ => { n += 1; } } } return n - 5;"),
    "arm that returns": c("match 1 { 2 => return 3, 1 => return 0, _ => return 4 } return 5;"),
    "reference": c("let xs = [1, 2]; let p = &xs; return len(&xs) + p.len() - 4;", 0, "fn len(xs: &[Int32]) -> Int32 { return xs.len(); }"),
    "constant": c("return MAX - 10;", 0, "const MAX: Int32 = 10;"),
    "constant of constants": c("return B - 21;", 0, "const B: Int32 = A * 2 + 1; const A: Int32 = 10;"),
    "constant in a pattern": c("match 7 { LUCKY => { return 0; } _ => { return 1; } }", 0, "const LUCKY: Int32 = 7;"),
    "constant text": c('if text(NAME) == "bo" { return 0; } return 1;', 0, 'const NAME: Str = "bo";'),
    "constant array": c("let mut xs = XS; xs[0] = 5; if let Some(1) = XS[0] { return 0; } return 1;", 0, "const XS: [Int32] = [1, 2];"),
    "constant that calls": c("return 0;", "reject", "fn f() -> Int32 { return 1; } const A: Int32 = f();"),
    "constant of itself": c("return A;", "reject", "const A: Int32 = B; const B: Int32 = A;"),
    "constant of a wrong type": c("return 0;", "reject", "const A: Int32 = \"x\";"),
    "change a constant": c("A = 2; return 0;", "reject", "const A: Int32 = 1;"),
    "newtype": c("let id = UserId(42); return id.0 - 42;", 0, "newtype UserId = Int32"),
    "newtypes do not mix": c("return f(B(1));", "reject", "newtype A = Int32 newtype B = Int32 fn f(a: A) -> Int32 { return a.0; }"),
    "newtype is not its value": c("return f(1);", "reject", "newtype A = Int32 fn f(a: A) -> Int32 { return a.0; }"),
    "newtype pattern": c("let UserId(n) = UserId(3); return n - 3;", 0, "newtype UserId = Int32"),
    "newtype method": c("return UserId(3).next().0 - 4;", 0, "newtype UserId = Int32 extend UserId { fn next(&self) -> UserId { return UserId(self.0 + 1); } }"),
    "array spread": c("let a = [1, 2]; let b = [0, ...a, 3, ...a]; let mut t = 0; for x in b { t = t * 10 + x; } return t - 12312;"),
    "array spread of one": c("let a = [1, 2]; let mut b = [...a]; b[0] = 7; if let Some(1) = a[0] { return b.len() - 2; } return 1;"),
    "array spread of another type": c('let a = [1]; let b = ["x", ...a]; return 0;', "reject"),
    "spread of arrays": c("let a = [[1], [2, 3]]; let b = [...a, [4]]; return b.len() - 3;"),
    "? on Option": c("match f(1) { Some(n) => { if let None = f(0) { return n - 2; } return 1; } None => { return 2; } }", 0, "fn g(n: Int32) -> Option<Int32> { if n == 0 { return None; } return Some(n); } fn f(n: Int32) -> Option<Int32> { let v = g(n)?; return Some(v + 1); }"),
    "? on an array element": c("match f([4]) { Some(n) => { return n - 4; } None => { return 1; } }", 0, "fn f(xs: [Int32]) -> Option<Int32> { let v = xs[0]?; return Some(v); }"),
    "? on Option in a Result": c("return 0;", "reject", "fn f(o: Option<Int32>) -> Result<Int32, Str> { let v = o?; return Ok(v); }"),
    "? in main": c("let v = some(1)?; return v;", "reject"),
    "name again by a merge": c("let p = Two { x: 1, y: 2 }; let p = { ...p, x: 5 }; return p.x + p.y - 7;"),
    "name again without a merge": c("let p = 1; let p = 2; return p;", "reject"),
}

CHANNELS = {
    "join": c('let (a, b) = join { half(8), text("x") }; if b == "x" { return a - 4; } return 1;', 0, "fn half(n: Int32) -> Int32 { return n / 2; }"),
    "join runs at the same time": c("let a = chan<Int32>(0); let b = chan<Int32>(0); let (x, y, z) = join { give(a, 1, b), give(b, 2, a), 3 }; return x * 100 + y * 10 + z - 213;", 0, "fn give(to: chan<Int32>, n: Int32, from: chan<Int32>) -> Int32 { conc { to.send(n); } if let Some(m) = from.recv() { return m; } return 9; }"),
    "join in a join": c("let ((a, b), c) = join { join { 1, 2 }, 3 }; return a + b + c - 6;"),
    "join gives an owned value": c('let (a, n) = join { made(), 1 }; a.push_str("b"); return a.length() as Int32 - 2;', 0, 'use std::buf::Buf; fn made() -> Buf { let b = Buf {}; b.push_str("a"); return b; }'),
    "join of one": c("let a = join { 1 }; return a;", "reject"),
    "join as a name": c("let join = 3; return join - 3;"),
    "select": c("let a = chan<Int32>(); let b = chan<Str>(); b.send(\"x\"); select { recv(a) |> |v| { return 1; }, recv(b) |> |v| { match v { Some(s) => { if s == \"x\" { return 0; } return 2; } None => { return 3; } } } }"),
    "select default": c("let a = chan<Int32>(); select { recv(a) |> |v| { return 1; }, default => { return 0; } }"),
    "select waits": c("let a = chan<Int32>(); let b = chan<Int32>(); conc { b.send(5); } select { recv(a) |> |v| { return 1; }, recv(b) |> |v| { if let Some(5) = v { return 0; } return 2; } }"),
    "select on a closed channel": c("let a = chan<Int32>(); a.close(); select { recv(a) |> |v| { if let None = v { return 0; } return 1; } }"),
    "select as a value": c("let a = chan<Int32>(); a.send(4); let n = select { recv(a) |> |v| { match v { Some(n) => n, None => 0 } }, default => 9 }; return n - 4;"),
    "select in a loop": c("let a = chan<Int32>(0); let b = chan<Int32>(0); conc { for x in [1, 2, 3] { a.send(x); } a.close(); } conc { for x in [10, 20] { b.send(x); } b.close(); } let mut t = 0; let mut left = 5; while left > 0 { select { recv(a) |> |v| { if let Some(n) = v { t += n; left = left - 1; } }, recv(b) |> |v| { if let Some(n) = v { t += n; left = left - 1; } } } } return t - 36;"),
    "select on a number": c("select { recv(1) |> |v| { return 1; } }", "reject"),
    "select nobody sends": c("let a = chan<Int32>(); select { recv(a) |> |v| { return 1; } }", 2),
    "capacity": c("let ch = chan<Int32>(2); if let None = ch.try_send(1) { return 1; } if let None = ch.try_send(2) { return 2; } if let None = ch.try_send(3) { return 0; } return 3;"),
    "thousands without a capacity": c("let ch = chan<Int32>(); for i in 0..4096 { ch.send(i); } if let Some(x) = ch.try_send(1) { return 1; } for i in 0..4096 { let Some(n) = ch.recv() else { return 2; }; if n != i { return 3; } } return 0;"),
    "a million": c("let ch = chan<Int32>(1000000); for i in 0..1000000 { ch.send(i); } if let Some(x) = ch.try_send(1) { return 1; } for i in 0..1000000 { let Some(n) = ch.recv() else { return 2; }; if n != i { return 3; } } return 0;"),
    "grows from the middle": c("let ch = chan<Int32>(1000); let mut put = 0; let mut got = 0; while put < 2400 { for i in 0..9 { ch.send(put); put += 1; } for i in 0..6 { let Some(n) = ch.recv() else { return 1; }; if n != got { return 2; } got += 1; } } ch.close(); while true { let Some(n) = ch.recv() else { break; }; if n != got { return 3; } got += 1; } return got - put;"),
    "full at a capacity that is not a power of 2": c("let ch = chan<Int32>(37); conc { for i in 0..1000 { ch.send(i); } ch.close(); } let mut got = 0; while true { let Some(n) = ch.recv() else { break; }; if n != got { return 1; } got += 1; } return got - 1000;"),
    "bursts with a few left between them": c("let ch = chan<Int32>(100000); let mut put = 0; let mut got = 0; for r in 0..8 { while put - got < 5000 + r * 777 { ch.send(put); put += 1; } while put - got > 3 + r * 11 { let Some(n) = ch.recv() else { return 1; }; if n != got { return 2; } got += 1; } } ch.close(); while true { let Some(n) = ch.recv() else { break; }; if n != got { return 3; } got += 1; } return got - put;"),
    "no capacity": c("let ch = chan<Int32>(0); if let Some(x) = ch.try_send(1) { return 1; } conc { ch.send(7); } match ch.recv() { Some(n) => { return n - 7; } None => { return 2; } }"),
    "capacity of text": c('let ch = chan<Int32>("2"); return 0;', "reject"),
    "negative capacity": c("let n = 0 - 1; let ch = chan<Int32>(n); return 0;", TRAP),
    "tuples through select": c('let a = chan<(Int32, Str)>(); a.send((3, "x")); select { recv(a) |> |v| { if let Some((n, s)) = v { return n - 3; } return 1; } }'),
}

STD = {
    "std Ord": c('if top([3, 9, 4], 0) == 9 && top(["b", "abc", "bb"], "") == "bb" && top([-5 as Int64], -7 as Int64) == -5 { return 0; } return 1;', 0, "use std::ord::Ord; fn top<T: Ord>(xs: [T], start: T) -> T { let mut m = start; for x in xs { if x.cmp(m) > 0 { m = x; } } return m; }"),
    "std Ord of text": c('return "a".cmp("b") * 100 + "ab".cmp("a") * 10 + "a".cmp("a") + 90;', 0, "use std::ord::Ord;"),
    "std Display": c('let all: [Display] = [1, "two", true, P { a: 3, s: "x" }]; let mut out = ""; for x in all { out = out + x.show() + " "; } if out == "1 two true P3 " { return 0; } return 1;', 0, 'use std::display::Display; impl Display for P { fn show(&self) -> Str { return "P{self.a}"; } }'),
    "std From": c('match run() { Err(Bad(s)) => { if s == "code 2" { return 0; } return 1; } Ok(n) => { return 2; } }', 0, 'use std::from::From; enum E { Bad(Str) } impl From<Int32> for E { fn from(n: Int32) -> E { return Bad("code {n}"); } } fn no() -> Result<Int32, Int32> { return Err(2); } fn run() -> Result<Int32, E> { return Ok(no()?); }'),
}

HARD = {
    "interface value that was replaced": c('let mut s: Show = Cat {}; let a = s.show(); s = Dog { name: "z" }; if a + s.show() == "catdog z" { return 0; } return 1;', 0, SHOW),
    "array of interface values that grows": c('let mut xs: [Show] = []; xs += Cat {}; xs = xs + 3; if all(xs) == "cat;3;" { return 0; } return 1;', 0, SHOW),
    "interface value in a generic struct": c('let w: W<Show> = W { it: Cat {} }; if w.it.show() == "cat" { return 0; } return 1;', 0, SHOW + "struct W<T> { it: T }"),
    "interface value in an Option": c('let o: Option<Show> = Some(Cat {}); if let Some(s) = o { if s.show() == "cat" { return 0; } } return 1;', 0, SHOW),
    "interface value that holds others": c('let s: Show = Many { all: [Cat {}, Many { all: [Dog { name: "q" }] }] }; if s.show() == "cat;dog q;;" { return 0; } return 1;', 0, SHOW + "struct Many { all: [Show] } impl Show for Many { fn show(&self) -> Str { return all(self.all); } }"),
    "interface value from match": c('let s: Show = match 1 { 1 => Cat {}, _ => Dog { name: "k" } }; if s.show() == "cat" { return 0; } return 1;', 0, SHOW),
    "interface value from ?": c('match f() { Err(e) => { if e.show() == "dog no" { return 0; } return 1; } Ok(n) => { return 2; } }', 0, SHOW + 'fn g() -> Result<Int32, Dog> { return Err(Dog { name: "no" }); } fn f() -> Result<Int32, Show> { let n = g()?; return Ok(n); }'),
    "interface value from a closure": c('let make = |n: Int32| -> Show { if n == 0 { return Cat {}; } return n; }; if make(0).show() + make(4).show() == "cat4" { return 0; } return 1;', 0, SHOW),
    "interface with an owned value": c('let b = Buf {}; let s: Sink = Log { buf: b }; s.put("ab"); s.put("c"); return s.size() as Int32 - 3;', 0, 'use std::buf::Buf; interface Sink { fn put(&self, s: Str) fn size(&self) -> Int64 } struct Log { buf: Buf } impl Sink for Log { fn put(&self, s: Str) { self.buf.push_str(s); } fn size(&self) -> Int64 { return self.buf.length(); } }'),
    "interface with an owned value, used after": c('let b = Buf {}; let s: Sink = Log { buf: b }; b.push_str("x"); return 0;', "reject", 'use std::buf::Buf; interface Sink { fn put(&self, s: Str) } struct Log { buf: Buf } impl Sink for Log { fn put(&self, s: Str) { self.buf.push_str(s); } }'),
    "generic interface as a bound": c("return total(Ones { n: 4 }) - 4;", 0, "interface Seq<T> { fn at(&self, i: Int32) -> Option<T> } struct Ones { n: Int32 } impl Seq<Int32> for Ones { fn at(&self, i: Int32) -> Option<Int32> { if i < self.n { return Some(1); } return None; } } fn total<S: Seq<Int32>>(s: S) -> Int32 { let mut t = 0; let mut i = 0; while true { match s.at(i) { Some(n) => { t += n; } None => { return t; } } i += 1; } return t; }"),
    "impl for a generic struct": c("return sized(W { it: true }) - 1;", 0, "interface Size { fn size(&self) -> Int32 } struct W<T> { it: T } impl Size for W<T> { fn size(&self) -> Int32 { return 1; } } fn sized<T: Size>(x: T) -> Int32 { return x.size(); }"),
    "impl for arrays": c("return sized([1, 2]) - 2;", 0, "interface Size { fn size(&self) -> Int32 } impl Size for [T] { fn size(&self) -> Int32 { return self.len(); } } fn sized<T: Size>(x: T) -> Int32 { return x.size(); }"),
    "sort with a closure": c("let xs = sort([3, 1, 2], |a, b| a - b); return xs[0]? * 0;", "reject", "fn sort<T>(xs: [T], by: (T, T) -> Int32) -> [T] { return xs; }"),
    "insertion sort": c("let xs = sort([3, 1, 2], |a, b| b - a); let mut t = 0; for x in xs { t = t * 10 + x; } return t - 321;", 0, "fn insert<T>(xs: [T], x: T, by: (T, T) -> Int32) -> [T] { match xs { [] => { return [x]; } [y, ..rest] => { if by(x, y) <= 0 { return [x, ...xs]; } return [y, ...insert(rest, x, by)]; } } } fn sort<T>(xs: [T], by: (T, T) -> Int32) -> [T] { let mut out: [T] = []; for x in xs { out = insert(out, x, by); } return out; }"),
    "recursive closure type": c("let a = Node { f: |n| n + 1, next: [] }; let b = Node { f: |n| n * 2, next: [a] }; return run(b, 5) - 11;", 0, "struct Node { f: (Int32) -> Int32, next: [Node] } fn run(n: Node, x: Int32) -> Int32 { let mut y = (n.f)(x); for m in n.next { y = run(m, y); } return y; }"),
    "function that takes a function that takes a function": c("return twice(|f| f(f(3)), |x| x + 1) - 5;", 0, "fn twice(g: ((Int32) -> Int32) -> Int32, f: (Int32) -> Int32) -> Int32 { return g(f); }"),
    "closure in a loop": c("let mut fs: [() -> Int32] = []; for i in [1, 2, 3] { fs += || i; } let mut t = 0; for f in fs { t = t * 10 + f(); } return t - 123;"),
    "closure that returns from itself only": c("let f = |x: Int32| -> Int32 { if x > 1 { return 7; } return 8; }; return f(1) + f(2) - 15;"),
    "many closure calls stay small": c("let mut t: Int64 = 0; let mut i: Int64 = 0; while i < 300000 { let f = |x: Int64| x + i; t += f(1); i += 1; } if t == 45000150000 { return 0; } return 1;"),
    "generic method with its own parameter": c("return Box { it: 3 }.with(|x| x * 2).it - 6;", 0, "struct Box<T> { it: T } extend Box<T> { fn with<U>(&self, f: (T) -> U) -> Box<U> { return Box { it: f(self.it) }; } }"),
    "generic enum with methods": c("return Full(4).or(1) + make().or(2) - 6;", 0, "enum Maybe<T> { Full(T), Empty } extend Maybe<T> { fn or(&self, other: T) -> T { match self { Full(x) => { return x; } Empty => { return other; } } } } fn make() -> Maybe<Int32> { return Empty; }"),
    "generic enum with named fields": c("match At { x: 3, y: true } { At { x, y } => { if y { return x - 3; } return 1; } }", 0, "enum E<A, B> { At { x: A, y: B } }"),
    "same variant names and a generic": c("match Tree::Leaf(5) { Tree::Leaf(n) => { return n - 5; } Tree::Two(a, b) => { return 1; } }", 0, "enum Tree<T> { Leaf(T), Two([Tree<T>], [Tree<T>]) } enum Other { Leaf }"),
    "tuple of arrays changes alone": c("let t = ([1, 2], 3); let mut xs = t.0; xs[0] = 9; let (ys, n) = t; if let Some(1) = ys[0] { return n - 3; } return 1;"),
    "pattern part of a nested array": c("let xs = [[1, 2], [3]]; match xs { [[a, ..], ..rest] => { let mut r = rest; r += [4]; return a + xs.len() - 3; } _ => { return 1; } }"),
    "array of a pattern changes alone": c("let xs = [[1, 2], [3]]; match xs { [first, ..rest] => { let mut f = first; f[0] = 8; for r in rest { let mut q = r; q[0] = 9; } match xs { [[1, 2], [3]] => { return 0; } _ => { return 1; } } } [] => { return 2; } }"),
    "constant with a struct": c('if ORIGIN.x == 0 && ORIGIN.y == 7 { return 0; } return 1;', 0, "const ORIGIN: Two = Two { x: 0, y: SEVEN }; const SEVEN: Int32 = 7;"),
    "constant narrower": c("let b: Int64 = WIDE; if b == 5 { return 0; } return 1;", 0, "const WIDE: Int64 = 5;"),
    "newtype of an array": c("let n = Names([\"a\", \"b\"]); return n.0.len() - 2;", 0, "newtype Names = [Str]"),
    "newtype through a channel": c("let ch = chan<Id>(); ch.send(Id(3)); match ch.recv() { Some(Id(n)) => { return n - 3; } None => { return 1; } }", 0, "newtype Id = Int32"),
    "interface value through a channel": c('let ch = chan<Show>(); conc { ch.send(Dog { name: "w" }); ch.send(Cat {}); ch.close(); } let mut out = ""; while true { match ch.recv() { Some(s) => { out = out + s.show(); } None => { break; } } } if out == "dog wcat" { return 0; } return 1;', 0, SHOW),
    "closure through a channel": c('let ch = chan<(Int32) -> Str>(); let t = text("ab"); conc { ch.send(|n| t + "c"); } match ch.recv() { Some(f) => { if f(1) == "abc" { return 0; } return 1; } None => { return 2; } }'),
    "select with text in rounds": c('let a = chan<Str>(1); let b = chan<Str>(1); conc { let mut i = 0; while i < 500 { a.send(text("aa") + "b"); i += 1; } a.close(); } conc { let mut i = 0; while i < 500 { b.send(text("c")); i += 1; } b.close(); } let mut n: Int64 = 0; let mut open = 2; while open > 0 { select { recv(a) |> |v| { match v { Some(s) => { n += s.length(); } None => { open = 0; } } }, recv(b) |> |v| { match v { Some(s) => { n += s.length(); } None => { open = 0; } } } } } if n > 0 { return 0; } return 1;'),
}

CASES = STD | HARD | GENERICS | INTERFACES | CLOSURES | TUPLES | PATTERNS | SMALL | CHANNELS
