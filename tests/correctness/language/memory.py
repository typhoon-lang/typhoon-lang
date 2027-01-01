"""What a loop round no longer needs is freed when the round ends, and everything else stays as it was.
GROWS: loops that would take 100 MB or more if rounds kept their memory: name: (body of main[, declarations]).
STAYS: values that live across rounds: name: (body of main[, declarations]). All must return 0."""

PROLOGUE = """namespace main
use std::io::Stdout;
use std::io::File;
use std::io::open;
use std::buf::Buf;
use std::net::Network;
use std::net::Socket;
use std::option::Option;
use std::option::Some;
use std::option::None;
use std::result::Result;
use std::result::Ok;
use std::result::Err;
struct Item { name: Str, n: Int32 }
struct Box { buf: Buf, n: Int32 }
struct Page { items: [Item], title: Str }
enum Tree { Leaf(Str), Node([Tree]) }
fn num(n: Int32) -> Str { let b = Buf {}; b.push_int(n as Int64); return b.toStr(); }
fn long(n: Int32) -> Str { let b = Buf {}; let mut i = 0; while i < 10 { b.push_str("0123456789012345678901234567890123456789012345678901234567890123456789"); i += 1; } b.push_int(n as Int64); return b.toStr(); }
fn ends(s: Str, n: Int32) -> Bool { let t = num(n); let mut i = 0 as Int64; while i < t.length() { if s.at(s.length() - t.length() + i) != t.at(i) { return false; } i += 1; } return true; }
"""

GROWS = {
    'while': ('let mut i = 0; while i < 100000 { let s = long(i); if !ends(s, i) { return 1; } i += 1; } return 0;',),
    'while true': ('let mut i = 0; while true { let s = long(i); i += 1; if i == 100000 { break; } if !ends(s, i - 1) { return 1; } } return 0;',),
    'for': ('let mut xs = [0]; while xs.len() < 100000 { xs += 1; } let mut n = 0; for x in xs { let s = long(n); n += x; if s.length() < 700 as Int64 { return 1; } } return 0;',),
    'continue': ('let mut i = 0; while i < 100000 { i += 1; let s = long(i); if i % 2 == 0 { continue; } if !ends(s, i) { return 1; } } return 0;',),
    'nested': ('let mut i = 0; while i < 300 { let mut j = 0; while j < 300 { let s = long(j); if !ends(s, j) { return 1; } j += 1; } i += 1; } return 0;',),
    'short inner loops': ('let mut i = 0; while i < 50000 { let mut j = 0; while j < 2 { let s = long(j); j += 1; } i += 1; } return 0;',),
    'in a task': ('let done = chan<Int32>(); conc { let mut i = 0; while i < 100000 { let s = long(i); i += 1; } done.send(0); } let Some(r) = done.recv() else { return 1; }; return r;',),
    'small texts': ('let mut i = 0; let mut n = 0; while i < 3000000 { if same("yes", "no") { n += 1; } i += 1; } return n;', 'fn same(a: Str, b: Str) -> Bool { return a == b; }'),
    'text replaced': ('let mut last = long(0); let mut i = 0; while i < 100000 { last = long(i); i += 1; } if ends(last, 99999) { return 0; } return 1;',),
    'array replaced': ('let mut xs = [0]; let mut i = 0; while i < 100000 { xs = [i]; let mut j = 0; while j < 100 { xs += j; j += 1; } i += 1; } return xs[0].unwrap() - 99999;', 'impl Option<Int32> { fn unwrap(self: Option<Int32>) -> Int32 { match self { Some(n) => { return n; } None => { return 0 - 1; } } } }'),
    'buffer replaced': ('let mut b = Buf {}; let mut i = 0; while i < 100000 { b = Buf {}; b.push_str(long(i)); i += 1; } if ends(b.toStr(), 99999) { return 0; } return 1;',),
    'large values': ('let mut i = 0; while i < 2000 { let b = Buf {}; let mut j = 0; while j < 100 { b.push_str(long(j)); j += 1; } if b.length() < 70000 as Int64 { return 1; } i += 1; } return 0;',),
    'large values replaced': ('let mut b = Buf {}; let mut i = 0; while i < 2000 { b = Buf {}; let mut j = 0; while j < 100 { b.push_str(long(j)); j += 1; } i += 1; } if b.length() < 70000 as Int64 { return 1; } return 0;',),
    'messages': ('let ch = chan<Str>(); conc { let mut i = 0; while i < 20000 { ch.send(big(i)); i += 1; } ch.close(); } let mut n = 0; while let_more(ch) { n += 1; } return n - 20000;', 'fn let_more(ch: ref Chan<Str>) -> Bool { match ch.recv() { Some(s) => { return s.length() > 7000 as Int64; } None => { return false; } } } fn big(n: Int32) -> Str { let b = Buf {}; let mut i = 0; while i < 10 { b.push_str(long(n)); i += 1; } return b.toStr(); }'),
    'channels': ('let mut last = chan<Int32>(); let mut i = 0; while i < 100000 { last = chan<Int32>(); last.send(i); i += 1; } match last.recv() { Some(n) => { return n - 99999; } None => { return 1; } } return 2;',),
    'kept beside garbage': ('let mut keep: [Str] = []; let mut i = 0; while i < 100000 { let s = long(i); if i % 1000 == 0 { keep += s; } i += 1; } let mut k = 0; for s in keep { if !ends(s, k) { return 1; } k += 1000; } return k - 100000;',),
    'connection': ('let net = Network {}; let Ok(l) = net.listen("127.0.0.1:47411") else { return 1; }; conc { let Ok(s) = l.accept() else { return; }; while true { let Ok(d) = s.read(4096) else { break; }; let Ok(n) = s.write(d.toStr()) else { break; }; } s.close(); } let Ok(c) = net.dial("127.0.0.1:47411") else { return 2; }; let mut i = 0; while i < 20000 { let text = long(i); let Ok(n) = c.write(text) else { return 3; }; let mut got = 0 as Int64; while got < text.length() { let Ok(d) = c.read(4096) else { return 4; }; got += d.length(); } i += 1; } c.close(); return 0;',),
    'task starts': ('let done = chan<Int32>(); let mut i = 0; while i < 2000 { let s = long(i); let t = [s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s]; conc { if t.len() == 50 { done.send(1); } } let Some(n) = done.recv() else { return 1; }; i += n; } return 0;',),
}

STAYS = {
    'text': ('let mut last = ""; let mut before = ""; let mut i = 0; while i < 3000 { before = last; last = long(i); if i > 0 { if !ends(before, i - 1) { return 1; } } i += 1; } if !ends(last, 2999) { return 2; } return 0;',),
    'text swapped': ('let mut a = long(1); let mut b = long(2); let mut i = 0; while i < 2001 { let t = a; a = b; b = t; let junk = long(i); i += 1; } if ends(a, 2) && ends(b, 1) { return 0; } return 1;',),
    'text not changed': ('let a = long(7); let mut i = 0; while i < 2000 { let t = long(i); i += 1; } if ends(a, 7) { return 0; } return 1;',),
    'literal': ('let mut a = "x"; let mut i = 0; while i < 2000 { a = "abc"; let t = long(i); i += 1; } if a == "abc" { return 0; } return 1;',),
    'buffer grows': ('let b = Buf {}; let mut i = 0; while i < 5000 { b.push_str(num(i % 10)); i += 1; } let s = b.toStr(); i = 0; while i < 5000 { if s.at(i as Int64) != (48 + i % 10) as Int8 { return 1; } i += 1; } return (s.length() - 5000 as Int64) as Int32;',),
    'buffer grows in a function': ('let b = Buf {}; fill(b); let junk = long(1); b.push_str("end"); let s = b.toStr(); if s.length() == 3894 as Int64 && ends(s, 999) == false { return 0; } return 1;', 'fn fill(b: Buf) { let mut i = 0; while i < 1000 { b.push_str(num(i)); b.push_byte(32 as Int8); i += 1; } b.push_byte(33 as Int8); let t = long(3); } '),
    'buffer in a struct': ('let x = Box { buf: Buf {}, n: 1 }; let mut i = 0; while i < 3000 { x.buf.push_str(num(i)); i += 1; } let s = x.buf.toStr(); if s.length() == 10890 as Int64 && ends(s, 2999) { return x.n - 1; } return 1;',),
    'buffer in a changing struct': ('let mut x = Box { buf: Buf {}, n: 0 }; let mut i = 0; while i < 3000 { x.buf.push_str(num(i)); x.n += 1; i += 1; } let n = x.n; let s = x.buf.toStr(); if s.length() == 10890 as Int64 && ends(s, 2999) { return n - 3000; } return 1;',),
    'buffer in a function that is given a struct': ('let x = Box { buf: Buf {}, n: 1 }; x.fill(2000); x.fill(2001); let s = x.buf.toStr(); if ends(s, 2000) { return 0; } return 1;', 'impl Box { fn fill(self: Box, n: Int32) { let mut i = 0; while i < n { self.buf.push_str(num(i)); i += 1; } } }'),
    'buffer bound by a pattern': ('let o = Some(Buf {}); match o { Some(b) => { let mut i = 0; while i < 2000 { b.push_str(num(i)); i += 1; } if ends(b.toStr(), 1999) { return 0; } return 1; } None => { return 2; } } return 3;',),
    'buffers in an array': ('let bs = [Buf {}, Buf {}, Buf {}]; let mut i = 0; while i < 1000 { for b in bs { b.push_str(num(i)); } i += 1; } for b in bs { let s = b.toStr(); if s.length() != 2890 as Int64 || !ends(s, 999) { return 1; } } return 0;',),
    'array grows': ('let mut xs: [Int32] = []; let mut i = 0; while i < 5000 { xs += i; let t = long(i); i += 1; } i = 0; for x in xs { if x != i { return 1; } i += 1; } return i - 5000;',),
    'array of texts': ('let mut xs: [Str] = []; let mut i = 0; while i < 2000 { xs += long(i); i += 1; } i = 0; for x in xs { if !ends(x, i) { return 1; } i += 1; } return i - 2000;',),
    'array element': ('let mut xs = [long(0), long(0), long(0)]; let mut i = 0; while i < 2000 { xs[i % 3] = long(i); i += 1; } i = 1997; while i < 2000 { let Some(x) = xs[i % 3] else { return 2; }; if !ends(x, i) { return 1; } i += 1; } return 0;',),
    'array of structs': ('let mut xs: [Item] = []; let mut i = 0; while i < 2000 { xs += Item { name: num(i), n: i }; i += 1; } i = 0; for x in xs { if x.n != i || x.name != num(i) { return 1; } i += 1; } return 0;',),
    'array of arrays': ('let mut xs: [[Str]] = []; let mut i = 0; while i < 300 { let mut row: [Str] = []; let mut j = 0; while j < 10 { row += num(i * j); j += 1; } xs = xs + [row]; i += 1; } i = 0; for row in xs { let mut j = 0; for s in row { if s != num(i * j) { return 1; } j += 1; } i += 1; } return i - 300;',),
    'array shared': ('let mut xs = [long(0)]; let ys = xs; let mut i = 0; while i < 2000 { xs[0] = long(i); i += 1; } let Some(y) = ys[0] else { return 1; }; let Some(x) = xs[0] else { return 2; }; if ends(y, 0) && ends(x, 1999) { return 0; } return 3;',),
    'array shared in the loop': ('let mut xs = [0]; let mut old = xs; let mut i = 1; while i < 3000 { old = xs; xs += i; i += 1; let t = long(i); } if old.len() == 2999 && xs.len() == 3000 { return 0; } return 1;',),
    'same array many times': ('let mut xs: [[Str]] = []; let one = [long(5)]; let mut i = 0; while i < 2000 { xs = xs + [one]; i += 1; } for x in xs { let Some(s) = x[0] else { return 1; }; if !ends(s, 5) { return 2; } } return 0;',),
    'array changed while it is read': ('let mut xs = [long(0), long(1), long(2)]; let mut i = 0; for x in xs { if !ends(x, i) { return 1; } let mut j = 0; while j < 500 { xs[i] = long(j + 7); j += 1; } xs = [long(9), long(9), long(9)]; i += 1; } return i - 3;',),
    'field array changed while it is read': ('let mut p = Page { items: [Item { name: long(0), n: 0 }, Item { name: long(1), n: 1 }, Item { name: long(2), n: 2 }], title: "t" }; let mut i = 0; for x in p.items { if !ends(x.name, i) { return 1; } let mut j = 0; while j < 500 { p.title = long(j); j += 1; } p = Page { items: [Item { name: long(4), n: 0 }], title: long(i) }; i += 1; } return i - 3;',),
    'struct replaced': ('let mut p = Page { items: [], title: "" }; let mut i = 0; while i < 500 { p = Page { items: p.items + Item { name: num(i), n: i }, title: long(i) }; i += 1; } if p.items.len() != 500 || !ends(p.title, 499) { return 1; } i = 0; for x in p.items { if x.name != num(i) { return 2; } i += 1; } return 0;',),
    'option': ('let mut o: Option<Str> = None; let mut i = 0; while i < 2000 { if let Some(s) = o { if !ends(s, i - 1) { return 1; } } o = Some(long(i)); i += 1; } if let Some(s) = o { if ends(s, 1999) { return 0; } } return 2;',),
    'option of struct': ('let mut o: Option<Item> = None; let mut i = 0; while i < 2000 { o = Some(Item { name: long(i), n: i }); i += 1; } if let Some(x) = o { if ends(x.name, 1999) { return x.n - 1999; } } return 2;',),
    'tree': ('let mut t = Leaf(long(3)); let mut i = 0; while i < 3000 { t = Node([t]); i += 1; } let mut depth = 0; while true { match t { Leaf(s) => { if ends(s, 3) { return depth - 3000; } return 1; } Node(xs) => { let Some(x) = xs[0] else { return 2; }; t = x; depth += 1; } } } return 3;',),
    'tree with the same branch twice': ('let mut t = Leaf(long(3)); let mut i = 0; while i < 60 { t = Node([t, t]); let junk = long(i); i += 1; } let mut depth = 0; while true { match t { Leaf(s) => { if ends(s, 3) { return depth - 60; } return 1; } Node(xs) => { let Some(x) = xs[1] else { return 2; }; t = x; depth += 1; } } } return 3;',),
    'parameter': ('return last(long(5), 2000);', 'fn last(s: Str, n: Int32) -> Int32 { let mut best = s; let mut i = 0; while i < n { if i % 100 == 0 { best = long(i); } let junk = long(i); i += 1; } if ends(best, 1900) && ends(s, 5) { return 0; } return 1; }'),
    'caller between two calls': ('let n = add(long(1), last(long(2)), long(3)); return n;', 'fn last(s: Str) -> Str { let mut best = s; let mut i = 0; while i < 1000 { best = long(i); i += 1; } return best; } fn add(a: Str, b: Str, c: Str) -> Int32 { if ends(a, 1) && ends(b, 999) && ends(c, 3) { return 0; } return 1; }'),
    'recursion with loops': ('if ends(down(20, long(8)), 8) { return 0; } return 1;', 'fn down(n: Int32, s: Str) -> Str { let mut keep = s; let mut i = 0; while i < 50 { let t = long(i); keep = s; i += 1; } if n == 0 { return keep; } let r = down(n - 1, keep); i = 0; while i < 50 { let t = long(i); i += 1; } return r; }'),
    'return from a loop': ('if ends(find(777), 777) { return 0; } return 1;', 'fn find(n: Int32) -> Str { let mut i = 0; while true { let s = long(i); if i == n { return s; } i += 1; } return ""; }'),
    'break with a value': ('let mut r = ""; let mut i = 0; while true { let s = long(i); if i == 1500 { r = s; break; } i += 1; } let mut j = 0; while j < 500 { let t = long(j); j += 1; } if ends(r, 1500) { return 0; } return 1;',),
    'inner loop changes outer values': ('let mut a = ""; let mut b = ""; let mut i = 0; while i < 50 { a = long(i); let mut j = 0; while j < 50 { b = long(i * j); let t = a; j += 1; } if !ends(a, i) || !ends(b, i * 49) { return 1; } i += 1; } return 0;',),
    'name used again inside': ('let s = long(1); let mut i = 0; while i < 1000 { let s = long(i); let mut j = 0; while j < 2 { let s = long(j); j += 1; } if !ends(s, i) { return 1; } i += 1; } if ends(s, 1) { return 0; } return 2;',),
    'loop in a block value': ('let s = { let mut t = ""; let mut i = 0; while i < 1000 { t = long(i); i += 1; } t }; if ends(s, 999) { return 0; } return 1;',),
    'loop inside a match value': ('let n = both(long(4), match 1 { 1 => { let mut t = ""; let mut i = 0; while i < 1000 { t = long(i); i += 1; } t } _ => "" }); return n;', 'fn both(a: Str, b: Str) -> Int32 { if ends(a, 4) && ends(b, 999) { return 0; } return 1; }'),
    'channel': ('let mut ch = chan<Str>(); let mut i = 0; while i < 1000 { let next = chan<Str>(); next.send(long(i)); ch = next; i += 1; } match ch.recv() { Some(s) => { if ends(s, 999) { return 0; } return 1; } None => { return 2; } } return 3;',),
    'channels in an array': ('let mut chs: [ref Chan<Int32>] = []; let mut i = 0; while i < 200 { let c = chan<Int32>(); c.send(i); chs += c; let t = long(i); i += 1; } i = 0; for c in chs { match c.recv() { Some(n) => { if n != i { return 1; } } None => { return 2; } } i += 1; } return i - 200;',),
    'channel through a message': ('let ask = chan<ref Chan<Str>>(); conc { while true { match ask.recv() { Some(back) => { back.send(long(6)); } None => { return; } } } } let mut i = 0; while i < 500 { let back = chan<Str>(); ask.send(back); match back.recv() { Some(s) => { if !ends(s, 6) { return 1; } } None => { return 2; } } i += 1; } ask.close(); return 0;',),
    'received values kept': ('let ch = chan<Item>(); conc { let mut i = 0; while i < 1000 { ch.send(Item { name: long(i), n: i }); i += 1; } ch.close(); } let mut all: [Item] = []; while true { match ch.recv() { Some(x) => { all += x; } None => { break; } } } let mut i = 0; for x in all { if x.n != i || !ends(x.name, i) { return 1; } i += 1; } return i - 1000;',),
    'captured by a task': ('let done = chan<Int32>(); let mut s = long(0); let mut i = 0; while i < 300 { s = long(i); conc { if ends(s, i) { done.send(0); } else { done.send(1); } } i += 1; } let mut bad = 0; i = 0; while i < 300 { let Some(n) = done.recv() else { return 1; }; bad += n; i += 1; } return bad;',),
    'printing': ('let out = Stdout {}; let mut again = out; let mut i = 0; while i < 1000 { let o = Stdout {}; o.print(""); again = o; out.print(""); i += 1; } again.print(""); return 0;',),
    'large array literal': ('let mut xs = [0]; let mut i = 0; while i < 200 { xs = [' + ', '.join(['i'] * 600) + ']; i += 1; } let mut n = 0; for x in xs { n += x; } return n - 199 * 600;',),
    'large values kept': ('let mut bs: [Str] = []; let mut i = 0; while i < 50 { let b = Buf {}; let mut j = 0; while j < 20 { b.push_str(long(i)); j += 1; } bs += b.toStr(); i += 1; } i = 0; for b in bs { if !ends(b, i) || b.length() < 14000 as Int64 { return 1; } i += 1; } return 0;',),
}
