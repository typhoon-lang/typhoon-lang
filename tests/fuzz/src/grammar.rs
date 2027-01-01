//! The syntax to combine, and what each form is worth.
//!
//! A `Form` is one way to write a value, with holes for other values. A
//! `Context` is one place a value can be written. `eval` is worked out here, in
//! Rust, so a wrong compiler cannot approve its own output.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ty {
    I32,
    I64,
    I8,
    Bool,
    F64,
    Str,
    Arr,
    Opt,
    P,
}
use Ty::*;

#[derive(Clone, PartialEq, Debug)]
pub enum Val {
    Int(i64),
    B(bool),
    F(f64),
    S(String),
    A(Vec<i64>),
    O(Option<i64>),
    P(i64, String),
}
use Val::{Int, A, B, F, O, S};

impl Val {
    fn i(&self) -> i64 {
        let Int(n) = self else { panic!("{self:?} is not a number") };
        *n
    }
    fn b(&self) -> bool {
        let B(b) = self else { panic!("{self:?} is not a Bool") };
        *b
    }
}

impl Ty {
    pub fn name(self) -> &'static str {
        match self {
            I32 => "Int32",
            I64 => "Int64",
            I8 => "Int8",
            Bool => "Bool",
            F64 => "Float64",
            Str => "Str",
            Arr => "[Int32]",
            Opt => "Option<Int32>",
            P => "P",
        }
    }
    /// The simplest way to write a value of this type, and the value.
    pub fn lit(self) -> (&'static str, Val) {
        match self {
            I32 => ("2", Int(2)),
            I64 => ("3 as Int64", Int(3)),
            I8 => ("4 as Int8", Int(4)),
            Bool => ("true", B(true)),
            F64 => ("2 as Float64", F(2.0)),
            Str => ("\"lit\"", S("lit".into())),
            Arr => ("[8, 9]", A(vec![8, 9])),
            Opt => ("Some(6)", O(Some(6))),
            P => ("P { a: 1, s: \"p\" }", Val::P(1, "p".into())),
        }
    }
    /// Statements that `return 1;` unless variable `r` holds `v`.
    pub fn check(self, v: &Val) -> String {
        let str_is = |r: &str, s: &str| {
            let mut t = format!("if {r}.length() != {} as Int64 {{ return 1; }}\n", s.len());
            for (i, c) in s.bytes().enumerate() {
                t += &format!("if {r}.at({i} as Int64) != {c} as Int8 {{ return 1; }}\n");
            }
            t
        };
        match (self, v) {
            (I32, Int(n)) => format!("if r != {n} {{ return 1; }}\n"),
            (_, Int(n)) => format!("if r != {n} as {} {{ return 1; }}\n", self.name()),
            (_, B(true)) => "if !r { return 1; }\n".into(),
            (_, B(false)) => "if r { return 1; }\n".into(),
            (_, F(x)) => format!("if r != {x} as Float64 {{ return 1; }}\n"),
            (_, S(s)) => str_is("r", s),
            (_, A(xs)) => {
                // `r` is used up by one read; a `mut` variable is not.
                let mut t = String::from("let mut xs = r;\n");
                for (i, x) in xs.iter().enumerate() {
                    t += &format!("let Some(e{i}) = xs[{i}] else {{ return 1; }};\nif e{i} != {x} {{ return 1; }}\n");
                }
                t + &format!("if let Some(more) = xs[{}] {{ return 1; }}\n", xs.len())
            }
            (_, O(Some(n))) => format!("let Some(v) = r else {{ return 1; }};\nif v != {n} {{ return 1; }}\n"),
            (_, O(None)) => "if let Some(v) = r { return 1; }\n".into(),
            (_, Val::P(a, s)) => format!("if r.a != {a} {{ return 1; }}\nlet rs = r.s\n{}", str_is("rs", s)),
        }
    }
}

pub struct Form {
    pub name: &'static str,
    pub out: Ty,
    pub holes: &'static [Ty],
    /// `$0`, `$1` are the holes.
    pub src: &'static str,
    /// `None`: this combination has no defined value, such as `1 / 0`.
    pub eval: fn(&[Val]) -> Option<Val>,
}

fn int32(n: i64) -> Option<Val> {
    i32::try_from(n).ok().map(|n| Int(n as i64))
}
fn int8(n: i64) -> Option<Val> {
    i8::try_from(n).ok().map(|n| Int(n as i64))
}

/// Variables a form can name. A case declares only those it uses. No case uses
/// one twice, because values that own memory are moved by their first use.
pub const VARS: [(&str, &str); 9] = [
    ("vi", "let vi = 5"),
    ("vl", "let vl: Int64 = 40 as Int64"),
    ("vb", "let vb: Int8 = 9 as Int8"),
    ("vt", "let vt = true"),
    ("vf", "let vf: Float64 = 6 as Float64"),
    ("vs", "let vs = \"var\""),
    ("va", "let va = [1, 2, 3]"),
    ("vo", "let vo: Option<Int32> = Some(7)"),
    ("vp", "let vp = P { a: 4, s: \"q\" }"),
];

/// Declarations every program starts with.
pub const DECLS: &str = "namespace main
use std::option::Option;
use std::option::Some;
use std::option::None;
use std::result::Result;
use std::result::Ok;
use std::result::Err;
use std::buf::Buf;
use std::io::Stdout;
use std::io::Stdin;
struct P { a: Int32, s: Str }
impl P { fn plus(self: P, n: Int32) -> Int32 { return self.a + n; } }
fn add(x: Int32, y: Int32) -> Int32 { return x + y; }
fn pick(x: Bool, y: Int32) -> Int32 { if x { return y; } return 0; }
fn make(x: Int32) -> P { return P { a: x, s: \"made\" }; }
fn nothing() -> Option<Int32> { let xs: [Int32] = []; return xs[0]; }
fn wrap(x: Int32) -> Option<Int32> { return Some(x); }
const FIVE: Int32 = 5;
struct Pair<A, B> { a: A, b: B }
enum Shape { Dot, Box { w: Int32, h: Int32 }, Line(Int32, Int32) }
interface Size { fn size(&self, more: Int32) -> Int32 }
impl Size for P { fn size(&self, more: Int32) -> Int32 { return self.a + more; } }
impl Size for Int32 { fn size(&self, more: Int32) -> Int32 { return self - more; } }
fn same<T>(x: T) -> T { return x; }
fn sized<T: Size>(x: T) -> Int32 { return x.size(1); }
fn apply_to<T, U>(x: T, f: (T) -> U) -> U { return f(x); }
fn head<T>(xs: [T], other: T) -> T { match xs { [x, ..rest] => { return x; } [] => { return other; } } }
fn area(s: Shape) -> Int32 { match s { Shape::Box { w, h } => { return w - h; } Shape::Line(a, b) => { return a + b; } Shape::Dot => { return 0; } } }
fn text(x: Int8) -> Str { let b = Buf{} b.push_byte(x) b.push_str(\"!\") return b.toStr(); }
";

macro_rules! form {
    ($name:literal, $out:ident, [$($h:ident),*], $src:literal, $eval:expr) => {
        Form { name: $name, out: $out, holes: &[$($h),*], src: $src, eval: $eval }
    };
}

pub fn forms() -> Vec<Form> {
    vec![
        // Int32
        form!("int", I32, [], "7", |_| Some(Int(7))),
        form!("int suffix", I32, [], "7i32", |_| Some(Int(7))),
        form!("int separator", I32, [], "1_000", |_| Some(Int(1000))),
        form!("int variable", I32, [], "vi", |_| Some(Int(5))),
        form!("parentheses", I32, [I32], "($0)", |v| Some(v[0].clone())),
        form!("minus sign", I32, [I32], "-($0)", |v| int32(-v[0].i())),
        form!("+", I32, [I32, I32], "($0) + ($1)", |v| int32(v[0].i() + v[1].i())),
        form!("-", I32, [I32, I32], "($0) - ($1)", |v| int32(v[0].i() - v[1].i())),
        form!("*", I32, [I32, I32], "($0) * ($1)", |v| int32(v[0].i() * v[1].i())),
        form!("/", I32, [I32, I32], "($0) / ($1)", |v| int32(v[0].i().checked_div(v[1].i())?)),
        form!("%", I32, [I32, I32], "($0) % ($1)", |v| int32(v[0].i().checked_rem(v[1].i())?)),
        form!("&", I32, [I32, I32], "($0) & ($1)", |v| int32(v[0].i() & v[1].i())),
        form!("|", I32, [I32, I32], "($0) | ($1)", |v| int32(v[0].i() | v[1].i())),
        form!("^", I32, [I32, I32], "($0) ^ ($1)", |v| int32(v[0].i() ^ v[1].i())),
        form!("<<", I32, [I32, I32], "($0) << ($1)", |v| (0..31).contains(&v[1].i()).then(|| v[0].i() << v[1].i()).and_then(int32)),
        form!(">>", I32, [I32, I32], "($0) >> ($1)", |v| (0..31).contains(&v[1].i()).then(|| Int(v[0].i() >> v[1].i()))),
        form!("Int64 as Int32", I32, [I64], "($0) as Int32", |v| int32(v[0].i())),
        form!("Int8 as Int32", I32, [I8], "($0) as Int32", |v| Some(v[0].clone())),
        form!("Float64 as Int32", I32, [F64], "($0) as Int32", |v| { let F(x) = v[0] else { panic!() }; Some(Int(x as i64)) }),
        form!("call", I32, [I32, I32], "add($0, $1)", |v| int32(v[0].i() + v[1].i())),
        form!("call with Bool", I32, [Bool, I32], "pick($0, $1)", |v| Some(Int(if v[0].b() { v[1].i() } else { 0 }))),
        form!("method call", I32, [I32], "vp.plus($0)", |v| int32(4 + v[0].i())),
        form!("field", I32, [], "vp.a", |_| Some(Int(4))),
        form!("field of a call", I32, [I32], "make($0).a", |v| Some(v[0].clone())),
        form!("pipe", I32, [I32, I32], "($0) |> add($1)", |v| int32(v[0].i() + v[1].i())),
        form!("match on Int32", I32, [I32, I32], "match $0 { 7 => 1, x => $1 }", |v| Some(if v[0].i() == 7 { Int(1) } else { v[1].clone() })),
        form!("match on Bool", I32, [Bool, I32], "match $0 { true => $1, false => 3 }", |v| Some(if v[0].b() { v[1].clone() } else { Int(3) })),
        form!("match on Option", I32, [Opt, I32], "match $0 { Some(x) => x, None => $1 }", |v| { let O(o) = &v[0] else { panic!() }; Some(o.map_or(v[1].clone(), Int)) }),
        form!("match with guard", I32, [I32, I32], "match $0 { x if x > 3 => x, _ => $1 }", |v| Some(if v[0].i() > 3 { v[0].clone() } else { v[1].clone() })),
        form!("if as a value", I32, [Bool, I32], "if $0 { $1 } else { 3 }", |v| Some(if v[0].b() { v[1].clone() } else { Int(3) })),
        form!("block as a value", I32, [I32], "{ let b = $0; b }", |v| Some(v[0].clone())),
        form!("closure", I32, [I32], "(|x: Int32| x)($0)", |v| Some(v[0].clone())),
        form!("closure that captures", I32, [I32, I32], "{ let n = $0; let f = |x| x - n; f($1) }", |v| int32(v[1].i() - v[0].i())),
        form!("closure as an argument", I32, [I32], "apply_to($0, |x| x + vi)", |v| int32(v[0].i() + 5)),
        form!("generic call", I32, [I32], "same($0)", |v| Some(v[0].clone())),
        form!("generic struct", I32, [I32, Str], "Pair { a: $0, b: $1 }.a", |v| Some(v[0].clone())),
        form!("bound", I32, [P], "sized($0)", |v| { let Val::P(a, _) = v[0] else { panic!() }; int32(a + 1) }),
        form!("interface value", I32, [I32], "{ let s: Size = $0; s.size(2) }", |v| int32(v[0].i() - 2)),
        form!("array pattern", I32, [Arr, I32], "head($0, $1)", |v| { let A(xs) = &v[0] else { panic!() }; Some(xs.first().map_or(v[1].clone(), |x| Int(*x))) }),
        form!("named fields", I32, [I32, I32], "area(Shape::Box { w: $0, h: $1 })", |v| int32(v[0].i() - v[1].i())),
        form!("two values", I32, [I32, I32], "area(Shape::Line($0, $1))", |v| int32(v[0].i() + v[1].i())),
        form!("constant", I32, [], "FIVE", |_| Some(Int(5))),
        form!("join", I32, [I32, Str], "{ let (n, r) = join { $0, $1 }; n }", |v| Some(v[0].clone())),
        form!("tuple field", I32, [I32, Str], "($0, $1).0", |v| Some(v[0].clone())),
        form!("a + b * c", I32, [], "1 + 2 * 3", |_| Some(Int(7))),
        form!("a * b + c", I32, [], "2 * 3 + 1", |_| Some(Int(7))),
        form!("a - b - c", I32, [], "10 - 2 - 3", |_| Some(Int(5))),
        form!("a / b * c", I32, [], "12 / 2 * 3", |_| Some(Int(18))),
        form!("a % b * c", I32, [], "7 % 4 * 2", |_| Some(Int(6))),
        form!("-a + b", I32, [], "-2 + 5", |_| Some(Int(3))),
        form!("a - -b", I32, [], "2 - -5", |_| Some(Int(7))),
        form!("a << b + c", I32, [], "1 << 2 + 1", |_| Some(Int(8))),
        // Int64
        form!("Int64 cast", I64, [], "40 as Int64", |_| Some(Int(40))),
        form!("Int64 suffix", I64, [], "40i64", |_| Some(Int(40))),
        form!("Int64 variable", I64, [], "vl", |_| Some(Int(40))),
        form!("Int32 as Int64", I64, [I32], "($0) as Int64", |v| Some(v[0].clone())),
        form!("Int64 +", I64, [I64, I64], "($0) + ($1)", |v| Some(Int(v[0].i() + v[1].i()))),
        form!("Int64 *", I64, [I64, I64], "($0) * ($1)", |v| Some(Int(v[0].i() * v[1].i()))),
        form!("Int64 + Int32", I64, [I64, I32], "($0) + ($1)", |v| Some(Int(v[0].i() + v[1].i()))),
        form!("length", I64, [], "vs.length()", |_| Some(Int(3))),
        // Int8
        form!("Int8 cast", I8, [I32], "($0) as Int8", |v| int8(v[0].i())),
        form!("Int8 variable", I8, [], "vb", |_| Some(Int(9))),
        form!("Int8 +", I8, [I8, I8], "($0) + ($1)", |v| int8(v[0].i() + v[1].i())),
        form!("character", I8, [], "vs.at(1 as Int64)", |_| Some(Int(97))),
        // Bool
        form!("true", Bool, [], "true", |_| Some(B(true))),
        form!("false", Bool, [], "false", |_| Some(B(false))),
        form!("Bool variable", Bool, [], "vt", |_| Some(B(true))),
        form!("!", Bool, [Bool], "!($0)", |v| Some(B(!v[0].b()))),
        form!("&&", Bool, [Bool, Bool], "($0) && ($1)", |v| Some(B(v[0].b() && v[1].b()))),
        form!("||", Bool, [Bool, Bool], "($0) || ($1)", |v| Some(B(v[0].b() || v[1].b()))),
        form!("Bool ==", Bool, [Bool, Bool], "($0) == ($1)", |v| Some(B(v[0] == v[1]))),
        form!("==", Bool, [I32, I32], "($0) == ($1)", |v| Some(B(v[0] == v[1]))),
        form!("!=", Bool, [I32, I32], "($0) != ($1)", |v| Some(B(v[0] != v[1]))),
        form!("<", Bool, [I32, I32], "($0) < ($1)", |v| Some(B(v[0].i() < v[1].i()))),
        form!("<=", Bool, [I32, I32], "($0) <= ($1)", |v| Some(B(v[0].i() <= v[1].i()))),
        form!(">", Bool, [I32, I32], "($0) > ($1)", |v| Some(B(v[0].i() > v[1].i()))),
        form!(">=", Bool, [I32, I32], "($0) >= ($1)", |v| Some(B(v[0].i() >= v[1].i()))),
        form!("Int64 <", Bool, [I64, I64], "($0) < ($1)", |v| Some(B(v[0].i() < v[1].i()))),
        form!("Int8 ==", Bool, [I8, I8], "($0) == ($1)", |v| Some(B(v[0] == v[1]))),
        form!("Float64 <", Bool, [F64, F64], "($0) < ($1)", |v| { let (F(a), F(b)) = (&v[0], &v[1]) else { panic!() }; Some(B(a < b)) }),
        form!("a + b == c", Bool, [], "1 + 2 == 3", |_| Some(B(true))),
        form!("a == b + c", Bool, [], "3 == 1 + 2", |_| Some(B(true))),
        form!("a < b == c", Bool, [], "1 < 2 == true", |_| Some(B(true))),
        form!("!a == b", Bool, [], "!true == false", |_| Some(B(true))),
        form!("a | b == c | d", Bool, [], "1 | 2 == 1 | 2", |_| Some(B(true))),
        // Float64
        form!("decimal", F64, [], "1.25", |_| Some(F(1.25))),
        form!("Float64 suffix", F64, [], "1.25f64", |_| Some(F(1.25))),
        form!("Float64 variable", F64, [], "vf", |_| Some(F(6.0))),
        form!("Int32 as Float64", F64, [I32], "($0) as Float64", |v| Some(F(v[0].i() as f64))),
        form!("Float64 +", F64, [F64, F64], "($0) + ($1)", |v| { let (F(a), F(b)) = (&v[0], &v[1]) else { panic!() }; Some(F(a + b)) }),
        form!("Float64 *", F64, [F64, F64], "($0) * ($1)", |v| { let (F(a), F(b)) = (&v[0], &v[1]) else { panic!() }; Some(F(a * b)) }),
        // Str
        form!("text", Str, [], "\"abc\"", |_| Some(S("abc".into()))),
        form!("empty text", Str, [], "\"\"", |_| Some(S("".into()))),
        form!("text with escapes", Str, [], "\"a\\n\\\"b\\\\\"", |_| Some(S("a\n\"b\\".into()))),
        form!("text variable", Str, [], "vs", |_| Some(S("var".into()))),
        form!("text from a call", Str, [I8], "text($0)", |v| (v[0].i() > 0).then(|| S(format!("{}!", v[0].i() as u8 as char)))),
        form!("text field", Str, [], "vp.s", |_| Some(S("q".into()))),
        form!("text with a value inside", Str, [], "\"n={vi}\"", |_| Some(S("n=5".into()))),
        // Arrays
        form!("array", Arr, [I32, I32], "[$0, $1]", |v| Some(A(vec![v[0].i(), v[1].i()]))),
        form!("empty array", Arr, [], "[]", |_| Some(A(vec![]))),
        form!("array variable", Arr, [], "va", |_| Some(A(vec![1, 2, 3]))),
        form!("array + element", Arr, [Arr, I32], "($0) + ($1)", |v| { let A(xs) = &v[0] else { panic!() }; Some(A([&xs[..], &[v[1].i()]].concat())) }),
        form!("array + array", Arr, [Arr, Arr], "($0) + ($1)", |v| { let (A(x), A(y)) = (&v[0], &v[1]) else { panic!() }; Some(A([&x[..], y].concat())) }),
        form!("array spread", Arr, [I32, Arr], "[$0, ...$1]", |v| { let A(xs) = &v[1] else { panic!() }; Some(A([&[v[0].i()], &xs[..]].concat())) }),
        // Options
        form!("Some", Opt, [I32], "Some($0)", |v| Some(O(Some(v[0].i())))),
        form!("None", Opt, [], "None", |_| Some(O(None))),
        form!("Option variable", Opt, [], "vo", |_| Some(O(Some(7)))),
        form!("Option from a call", Opt, [I32], "wrap($0)", |v| Some(O(Some(v[0].i())))),
        form!("array index", Opt, [Arr, I32], "($0)[$1]", |v| { let A(xs) = &v[0] else { panic!() }; Some(O(usize::try_from(v[1].i()).ok().and_then(|i| xs.get(i).copied()))) }),
        // Structs
        form!("struct", P, [I32, Str], "P { a: $0, s: $1 }", |v| { let S(s) = &v[1] else { panic!() }; Some(Val::P(v[0].i(), s.clone())) }),
        form!("struct variable", P, [], "vp", |_| Some(Val::P(4, "q".into()))),
        form!("struct from a call", P, [I32], "make($0)", |v| Some(Val::P(v[0].i(), "made".into()))),
        form!("merge", P, [I32], "{ ...vp, a: $0 }", |v| Some(Val::P(v[0].i(), "q".into()))),
    ]
}

/// `$E` is the value, `$T` its type, `$L` some other value of that type, `$V`
/// the variables it needs and `$N` a number unique to the case. Each leaves the value in
/// `r`. `decls` go before the function that holds `body`.
pub struct Context {
    pub name: &'static str,
    pub only: Option<Ty>,
    pub decls: &'static str,
    pub body: &'static str,
}

const fn ctx(name: &'static str, decls: &'static str, body: &'static str) -> Context {
    Context { name, only: None, decls, body }
}
const fn ctx_of(only: Ty, name: &'static str, body: &'static str) -> Context {
    Context { name, only: Some(only), decls: "", body }
}

pub const CONTEXTS: &[Context] = &[
    ctx("let with a type", "", "$V let r: $T = $E;"),
    ctx("let", "", "$V let r = $E;"),
    ctx("assignment", "", "$V let mut r: $T = $L; r = $E;"),
    ctx("return", "fn h$N() -> $T { $V return $E; }", "let r = h$N();"),
    ctx("last expression", "fn h$N() -> $T { $V $E }", "let r = h$N();"),
    ctx("argument", "fn h$N(x: $T) -> $T { return x; }", "$V let r = h$N($E);"),
    ctx("generic argument", "fn h$N<T>(x: T) -> T { return x; }", "$V let r: $T = h$N($E);"),
    ctx("generic struct field", "struct H$N<T> { v: T }", "$V let h = H$N { v: $E }; let r = h.v;"),
    ctx("tuple field", "", "$V let (n, r) = (1, $E);"),
    ctx("captured", "", "$V let c = $E; let f = || c; let r = f();"),
    ctx("result of a closure", "", "$V let f = |n: Int32| -> $T { return $E; }; let r = f(1);"),
    ctx("argument of a closure", "", "$V let f = |x: $T| x; let r = f($E);"),
    ctx("field of a variant", "enum H$N { One { v: $T, n: Int32 }, Two }", "$V let H$N::One { v: r, .. } = H$N::One { v: $E, n: 1 } else { return 1; };"),
    ctx("first of an array pattern", "", "$V let [r, ..rest] = [$E] else { return 1; };"),
    ctx("select", "", "$V let h = chan<$T >(1); h.send($E); let r = select { recv(h) |> |v| { match v { Some(x) => x, None => { return 1; } } } };"),
    ctx("? on Option", "fn g$N(v: Option<$T >) -> Option<$T > { let x = v?; return Some(x); }", "$V let Some(r) = g$N(Some($E)) else { return 1; };"),
    ctx("struct field", "struct H$N { v: $T }", "$V let h = H$N { v: $E }; let r = h.v;"),
    ctx("array element", "", "$V let h: [$T] = [$L, $E]; let Some(r) = h[1] else { return 1; };"),
    ctx("Option payload", "", "$V let h: Option<$T > = Some($E); let Some(r) = h else { return 1; };"),
    ctx("Result payload", "fn h$N() -> Result<$T, Int32> { $V return Ok($E); }", "let Ok(r) = h$N() else { return 1; };"),
    ctx("send", "", "$V let h = chan<$T >(); h.send($E); let Some(r) = h.recv() else { return 1; };"),
    ctx("send from conc", "", "let h = chan<$T >(); conc { $V h.send($E); } let Some(r) = h.recv() else { return 1; };"),
    ctx("in if", "", "let mut r: $T = $L; if true { $V r = $E; }"),
    ctx("in else", "", "let mut r: $T = $L; if false { } else { $V r = $E; }"),
    ctx("in while", "", "let mut r: $T = $L; let mut n = 0; while n < 2 { $V r = $E; n += 1 }"),
    ctx("in for", "", "let mut r: $T = $L; for n in [1, 2] { $V r = $E; }"),
    ctx("in a match arm", "", "let mut r: $T = $L; match 1 { 1 => { $V r = $E; } _ => {} }"),
    ctx("match arm value", "", "$V let r: $T = match 1 { x => $E };"),
    ctx("matched value", "", "$V let r: $T = match $E { x => x };"),
    ctx("if let value", "", "$V let mut r: $T = $L; if let Some(x) = Some($E) { r = x; }"),
    ctx("block value", "", "$V let r: $T = { $E };"),
    ctx("return from a loop", "fn h$N() -> $T { while true { $V return $E; } return $L; }", "let r = h$N();"),
    ctx_of(Bool, "if condition", "$V let mut r = false; if $E { r = true; }"),
    ctx_of(Bool, "while condition", "$V let mut r = false; while $E { r = true; break; }"),
    ctx_of(I32, "+=", "$V let mut r = 0; r += $E;"),
    ctx_of(I32, "-=", "$V let mut n = 0; n -= $E; let r = 0 - n;"),
    ctx_of(I32, "*=", "$V let mut r = 1; r *= $E;"),
    ctx_of(I32, "element assignment", "$V let mut h = [0, 0]; h[1] = $E; let Some(r) = h[1] else { return 1; };"),
    ctx_of(Arr, "for over", "$V let mut r: [Int32] = []; for x in $E { r += x }"),
];

/// A pattern, a value to match, whether it matches, and what it binds to `x`.
pub struct Pat {
    pub name: String,
    pub ty: String,
    pub pat: String,
    pub val: String,
    pub hit: bool,
    pub binds: bool,
}

pub fn patterns() -> Vec<Pat> {
    // On Int32 5. Those that bind give x = 5.
    let atoms = [
        ("_", "_", true, false),
        ("name", "x", true, true),
        ("number", "5", true, false),
        ("other number", "6", false, false),
        ("or", "4 | 5", true, false),
        ("or, no match", "3 | 4", false, false),
        ("parentheses", "(5)", true, false),
    ];
    let mut out = Vec::new();
    for (name, pat, hit, binds) in atoms {
        let mut add = |n: String, ty: &str, pat: String, val: &str, hit: bool| {
            out.push(Pat { name: n, ty: ty.into(), pat, val: val.into(), hit, binds })
        };
        add(name.into(), "Int32", pat.into(), "5", hit);
        add(format!("Some({name})"), "Option<Int32>", format!("Some({pat})"), "Some(5)", hit);
        add(format!("Some({name}) on None"), "Option<Int32>", format!("Some({pat})"), "nothing()", false);
        add(format!("Ok({name})"), "Result<Int32, Int32>", format!("Ok({pat})"), "Ok(5)", hit);
        add(format!("Err({name})"), "Result<Int32, Int32>", format!("Err({pat})"), "Err(5)", hit);
        add(format!("Err({name}) on Ok"), "Result<Int32, Int32>", format!("Err({pat})"), "Ok(5)", false);
        add(format!("Some(Some({name}))"), "Option<Option<Int32> >", format!("Some(Some({pat}))"), "Some(Some(5))", hit);
        add(format!("struct {{ {name} }}"), "P", format!("P {{ a: {pat}, .. }}"), "P { a: 5, s: \"\" }", hit);
        add(format!("({name}, _)"), "Tuple<Int32, Int32>", format!("({pat}, _)"), "(5, 1)", hit);
        add(format!("[{name}, _]"), "[Int32]", format!("[{pat}, _]"), "[5, 1]", hit);
    }
    for (name, pat, val, ty, hit) in [
        ("true", "true", "true", "Bool", true),
        ("false", "false", "true", "Bool", false),
        ("text", "\"ab\"", "\"ab\"", "Str", true),
        ("other text", "\"ab\"", "\"ac\"", "Str", false),
        ("None", "None", "nothing()", "Option<Int32>", true),
        ("None on Some", "None", "Some(5)", "Option<Int32>", false),
        ("None | Some(5)", "None | Some(5)", "Some(5)", "Option<Int32>", true),
        ("negative number", "-5", "0 - 5", "Int32", true),
    ] {
        out.push(Pat { name: name.into(), ty: ty.into(), pat: pat.into(), val: val.into(), hit, binds: false });
    }
    out
}

/// Every type inside every other. `>>` must not need a space.
pub fn nested_types() -> Vec<String> {
    let wrap: [fn(&str) -> String; 7] = [
        |t| format!("[{t}]"),
        |t| format!("Option<{t}>"),
        |t| format!("Result<{t}, Int32>"),
        |t| format!("Result<Int32, {t}>"),
        |t| format!("ref {t}"),
        |t| format!("ref chan<{t}>"),
        |t| format!("Tuple<{t}, Int32>"),
    ];
    let plain = ["Int8", "Int16", "Int32", "Int64", "Float32", "Float64", "Bool", "Str", "Buf", "P"];
    let mut out: Vec<String> = plain.map(String::from).into();
    let inner: Vec<String> = ["Int32", "Str", "P"].iter().flat_map(|t| wrap.iter().map(move |w| w(t))).collect();
    out.extend(wrap.iter().flat_map(|w| inner.iter().map(move |t| w(t))));
    out.extend(inner);
    out.sort();
    out.dedup();
    out
}

/// Syntax from the spec that is not a value: name, declarations, and the body of
/// a function that returns 0 when all is well.
pub const FEATURES: &[(&str, &str, &str)] = &[
    ("enum without payload", "enum E { A, B }", "let e = B; match e { A => { return 1; } B => { return 0; } } return 1;"),
    ("enum with payload", "enum E { A(Int32), B }", "let e = A(3); match e { A(n) => { return n - 3; } B => { return 1; } } return 1;"),
    ("enum with fields", "enum E { A { n: Int32 }, B }", "let e = A { n: 3 }; match e { A { n } => { return n - 3; } B => { return 1; } } return 1;"),
    ("enum path", "enum E { A, B }", "let e = E::B; match e { E::A => { return 1; } E::B => { return 0; } } return 1;"),
    ("newtype", "newtype Id = Int32", "let id = Id(3); return 0;"),
    ("global const", "const LIMIT: Int32 = 3;", "return LIMIT - 3;"),
    ("local const", "", "const LIMIT: Int32 = 3; return LIMIT - 3;"),
    ("impl method", "struct Q { n: Int32 } impl Q { fn get(self) -> Int32 { return self.n; } }", "let q = Q { n: 0 }; return q.get();"),
    ("extend method", "struct Q { n: Int32 } extend Q { fn get(self) -> Int32 { return self.n; } }", "let q = Q { n: 0 }; return q.get();"),
    ("interface", "interface Get { fn get(&self) -> Int32 } struct Q { n: Int32 } impl Get for Q { fn get(&self) -> Int32 { return self.n; } }", "let q = Q { n: 0 }; return q.get();"),
    ("generic function", "fn first<T>(a: T, b: T) -> T { return a; }", "return first(0, 1);"),
    ("generic function, two types", "fn first<A, B>(a: A, b: B) -> A { return a; }", "return first(0, \"x\");"),
    ("generic struct", "struct Box<T> { v: T }", "let b: Box<Int32> = Box { v: 0 }; return b.v;"),
    ("generic bound", "interface Get { fn get(&self) -> Int32 } struct Q { n: Int32 } impl Get for Q { fn get(&self) -> Int32 { return self.n; } } fn read<T: Get>(x: T) -> Int32 { return x.get(); }", "return read(Q { n: 0 });"),
    ("closure in a variable", "", "let double = |x: Int32| x * 2; return double(0);"),
    ("closure as an argument", "fn apply(f: Int32 -> Int32) -> Int32 { return f(0); }", "return apply(|x: Int32| x);"),
    ("? on Option", "fn next(o: Option<Int32>) -> Option<Int32> { let v = o?; return Some(v + 1); }", "let Some(n) = next(Some(1)) else { return 1; }; return n - 2;"),
    ("? on Result", "fn next(o: Result<Int32, Int32>) -> Result<Int32, Int32> { let v = o?; return Ok(v + 1); }", "let Ok(n) = next(Ok(1)) else { return 1; }; return n - 2;"),
    ("? returns early", "fn next(o: Result<Int32, Int32>) -> Result<Int32, Int32> { let v = o?; return Ok(v + 1); }", "let Err(n) = next(Err(4)) else { return 1; }; return n - 4;"),
    ("tuple", "", "let (a, b) = (0, 1); return a;"),
    ("array spread", "", "let a = [1, 2]; let b = [...a, 3]; let Some(n) = b[2] else { return 1; }; return n - 3;"),
    ("select", "", "let a = chan<Int32>(); a.send(0); select { recv(a) |> |v| { return 0; }, default => { return 1; } }"),
    ("chan with capacity", "", "let a = chan<Int32>(4); a.send(0); let Some(n) = a.recv() else { return 1; }; return n;"),
    ("try_send", "", "let a = chan<Int32>(); let Some(_) = a.try_send(3) else { return 1; }; let Some(n) = a.recv() else { return 2; }; return n - 3;"),
    ("try_recv", "", "let a = chan<Int32>(); if let Some(n) = a.try_recv() { return 1; } a.send(3); let Some(n) = a.try_recv() else { return 1; }; return n - 3;"),
    ("block comment", "", "/* one /* two */ return 0;"),
    ("doc comment", "/// Explains.\nfn documented() -> Int32 { return 0; }", "return documented();"),
    ("else if", "", "let n = 2; if n == 1 { return 1; } else if n == 2 { return 0; } else { return 1; } return 1;"),
    ("continue", "", "let mut n = 0; let mut odd = 0; while n < 6 { n += 1; if n % 2 == 0 { continue; } odd += 1 } return odd - 3;"),
    ("recursion", "fn fib(n: Int32) -> Int32 { if n < 2 { return n; } return fib(n - 1) + fib(n - 2); }", "return fib(10) - 55;"),
    ("shadowing in a block", "", "let a = 1; if true { let a = 2; } return a - 1;"),
    ("shadowing by merge", "", "let p = P { a: 1, s: \"\" }; let p = { ...p, a: 0 }; return p.a;"),
    ("compound assignment to an element", "", "let mut a = [1, 2]; a[1] += 3; let Some(n) = a[1] else { return 1; }; return n - 5;"),
    ("field assignment", "", "let mut p = P { a: 1, s: \"\" }; p.a = 0; return p.a;"),
    ("nested struct", "struct Q { p: P }", "let q = Q { p: P { a: 0, s: \"\" } }; return q.p.a;"),
    ("nested merge", "struct Q { p: P }", "let q = Q { p: P { a: 1, s: \"\" } }; let n = { ...q, p: { ...q.p, a: 0 } }; return n.p.a;"),
    ("compare text", "", "if \"ab\" == \"ab\" { return 0; } return 1;"),
    ("widening", "", "let a: Int8 = 10; let b: Int32 = 1000; return a + b - 1010;"),
];
