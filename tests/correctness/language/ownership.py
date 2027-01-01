"""Programs that tried to break the rules on ownership and tasks, and what each must do:
name: (body of main, exit code or REJECT[, declarations[, standard input[, check of the output]]]).
In a body `@F` opens a file `f` and `@G` opens another one, `g`; `@P` is the path of a file."""
from cases import REJECT as R

PROLOGUE = """namespace main
use std::io::Stdout;
use std::io::Stdin;
use std::io::File;
use std::io::open;
use std::buf::Buf;
use std::net::Network;
use std::net::Socket;
use std::net::Listener;
use std::net::ReadSocket;
use std::net::WriteSocket;
use std::net::SocketHalves;
use std::option::Option;
use std::option::Some;
use std::option::None;
use std::result::Result;
use std::result::Ok;
use std::result::Err;
struct H { f: File, n: Int32 }
struct P2 { a: File, b: File, n: Int32 }
fn text(s: Str) -> Str { return s; }
fn eat(f: File) -> Int32 { f.close(); return 1; }
fn use1(f: File) -> File { return f; }
"""
DONE = 'let done = chan<Int32>(); '

CASES = {
    # review round 1
    'field twice':('@F let h = H { f: f, n: 1 }; let a = h.f; let b = h.f; a.close(); b.close(); return 0;',R),
    'method ends self twice':('@F let h = H { f: f, n: 1 }; h.done(); h.done(); return 0;',R,'impl H { fn done(self: H) { self.f.close(); } }'),
    'method returns self':('@F let a = H { f: f, n: 1 }; let b = a.id(); a.f.close(); b.f.close(); return 0;',R,'impl H { fn id(self: H) -> H { return self; } }'),
    'method only uses self':('@F let h = H { f: f, n: 1 }; if h.num() + h.num() != 2 { return 1; } h.f.close(); return 0;',0,'impl H { fn num(self: H) -> Int32 { return self.n; } }'),
    'array literal':('@F let fs = [f]; f.close(); for g in fs { g.close(); } return 0;',R),
    'array for twice':('@F let fs = [f]; for g in fs { g.close(); } for g in fs { g.close(); } return 0;',R),
    'array looked at twice':('@F let fs = [f]; for g in fs { g.write("a"); } for g in fs { g.close(); } return 0;',0),
    'one from an array':('@F let fs = [f]; let Some(a) = fs[0] else { return 1; }; a.close(); return 0;',R),
    'block value':('@F let a = { f }; a.close(); f.close(); return 0;',R),
    'guard':('@F match 5 { n if eat(f) == 2 => { return 1; } _ => { } } f.close(); return 0;',R),
    'while condition':('@F let mut i = 0; while eat(f) + i < 3 { i += 1; } return 0;',R),
    'argument closes receiver':('@F f.write(bye(f)); return 0;',R,'fn bye(f: File) -> Str { f.close(); return "x"; }'),
    'and':('@F if false && eat(f) == 1 { return 1; } f.close(); return 0;',R),
    'option twice':('@F let o = Some(f); if let Some(a) = o { a.close(); } if let Some(a) = o { a.close(); } return 0;',R),
    'reassign':('@F @G let mut h = f; h.close(); h = g; h.close(); return 0;',0),
    'count beside a file':('@F let mut h = H { f: f, n: 1 }; h.n = 2; h.f.close(); return h.n - 2;',0),
    'array grows':('@F let mut fs: [File] = []; fs += f; for g in fs { g.close(); } return 0;',0),
    'cast':('let s = 4096 as Int64 as Str; return 0;',R),
    'cast file':('@F let n = f as Int64; return 0;',R),
    'text in a loop':('let r = text("/www"); let ch = chan<Int64>(); let mut i = 0; while i < 3 { conc { ch.send(r.length()); } i += 1; } let mut t = 0; while t < 3 { let Some(n) = ch.recv() else { return 1; }; if n != 4 { return 2; } t += 1; } return 0;',0),
    'buf after toStr':('let b = Buf{}; b.push_str("abc"); let s = b.toStr(); b.push_str("SECRET"); return 0;',R),
    'print from 8 tasks':('let out = Stdout{}; '+DONE+'let mut t = 0; while t < 8 { conc { let mut i = 0; while i < 5000 { out.println("0123456789"); i += 1; } done.send(1); } t += 1; } while t > 0 { let Some(d) = done.recv() else { return 2; }; t = t - 1; } return 0;',0,'',b'',lambda o:o=='0123456789\n'*40000),
    # review round 2
    'stdin from 4 tasks':('let inp = Stdin{}; let done = chan<Int64>(); let mut t = 0; while t < 4 { conc { let mut n = 0 as Int64; while true { let s = inp.read_line(); if s.length() as Int32 == 0 { break; } n += s.length(); } done.send(n); } t += 1; } let mut sum = 0 as Int64; while t > 0 { let Some(d) = done.recv() else { return 2; }; sum += d; t = t - 1; } if sum == 30000 as Int64 { return 0; } return 1;',0,'',b'0123456789\n'*3000),
    'two stdins':('let a = Stdin{}; a.read_line(); let b = Stdin{}; if b.read_line() == "two" { return 0; } return 1;',0,'',b'one\ntwo\n'),
    'print without newline':('let out = Stdout{}; out.print("abc"); return 0;',0,'',b'',lambda o:o.endswith('abc')),
    'long lines':('let out = Stdout{}; '+DONE+'let mut s = "0123456789"; let mut k = 0; while k < 14 { s = "{s}{s}"; k += 1; } let line = s; let mut t = 0; while t < 4 { conc { let mut i = 0; while i < 20 { out.println(line); i += 1; } done.send(1); } t += 1; } while t > 0 { let Some(d) = done.recv() else { return 2; }; t = t - 1; } return 0;',0,'',b'',lambda o:o==('0123456789'*16384+'\n')*80),
    'fields to two tasks':('@F @G let p = P2 { a: f, b: g, n: 1 }; '+DONE+'conc { p.a.close(); done.send(1); } p.b.close(); let Some(d) = done.recv() else { return 1; }; return 0;',0),
    'field in task then used':('@F @G let p = P2 { a: f, b: g, n: 1 }; conc { p.a.close(); } p.a.close(); return 0;',R),
    'field in task, whole after':('@F @G let p = P2 { a: f, b: g, n: 1 }; conc { p.a.close(); } let q = p; return 0;',R),
    'number of a struct in a task':('@F @G let p = P2 { a: f, b: g, n: 1 }; '+DONE+'conc { done.send(p.n); } let Some(d) = done.recv() else { return 1; }; p.a.close(); p.b.close(); return d - 1;',0),
    'nested task takes a field':('@F @G let p = P2 { a: f, b: g, n: 1 }; conc { conc { p.a.close(); } } p.a.close(); return 0;',R),
    'two tasks one field':('@F @G let p = P2 { a: f, b: g, n: 1 }; conc { p.a.write("x"); } conc { p.a.write("x"); } return 0;',R),
    # review round 4
    'whole or part given away':('@F fin(H { f: f, n: 1 }); return 0;',0,'fn fin(h: H) { if h.n < 0 { h.f.close(); } else { let k = h; k.f.close(); } }'),
    'whole or part, by name':('@F let h = H { f: f, n: 1 }; fin(h); return 0;',0,'fn fin(h: H) { if h.n < 0 { h.f.close(); } else { let k = h; k.f.close(); } }'),
    'whole or part, used after':('@F let h = H { f: f, n: 1 }; fin(h); h.f.close(); return 0;',R,'fn fin(h: H) { if h.n < 0 { h.f.close(); } else { let k = h; k.f.close(); } }'),
    'struct names it and its size':('let b = Buf{}; b.push_str("abc"); let m = M { body: b, size: b.length() }; return m.size as Int32 - 3;',0,'struct M { body: Buf, size: Int64 }'),
    'merge replaces what is gone':('@F @G let h = H { f: f, n: 1 }; h.f.close(); let j = { ...h, f: g }; j.f.close(); return 0;',0),
    'merge takes the rest':('@F let h = H { f: f, n: 1 }; let j = { ...h, n: 2 }; h.f.close(); return 0;',R),
    # review round 5
    'same Buf twice, last finished':('let b = Buf{}; two(b, b); return 0;',R,'fn two(x: Buf, y: Buf) { let s = y.toStr(); x.push_str("a"); }'),
    'same Buf twice, first finished':('let b = Buf{}; two(b, b); return 0;',R,'fn two(x: Buf, y: Buf) { let s = x.toStr(); y.push_str("a"); }'),
    'same Buf twice, both used':('let b = Buf{}; two(b, b); return b.length() as Int32 - 2;',0,'fn two(x: Buf, y: Buf) { x.push_str("a"); y.push_str("b"); }'),
    'whole and its part':('@F let h = H { f: f, n: 1 }; two(h, h.f); return 0;',R,'fn two(h: H, f: File) { f.close(); h.f.write("x"); }'),
    'method given its own field':('@F let h = H { f: f, n: 1 }; h.two(h.f); return 0;',R,'impl H { fn two(self: H, f: File) { f.close(); self.f.write("x"); } }'),
    'pipe twice':('let b = Buf{}; b |> two(b); return 0;',R,'fn two(x: Buf, y: Buf) { let s = y.toStr(); x.push_str("a"); }'),
    'two names of one option':('let o = Some(Buf{}); if let Some(a) = o { if let Some(b) = o { two(a, b); } } return 0;',R,'fn two(x: Buf, y: Buf) { let s = y.toStr(); x.push_str("a"); }'),
    'array holds it twice':('let b = Buf{}; let a = [b, b]; return 0;',R),
    'two fields apart':('@F @G let p = P2 { a: f, b: g, n: 1 }; two(p.a, p.b); p.a.close(); return 0;',0,'fn two(x: File, y: File) { y.close(); x.write("x"); }'),
# the author's decision: conc copies `let mut` values
    'task: number':(DONE+'let mut i = 0; while i < 4 { conc { done.send(i); } i += 1; } let mut sum = 0; while i > 0 { let Some(v) = done.recv() else { return 99; }; sum += v; i = i - 1; } return sum - 6;',0),
    'task: number, changed after':(DONE+'let mut i = 1; conc { done.send(i); } i = 9; let Some(v) = done.recv() else { return 99; }; return v - 1;',0),
    'task: 64 bits and a byte':('let ch = chan<Int64>(); let mut a = 5000000000 as Int64; let mut b = 7 as Int8; conc { ch.send(a + b as Int64); } a = 1 as Int64; b = 1 as Int8; let Some(v) = ch.recv() else { return 99; }; if v == 5000000007 as Int64 { return 0; } return 1;',0),
    'task: text':('let ch = chan<Str>(); let mut s = "ab"; s = "{s}c"; conc { ch.send(s); } s = "zzz"; let Some(v) = ch.recv() else { return 99; }; if v == "abc" { return 0; } return 1;',0),
    'task: array element changed after':(DONE+'let mut xs = [1, 2]; xs += 3; conc { let Some(n) = xs[0] else { return; }; done.send(n + xs.len() as Int32); } xs[0] = 9; xs += 4; let Some(v) = done.recv() else { return 99; }; return v - 4;',0),
    'task: struct field changed after':(DONE+'let mut p = Q { a: 1, b: [1, 2] }; conc { done.send(p.a + p.b.len() as Int32); } p.a = 9; p.b += 5; let Some(v) = done.recv() else { return 99; }; return v - 3;',0,'struct Q { a: Int32, b: [Int32] }'),
    'task: option':(DONE+'let mut o = Some(4); conc { if let Some(n) = o { done.send(n); } } o = None; let Some(v) = done.recv() else { return 99; }; return v - 4;',0),
    'task: channel in a mut':('let mut ch = chan<Int32>(); conc { ch.send(3); } let Some(v) = ch.recv() else { return 99; }; return v - 3;',0),
    'task: many read while main changes':(DONE+'let mut xs = [1, 1, 1, 1]; let mut t = 0; while t < 200 { conc { let mut s = 0; for x in xs { s += x; } done.send(s); } xs[0] = 1; xs = [1, 1, 1, 1]; t += 1; } let mut bad = 0; while t > 0 { let Some(v) = done.recv() else { return 99; }; if v != 4 { bad += 1; } t = t - 1; } return bad;',0),
    'task: nested tasks':(DONE+'let mut i = 1; conc { let mut j = i + 1; conc { done.send(i + j); } j = 50; } i = 50; let Some(v) = done.recv() else { return 99; }; return v - 3;',0),
    'task: assigns to outer':(DONE+'let mut i = 1; conc { i = 2; } return 0;',R),
    'task: assigns to outer element':('let mut xs = [1]; conc { xs[0] = 2; } return 0;',R),
    'task: own mut with the same name':(DONE+'let mut i = 1; conc { let mut i = 5; i += 1; done.send(i); } i = 2; let Some(v) = done.recv() else { return 99; }; return v - 6;',0),
    'task: takes a mut file':('@F let mut h = f; conc { h.close(); } h.write("x"); return 0;',R),
    'task: takes a mut file, replaced':('@F @G let mut h = f; '+DONE+'conc { h.write("x"); h.close(); done.send(1); } h = g; h.write("y"); h.close(); let Some(v) = done.recv() else { return 99; }; return v - 1;',0),
    'task: takes a mut Buf':('let ch = chan<Str>(); let mut b = Buf{}; b.push_str("ab"); conc { b.push_str("c"); ch.send(b.toStr()); } b = Buf{}; b.push_str("zz"); let Some(v) = ch.recv() else { return 99; }; if v == "abc" { return 0; } return 1;',0),
    'task: mut file in a loop':('@F let mut h = f; let mut i = 0; while i < 2 { conc { h.write("x"); } i += 1; } return 0;',R),
    'task: one field of a mut struct':('@F @G let mut p = P2 { a: f, b: g, n: 1 }; '+DONE+'conc { p.a.close(); done.send(p.n); } p.n = 5; p.b.close(); let Some(v) = done.recv() else { return 99; }; return v - 1;',0),
    # review round 6
    'task beside a finished Buf':(DONE+'let m = M { b: Buf{}, n: 5 }; let s = m.b.toStr(); conc { done.send(m.n); } let Some(v) = done.recv() else { return 1; }; return v - 5;',0,'struct M { b: Buf, n: Int32 }'),
    'task beside finished Bufs in a loop':(DONE+'let ms = [M { b: Buf{}, n: 5 }, M { b: Buf{}, n: 6 }]; for m in ms { m.b.push_str("abc"); let s = m.b.toStr(); conc { done.send(m.n + s.length() as Int32); } } let Some(v) = done.recv() else { return 1; }; let Some(w) = done.recv() else { return 1; }; return v + w - 17;',0,'struct M { b: Buf, n: Int32 }'),
    'large let mut':('BIGMUT',0,'BIG'),
    'merge of what is gone':('let m = M { b: Buf{}, n: 5 }; let k = m; let j = { ...m, b: Buf{} }; return 0;',R,'struct M { b: Buf, n: Int32 }'),
    'merge of what was replaced':('let mut o = Some(M { b: Buf{}, n: 5 }); if let Some(m) = o { o = None; let j = { ...m, b: Buf{} }; } return 0;',R,'struct M { b: Buf, n: Int32 }'),
    'task reads a number of what is gone':(DONE+'let m = M { b: Buf{}, n: 5 }; let k = m; conc { done.send(m.n); } return 0;',R,'struct M { b: Buf, n: Int32 }'),
    'nested task reads a number of what is gone':(DONE+'let m = M { b: Buf{}, n: 5 }; let k = m; conc { conc { done.send(m.n); } } return 0;',R,'struct M { b: Buf, n: Int32 }'),
    'method named like a function':('let q = Q { a: 3 }; return q.size() - size(3);',0,'fn size(n: Int32) -> Int32 { return n; } struct Q { a: Int32 } impl Q { fn size(self: Q) -> Int32 { return self.a; } }'),
    'struct holds itself':('return 0;',R,'struct N { v: Int32, next: Option<N> } fn f(a: N) -> Int32 { return a.v; }'),
    'struct holds itself through another':('return 0;',R,'struct N { v: Int32, next: L } enum L { Node(N) End } fn f(a: N) -> Int32 { return a.v; }'),
    'struct holds an array of itself':('let n = N { v: 1, next: [N { v: 2, next: [] }] }; return n.next.len() as Int32 - 1;',0,'struct N { v: Int32, next: [N] }'),
    'nested literal and its size':('let b = Buf{}; b.push_str("abc"); let o = O2 { i: M { b: b, n: 1 }, n: b.length() }; return o.n as Int32 - 3;',0,'struct M { b: Buf, n: Int32 } struct O2 { i: M, n: Int64 }'),
    'option in a call and its size':('let b = Buf{}; b.push_str("abc"); return f(Some(b), b.length()) - 3;',0,'fn f(b: Option<Buf>, n: Int64) -> Int32 { return n as Int32; }'),
    'nested literal twice':('let b = Buf{}; let o = [Some(b), Some(b)]; return 0;',R),
    'nested literal, finished beside':('let b = Buf{}; let o = O3 { i: Some(b), s: b.toStr() }; return 0;',R,'struct O3 { i: Option<Buf>, s: Str }'),
    'own copy of a parameter':('let xs = [1, 2]; return f(xs) + xs.len() as Int32 - 5;',0,'fn f(xs: [Int32]) -> Int32 { let mut xs = xs; xs += 3; return xs.len() as Int32; }'),
    'own copy of a for name':('let mut t = 0; for x in [1, 2] { let mut x = x; x += 1; t += x; } return t - 5;',0),
    # review round 7
    'either variant':('@F let r: Result<File, File> = Err(f); if let Err(b) = r { match r { Ok(a) | Err(a) => { a.close(); } } b.write("x"); } return 0;',R),
    'either variant, both ended':('let r: Result<Buf, Buf> = Err(Buf{}); match r { Ok(a) | Err(a) => { let s = a.toStr(); } } if let Err(b) = r { b.push_str("x"); } return 0;',R),
    'either variant once':('let r: Result<Buf, Buf> = Err(Buf{}); match r { Ok(a) | Err(a) => { a.push_str("x"); } } match r { Ok(a) => { return 1; } Err(b) => { return b.length() as Int32 - 1; } }',0),
    'cast in a method of File':('@F return f.both();',R,'impl File { fn both(self: File) -> Int32 { let n = self as Int64; return n as Int32; } }'),
    'cast in a method of Str':('let s = "a".forge(4096 as Int64); return 0;',R,'impl Str { fn forge(self: Str, n: Int64) -> Str { return n as Str; } }'),
    'printf never reads an address':('let out = Stdout{}; out.printf("%s", 4096 as Int64, 0 as Int64, 0 as Int64, 0 as Int64); return 0;',0),
    'method of a number':('let n = 21; return n.dbl() - 42;',0,'impl Int32 { fn dbl(self) -> Int32 { return self * 2; } }'),
    'method of a number, added':('let n = 21 as Int64; if n.half() == 10 as Int64 { return 0; } return 1;',0,'extend Int64 { fn half(self) -> Int64 { return self / 2 as Int64; } }'),
    'method of a number gives text':('if (3).name() == "x" { return 0; } return 1;',0,'impl Int32 { fn name(self) -> Str { return "x"; } }'),
    'method of a Bool':('let b = true; return b.num() - 1;',0,'impl Bool { fn num(self) -> Int32 { if self { return 1; } return 0; } }'),
    'method of an option':('let o = Some(4); return o.dbl() - 8;',0,'impl Option<Int32> { fn dbl(self: Option<Int32>) -> Int32 { if let Some(k) = self { return k * 2; } return 1; } }'),
    'method of an array':('let xs = [4, 5]; return xs.sum() - 9;',0,'impl [Int32] { fn sum(self: [Int32]) -> Int32 { let mut t = 0; for k in self { t += k; } return t; } }'),
    'socket from nothing':('let s = Socket {}; s.split(); return 0;',R),
    'file from nothing':('let f = File {}; f.close(); return 0;',R),
    'merge in a struct and its size':('let m = M { b: Buf{}, n: 1 }; m.b.push_str("abc"); let o = O2 { i: { ...m, n: 2 }, n: m.b.length() }; return o.n as Int32 - 3;',0,'struct M { b: Buf, n: Int32 } struct O2 { i: M, n: Int64 }'),
    'merge in a struct twice':('let m = M { b: Buf{}, n: 1 }; let o = [{ ...m, n: 2 }, { ...m, n: 3 }]; return 0;',R,'struct M { b: Buf, n: Int32 }'),
    'leaves inside an argument':('let b = Buf{}; b.push_str({ return 0; }); return 1;',0),
    'leaves where a struct is wanted':('let p = f({ return 0; }); return 1;',0,'struct Q { a: Int32, b: Str } fn f(q: Q) -> Int32 { return q.a; }'),
    # review round 8
    'print before another task prints':('let out = Stdout{}; '+DONE+'conc { out.print("first "); done.send(1); let mut i = 0; while i < 1000000 { i += 1; } } let Some(v) = done.recv() else { return 1; }; out.println("second"); return 0;',0,'',b'',lambda o:o=='first second\n'),
    'own method of Listener':('let net = Network{}; let Ok(l) = net.listen("127.0.0.1:0") else { return 1; }; l.serve(); return 0;',0,'impl Listener { fn serve(self: Listener) { self.close(); } }'),
    'own method of Socket':('let net = Network{}; if let Ok(s) = net.dial("127.0.0.1:1") { s.bye(); } return 0;',0,'impl Socket { fn bye(self: Socket) { self.close(); } }'),
    # review round 9
    'replaced in a loop in an argument':('@F @G let mut h = f; let mut i = 0; two(h, { while i < 1 { h.close(); h = P1(); i += 1; } 1 }); return 0;',R,'fn two(f: File, n: Int32) { f.write("x"); } fn P1() -> File { let Ok(f) = open("@P", 4) else { return P1(); }; return f; }'),
    'replaced in a for in an argument':('@F @G let mut h = f; let k = P2 { a: h, b: g, n: { for i in [1] { h = P1(); } 1 } }; return 0;',R,'fn P1() -> File { let Ok(f) = open("@P", 4) else { return P1(); }; return f; }'),
    'break in what a for goes through':('return 0;',R,'fn f(n: Int32) -> Option<File> { while true { for x in { if n > 3 { break; } [n] } { } } }'),
    'array grows by its own length':('@F let mut ws: [H] = []; ws += H { f: f, n: ws.len() }; ws += H { f: mk(ws.len()), n: ws.len() }; let mut t = 0; for w in ws { t = t * 10 + w.n; w.f.close(); } return t - 1;',0,'fn mk(n: Int32) -> File { let Ok(f) = open("@P", 4) else { return mk(n); }; return f; }'),
    'array added to itself':('@F let mut fs = [f]; fs = fs + fs; return 0;',R),
    'array receiver changed by its argument':('let mut xs = [1]; return xs.at0({ xs[0] = 9; 1 }) - 1;',0,'impl [Int32] { fn at0(self: [Int32], n: Int32) -> Int32 { let Some(k) = self[0] else { return 99; }; return k; } }'),
    'array changed in its own index':('let mut xs = [1, 2, 3]; let Some(n) = xs[{ xs[2] = 8; 2 }] else { return 9; }; return n - 3;',0),
    'index by a small number':('let s = "abca"; let mut xs = [0]; let mut i = 0; while i < 98 { xs += i; i += 1; } let Some(n) = xs[s.at(0 as Int64)] else { return 9; }; return n - 96;',0),
    'index by a large number':('let xs = [4, 5, 6]; let Some(n) = xs[2 as Int64] else { return 9; }; return n - 6;',R),
    'row of numbers added':('let row = [3]; let mut rows: [[Int32]] = []; rows += [row]; rows += [[3]]; rows += row; rows += [4, 5]; return rows.len() - 4;',0),
    'array replaced in its for':('@F @G let mut fs = [f]; for x in fs { fs = [g]; x.write("a"); } return 0;',R),
    'array replaced in its for, taken':('@F @G let mut fs = [f]; for x in fs { x.close(); fs = [g]; } return 0;',R),
    'function with a capital':('@F let n = two(Peek(f), 2); f.close(); return n - 3;',0,'fn Peek(f: File) -> Int32 { f.write("x"); return 1; } fn two(a: Int32, b: Int32) -> Int32 { return a + b; }'),
    # review round 10
    'array grows while a name looks at one':('let mut ps = [Buf{}]; let Some(c) = ps[0] else { return 9; }; let mut i = 0; while i < 100 { ps += Buf{}; c.push_str("a"); i += 1; } let Some(d) = ps[0] else { return 9; }; return d.length() as Int32 - 100;',0),
    'array grows while a name looks at a struct in it':('let mut ps = [M { b: Buf{}, n: 1 }]; let Some(c) = ps[0] else { return 9; }; ps += M { b: Buf{}, n: 2 }; c.b.push_str("ab"); let Some(d) = ps[0] else { return 9; }; return d.b.length() as Int32 - c.n - 1;',0,'struct M { b: Buf, n: Int32 }'),
    'array replaced while a name looks at one':('let mut ps = [Buf{}]; let Some(c) = ps[0] else { return 9; }; ps = [Buf{}]; c.push_str("a"); return 0;',R),
    'array grown from another while a name looks':('let mut ps = [Buf{}]; let qs = [Buf{}]; let Some(c) = ps[0] else { return 9; }; ps = qs + Buf{}; c.push_str("a"); return 0;',R),
    'array grows while a name looks at all of it':('let mut ps = [Buf{}]; match ps { all => { ps += Buf{}; return all.len(); } } return 0;',R),
    'one taken after the array grew':('let mut ps = [Buf{}]; let Some(c) = ps[0] else { return 9; }; ps += Buf{}; let s = c.toStr(); return 0;',R),
    # review round 12
    'array replaced in its own index':('let mut fs = [mk()]; let Some(a) = fs[{ for x in fs { x.close(); } fs = [mk()]; 0 }] else { return 9; }; return w(a);',R,'fn mk() -> File { let Ok(f) = open("@P", 4) else { return mk(); }; return f; } fn w(f: File) -> Int32 { match f.write("x") { Ok(n) => { return 0; }, Err(e) => { return 7; } } return 8; }'),
    'array in a field replaced in its own index':('let mut h = Hs { fs: [mk()] }; match h.fs[{ for x in h.fs { x.close(); } h.fs = [mk()]; 0 }] { Some(a) => { a.write("x"); }, None => {} } return 0;',R,'struct Hs { fs: [File] } fn mk() -> File { let Ok(f) = open("@P", 4) else { return mk(); }; return f; }'),
    'older name in else':('return f(5, None) * 10 + f(5, Some(3)) - 53;',0,'fn f(n: Int32, o: Option<Int32>) -> Int32 { let Some(n) = o else { return n; }; return n; }'),
    'older name of another type in else':('return f("abc", None) * 10 + f("abc", Some(4)) - 34;',0,'fn f(n: Str, o: Option<Int32>) -> Int32 { let Some(n) = o else { return n.length() as Int32; }; return n; }'),
    'older name in else, Result':('return g(8, Err("no")) - 8;',0,'fn g(n: Int32, o: Result<Int32, Str>) -> Int32 { let Ok(n) = o else { return n; }; return n; }'),
    'loops in loops':('let mut n = 0; ' + 'while n < 1 { '*24 + 'n += 1; ' + '} '*24 + 'return n - 1;',0),
    # closing a channel
    'close, then receive the rest':('let c = chan<Int32>(); c.send(1); c.send(2); c.close(); let mut t = 0; while true { let Some(n) = c.recv() else { break; }; t += n; } return t - 3;',0),
    'close while the receiver waits':('let c = chan<Int32>(); conc { let mut i = 0; while i < 200 { c.send(1); i += 1; } c.close(); } let mut t = 0; while true { let Some(n) = c.recv() else { break; }; t += n; } return t - 200;',0),
    'send says whether it was taken':('let c = chan<Int32>(); if !c.send(1) { return 1; } c.close(); if c.send(2) { return 2; } return 0;',0),
    'close while senders wait':(DONE + 'let c = chan<Int32>(); let mut k = 0; while k < 4 { conc { let mut n = 0; while c.send(n) { n += 1; } done.send(n); } k += 1; } c.recv(); c.close(); k = 0; while k < 4 { let Some(n) = done.recv() else { return 1; }; k += 1; } return 0;',0),
    'text and Buf to a closed channel':('let c = chan<Str>(); let d = chan<Buf>(); c.close(); d.close(); let b = Buf{}; b.push_str("a"); if d.send(b) || c.send("x") { return 1; } return 0;',0),
    'Buf sent to a closed channel is gone':('let d = chan<Buf>(); d.close(); let b = Buf{}; if !d.send(b) { b.push_str("a"); } return 0;',R),
    'close twice and from tasks':(DONE + 'let c = chan<Int32>(); c.close(); c.close(); let mut k = 0; while k < 4 { conc { c.close(); done.send(1); } k += 1; } k = 0; while k < 4 { done.recv(); k += 1; } return 0;',0),
    'try on a closed channel':('let c = chan<Int32>(); c.send(5); c.close(); if let Some(x) = c.try_send(1) { return 1; } let Some(n) = c.try_recv() else { return 2; }; if let Some(m) = c.try_recv() { return 3; } return n - 5;',0),
    'send last in a function':('let c = chan<Int32>(); put(c); stop(c); let Some(n) = c.recv() else { return 1; }; if let Some(m) = c.recv() { return 2; } return n - 4;',0,'fn put(c: ref chan<Int32>) { c.send(4) } fn stop(c: ref chan<Int32>) { c.close() }'),
    'send last in an arm and a task':('let c = chan<Int32>(); let o: Option<Int32> = Some(3); match o { Some(k) => { c.send(k) } None => {} } conc { c.send(4) } let Some(a) = c.recv() else { return 1; }; let Some(b) = c.recv() else { return 2; }; return a + b - 7;',0),
    'workers until the jobs end':(DONE + 'let jobs = chan<Int32>(); let mut k = 0; while k < 4 { conc { let mut t = 0; while true { let Some(n) = jobs.recv() else { break; }; t += n; } done.send(t); } k += 1; } let mut i = 1; while i <= 1000 { jobs.send(i); i += 1; } jobs.close(); let mut t = 0; k = 0; while k < 4 { let Some(n) = done.recv() else { return 1; }; t += n; k += 1; } if t == 500500 { return 0; } return 2;',0),
    # sockets
    'the client closes':('let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47391") else { return 1; }; let Ok(c) = net.dial("127.0.0.1:47391") else { return 2; }; let Ok(s) = l.accept() else { return 3; }; conc { echo(s); } let Ok(a) = c.write("ping") else { return 4; }; let Ok(d) = c.read(100) else { return 5; }; if d.toStr() == "ping" { c.close(); return a - 4; } return 6;',0,'fn echo(s: Socket) { while true { let Ok(d) = s.read(4096) else { break; }; let Ok(n) = s.write(d.toStr()) else { break; }; } s.close(); }'),
    'the server closes':('let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47392") else { return 1; }; let Ok(c) = net.dial("127.0.0.1:47392") else { return 2; }; let Ok(s) = l.accept() else { return 3; }; let Ok(a) = s.write("bye") else { return 4; }; s.close(); let Ok(d) = c.read(100) else { return 5; }; if d.length() == 3 { if let Err(e) = c.read(100) { c.close(); return e; } } return 6;',0),
    'the server closes while the client reads':(DONE + 'let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47393") else { return 1; }; let Ok(c) = net.dial("127.0.0.1:47393") else { return 2; }; let Ok(s) = l.accept() else { return 3; }; conc { if let Err(e) = c.read(100) { done.send(e); } c.close(); } s.close(); let Some(e) = done.recv() else { return 4; }; return e;',0),
    'halves in two tasks':(DONE + 'let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47394") else { return 1; }; let Ok(c) = net.dial("127.0.0.1:47394") else { return 2; }; let Ok(s) = l.accept() else { return 3; }; let h = s.split(); let w = h.write; conc { let mut i = 0; while i < 300 { let Ok(n) = w.write("0123456789") else { break; }; i += 1; } w.close(); } let r = h.read; conc { let Ok(d) = r.read(9) else { return; }; done.send(d.length() as Int32); r.close(); } let mut t = 0; while true { let Ok(d) = c.read(7) else { break; }; if d.length() > 7 { return 4; } t += d.length() as Int32; } let Ok(a) = c.write("end") else { return 5; }; let Some(n) = done.recv() else { return 6; }; c.close(); return t + n - 3003;',0),
    'large text both ways':('let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47395") else { return 1; }; let Ok(c) = net.dial("127.0.0.1:47395") else { return 2; }; let Ok(s) = l.accept() else { return 3; }; let mut text = "0123456789"; let mut i = 0; while i < 17 { text = "{text}{text}"; i += 1; } conc { echo(s); } let h = c.split(); let w = h.write; conc { if let Ok(n) = w.write(text) { } w.close(); } let mut t = 0 as Int64; while true { let Ok(d) = h.read.read(65536) else { break; }; let first = d.toStr(); if first.at(0) as Int64 != 48 as Int64 + t % 10 { return 4; } t += first.length(); } h.read.close(); return t as Int32 - 1310720;',0,'fn echo(s: Socket) { while true { let Ok(d) = s.read(4096) else { break; }; let Ok(n) = s.write(d.toStr()) else { break; }; } s.close(); }'),
    'what was read stays':('let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47396") else { return 1; }; let Ok(c) = net.dial("127.0.0.1:47396") else { return 2; }; let Ok(s) = l.accept() else { return 3; }; let Ok(x) = c.write("one") else { return 4; }; let Ok(a) = s.read(3) else { return 5; }; let Ok(y) = c.write("two") else { return 6; }; let Ok(b) = s.read(3) else { return 7; }; a.push_str("!"); s.close(); c.close(); let one = a.toStr(); let two = b.toStr(); if one == "one!" && two == "two" { return 0; } return 8;',0),
    'read sizes that make no sense':('let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47397") else { return 1; }; let Ok(c) = net.dial("127.0.0.1:47397") else { return 2; }; let Ok(s) = l.accept() else { return 3; }; let Ok(x) = c.write("abc") else { return 4; }; let Ok(a) = s.read(0) else { return 5; }; let Ok(b) = s.read(0 - 5) else { return 6; }; let Ok(d) = s.read(1000000000000) else { return 7; }; s.close(); c.close(); return (a.length() + b.length() + d.length()) as Int32 - 3;',0),
    'nothing to write':('let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47398") else { return 1; }; let Ok(c) = net.dial("127.0.0.1:47398") else { return 2; }; let Ok(s) = l.accept() else { return 3; }; let Ok(n) = c.write("") else { return 4; }; c.close(); if let Err(e) = s.read(5) { s.close(); return n + e; } return 5;',0),
    'write half closed, read half open':('let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47399") else { return 1; }; let Ok(c) = net.dial("127.0.0.1:47399") else { return 2; }; let Ok(s) = l.accept() else { return 3; }; let h = c.split(); h.write.close(); if let Ok(d) = s.read(5) { return 4; } let Ok(n) = s.write("late") else { return 5; }; s.close(); let Ok(d) = h.read.read(10) else { return 6; }; h.read.close(); return d.length() as Int32 - 4;',0),
    'many connections':(DONE + 'let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47401") else { return 1; }; conc { while true { let Ok(s) = l.accept() else { break; }; conc { echo(s); } } } let mut k = 0; let mut q = "hello"; while k < 50 { conc { done.send(ask(q)); } q = "{q}."; k += 1; } let mut t = 0; while k > 0 { let Some(n) = done.recv() else { return 2; }; t += n; k -= 1; } return t;',0,'fn echo(s: Socket) { while true { let Ok(d) = s.read(4096) else { break; }; let Ok(n) = s.write(d.toStr()) else { break; }; } s.close(); } fn ask(q: Str) -> Int32 { let net = Network{}; let Ok(c) = net.dial("127.0.0.1:47401") else { return 1; }; let Ok(n) = c.write(q) else { return 1; }; let got = Buf{}; while got.length() < q.length() { let Ok(d) = c.read(3) else { return 1; }; got.push_str(d.toStr()); } c.close(); if got.toStr() == q { return 0; } return 1; }'),
    'read after close':('let net = Network{}; let Ok(s) = net.dial("127.0.0.1:1") else { return 0; }; s.close(); let d = s.read(1); return 0;',R),
    'read after split':('let net = Network{}; let Ok(s) = net.dial("127.0.0.1:1") else { return 0; }; let h = s.split(); let d = s.read(1); return 0;',R),
    'closed twice':('let net = Network{}; let Ok(s) = net.dial("127.0.0.1:1") else { return 0; }; s.close(); s.close(); return 0;',R),
    'half closed twice':('let net = Network{}; let Ok(s) = net.dial("127.0.0.1:1") else { return 0; }; let h = s.split(); h.read.close(); h.read.close(); return 0;',R),
    'read in two tasks':('let net = Network{}; let Ok(s) = net.dial("127.0.0.1:1") else { return 0; }; conc { s.read(1); } conc { s.read(1); } return 0;',R),
    'closed while a task reads':('let net = Network{}; let Ok(s) = net.dial("127.0.0.1:1") else { return 0; }; conc { s.read(1); } s.close(); return 0;',R),
    'write on a read half':('let net = Network{}; let Ok(s) = net.dial("127.0.0.1:1") else { return 0; }; let h = s.split(); h.read.write("x"); return 0;',R),
    'into_chan is gone':('let net = Network{}; let Ok(s) = net.dial("127.0.0.1:1") else { return 0; }; let h = s.split(); let ch = h.read.into_chan(1, 1); return 0;',R),
    'read into your own channel':('let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47402") else { return 1; }; let Ok(c) = net.dial("127.0.0.1:47402") else { return 2; }; let Ok(s) = l.accept() else { return 3; }; let h = s.split(); let r = h.read; let ch = chan<Buf>(); conc { while true { let Ok(d) = r.read(2) else { break; }; ch.send(d); } r.close(); ch.close(); } let Ok(n) = c.write("abcdef") else { return 4; }; c.close(); let mut t = 0; while true { let Some(d) = ch.recv() else { break; }; t += d.length() as Int32; } h.write.close(); return t - 6;',0),
    # the program ends when main returns
    'main returns while a task runs':('conc { let mut i = 0; while true { i += 1; if i > 9 { i = 0; } } } return 7;',7),
    'main returns while a task waits':('let c = chan<Int32>(); conc { c.recv(); } conc { while true { c.recv(); } } return 7;',7),
    'main returns while a server waits':('let net = Network{}; let Ok(l) = net.listen("127.0.0.1:47393") else { return 1; }; conc { while true { let Ok(s) = l.accept() else { break; }; s.close(); } } return 7;',7),
    'main returns while tasks print':(DONE + 'let out = Stdout{}; let mut k = 0; while k < 8 { conc { out.println("0123456789"); done.send(1); while true { out.println("0123456789"); } } k += 1; } while k > 0 { done.recv(); k -= 1; } out.print("last\\n"); return 7;',7,'',b'',lambda o: set(o.split('\n')[:-1]) == {'0123456789', 'last'} and o.endswith('\n')),
    'large struct in a task':(DONE+'let b = B { a: a, b: a, c: a, d: a }; conc { done.send(b.d.d.d.d.d.a as Int32); } let Some(d) = done.recv() else { return 1; }; return d - 7;',0,'BIG'),
}

# 4^6 numbers: 32 KB
LARGE = 'struct B0 { a: Int64, b: Int64, c: Int64, d: Int64 }\n'+''.join(f'struct B{i} {{ a: B{i-1}, b: B{i-1}, c: B{i-1}, d: B{i-1} }}\n' for i in range(1,5))+'struct B { a: B4, b: B4, c: B4, d: B4 }\n'
MAKE = 'let x0 = B0 { a: 7, b: 7, c: 7, d: 7 }; '+''.join(f'let x{i} = B{i} {{ a: x{i-1}, b: x{i-1}, c: x{i-1}, d: x{i-1} }}; ' for i in range(1,4))+'let a = B4 { a: x3, b: x3, c: x3, d: x3 }; '
CASES['large let mut'] = (MAKE + 'let mut p = B { a: a, b: a, c: a, d: a }; let mut q = B { a: a, b: a, c: a, d: a }; p.d.d.d.d.d.d = 9 as Int64; return p.d.d.d.d.d.d as Int32 + q.d.d.d.d.d.d as Int32 + q.a.a.a.a.a.a as Int32 - 23;', 0, LARGE)
CASES['large struct in a task'] = (MAKE + CASES['large struct in a task'][0], 0, LARGE)
