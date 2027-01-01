//! typhoon-fuzz [combine | mutate [SEED]] [--update]
//!
//! combine  Writes every value form in every place a value can go, every form
//!          inside every other, and every pattern in every kind of match. Each
//!          program is compiled and run, and its result compared with the one
//!          computed in grammar.rs.
//! mutate   Damages real programs token by token. The compiler may reject them,
//!          but it must not panic or hang.
//!
//! Failures that are already known are listed in known.txt. A new failure fails
//! the run, and so does a listed one that now works, so the list stays true.

mod grammar;

use grammar::*;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use typhoon_compiler::codegen::Codegen;
use typhoon_compiler::driver::compile_project;
use typhoon_compiler::expand::expand;
use typhoon_compiler::lexer::Lexer;
use typhoon_compiler::liveness::LiveAnalyzer;
use typhoon_compiler::type_inference::TypeChecker;

const KNOWN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/known.txt");
const SAMPLES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../correctness/samples");
const BATCH: usize = 60;

/// One program fragment: its own declarations, and a function body that returns
/// 0 when the result is right. `$N` is replaced by a number unique to the case.
#[derive(Clone)]
struct Case {
    id: String,
    decls: String,
    body: String,
}

fn fill(text: &str, holes: &[(&str, &str)]) -> String {
    holes.iter().fold(text.to_string(), |t, (k, v)| t.replace(k, v))
}

fn value_case(id: String, ctx: &Context, ty: Ty, expr: &str, val: &Val) -> Case {
    let vars: String = VARS.iter().filter(|(name, _)| expr.contains(name)).map(|(_, decl)| format!("{decl}\n")).collect();
    let holes = [("$V", vars.as_str()), ("$E", expr), ("$T", ty.name()), ("$L", ty.lit().0)];
    Case {
        id,
        decls: fill(ctx.decls, &holes),
        body: format!("{}\n{}return 0;", fill(ctx.body, &holes), ty.check(val)),
    }
}

/// `form` with `inner` in hole `at` and plain values in the others.
fn nest(form: &Form, at: usize, inner: Option<&Form>) -> Option<(String, Val)> {
    let (mut src, mut vals) = (form.src.to_string(), Vec::new());
    for (i, ty) in form.holes.iter().enumerate() {
        let (s, v) = match inner {
            Some(f) if i == at => nest(f, 0, None)?,
            _ => (ty.lit().0.to_string(), ty.lit().1),
        };
        src = src.replace(&format!("${i}"), &s);
        vals.push(v);
    }
    Some((src, (form.eval)(&vals)?))
}

/// Each piece of syntax alone.
fn singles() -> Vec<Case> {
    let mut out = Vec::new();
    for f in &forms() {
        let (src, val) = nest(f, 0, None).expect("a form must have a value on its own");
        out.push(value_case(format!("value: {}", f.name), &CONTEXTS[0], f.out, &src, &val));
    }
    for c in CONTEXTS {
        let ty = c.only.unwrap_or(Ty::I32);
        let (src, val) = ("7", Val::Int(7));
        let (src, val) = if ty == Ty::I32 { (src, val) } else { ty.lit() };
        out.push(value_case(format!("place: {}", c.name), c, ty, src, &val));
    }
    for (name, decls, body) in FEATURES {
        out.push(Case { id: format!("feature: {name}"), decls: decls.to_string(), body: body.to_string() });
    }
    for t in nested_types() {
        out.push(Case { id: format!("type: {t}"), decls: format!("fn takes$N(x: {t}) -> Int32 {{ return 0; }}"), body: "return 0;".into() });
    }
    out
}

/// Pairs, leaving out syntax that does not even work alone.
fn pairs(broken: &BTreeSet<String>) -> Vec<Case> {
    let mut out = Vec::new();
    let all = forms();
    let forms: Vec<&Form> = all.iter().filter(|f| !broken.contains(&format!("value: {}", f.name))).collect();
    let places = CONTEXTS.iter().filter(|c| !broken.contains(&format!("place: {}", c.name)));
    for c in places {
        for f in forms.iter().filter(|f| c.only.map_or(true, |t| t == f.out)) {
            let (src, val) = nest(f, 0, None).unwrap();
            out.push(value_case(format!("{} | {}", c.name, f.name), c, f.out, &src, &val));
        }
    }
    for f in &forms {
        for at in 0..f.holes.len() {
            for g in forms.iter().filter(|g| g.out == f.holes[at]) {
                // Both would use, and so move, the same variable.
                let vars = |f: &Form| ["vs", "vp", "va", "vo"].into_iter().find(|v| f.src.contains(v));
                if vars(f).is_some() && vars(f) == vars(g) {
                    continue;
                }
                if let Some((src, val)) = nest(f, at, Some(g)) {
                    out.push(value_case(format!("{} | hole {} | {}", f.name, at + 1, g.name), &CONTEXTS[0], f.out, &src, &val));
                }
            }
        }
    }
    for p in patterns() {
        let good = if p.binds { "if x == 5 { r = 1; }" } else { "r = 1;" };
        let uses = |how: &str, decls: String, body: String| Case { id: format!("{how} | pattern {}", p.name), decls, body };
        let want = p.hit as i32;
        let (ty, pat, val) = (&p.ty, &p.pat, &p.val);
        let end = format!("return r - {want};");
        out.push(uses("match", String::new(), format!("let m: {ty} = {val}; let mut r = 0; match m {{ {pat} => {{ {good} }} _ => {{}} }} {end}")));
        out.push(uses("if let", String::new(), format!("let m: {ty} = {val}; let mut r = 0; if let {pat} = m {{ {good} }} {end}")));
        out.push(uses("let else", format!("fn h$N(m: {ty}) -> Int32 {{ let mut r = 0; let {pat} = m else {{ return 0; }}; {good} return r; }}"), format!("return h$N({val}) - {want};")));
    }
    out
}

fn program(cases: &[&Case]) -> String {
    let (mut decls, mut calls) = (String::from(DECLS), String::new());
    for (i, c) in cases.iter().enumerate() {
        let n = i.to_string();
        decls += &fill(&format!("{}\nfn case$N() -> Int32 {{\n{}\n}}\n", c.decls, c.body), &[("$N", &n)]);
        calls += &format!("if first <= {n} as Int64 {{ out.printf(\"%d %d\\n\", {n} as Int64, case{n}() as Int64, 0 as Int64, 0 as Int64); out.flush(); }}\n");
    }
    format!("{decls}fn main() -> Int32 {{ let out = Stdout{{}}\nlet input = Stdin{{}}\nlet line = input.read_line()\nlet mut first = line.parse_int()\n{calls}return 0; }}\n")
}

thread_local! {
    static PANIC: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static COMPILING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The compiler as a library: `Err` is why it did not produce a program.
fn compile(file: &Path) -> Result<(), String> {
    let run = || {
        let (mut module, names) = compile_project(file)
            .map_err(|e| e.into_iter().map(|e| e.message).collect::<Vec<_>>().join("; "))?;
        let module = expand(&mut module).map_err(|e| format!("{e:?}"))?;
        let mut checker = TypeChecker::new();
        checker.check_module(&module).map_err(|e| format!("{e:?}"))?;
        let mut live = LiveAnalyzer::with_types(checker.types());
        let drops = live.analyze_module(&module).map_err(|e| e.join("; "))?;
        Codegen::lower_module(&module, checker.types(), &checker.specializations, drops, &names, &checker.registry.enum_variants).to_llvm_ir();
        Ok(())
    };
    COMPILING.set(true);
    let result = catch_unwind(AssertUnwindSafe(run));
    COMPILING.set(false);
    result.unwrap_or_else(|_| Err(format!("PANIC {}", PANIC.with(|p| p.borrow().clone()))))
}

/// Runs `job` on every index with one worker per performance core or so.
fn parallel(n: usize, job: impl Fn(usize, usize) + Sync) {
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, |n| (n.get() * 2 / 3).max(2));
    std::thread::scope(|s| {
        for w in 0..workers {
            let (next, job) = (&next, &job);
            // The parser recurses once per nesting level.
            std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(s, move || loop {
                let i = next.fetch_add(1, SeqCst);
                if i >= n {
                    break;
                }
                job(w, i);
            }).unwrap();
        }
    });
}

/// Builds and runs `cases` as one program. Clang names no case, so if it
/// refuses the program, the batch is halved until the case at fault is alone.
/// If the program stops early, the case at fault is the one after the last that
/// reported, and the ones after it run again without it.
fn run_batch(dir: &Path, name: &str, mut cases: &[&Case], failed: &Mutex<BTreeMap<String, String>>) {
    let file = dir.join(format!("{name}.ty"));
    let bin = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&file, program(cases)).unwrap();
    let tyc = std::env::current_exe().unwrap().with_file_name(format!("tyc{}", std::env::consts::EXE_SUFFIX));
    let built = Command::new(tyc).arg("build").arg(&file).arg(&bin).output().expect("build tyc first: cargo build");
    if !built.status.success() {
        if cases.len() > 1 {
            let (a, b) = cases.split_at(cases.len() / 2);
            run_batch(dir, &format!("{name}a"), a, failed);
            return run_batch(dir, &format!("{name}b"), b, failed);
        }
        let log = String::from_utf8_lossy(&built.stderr).into_owned();
        let line = log.lines().find(|l| l.contains("error:") && !l.contains("linker command")).unwrap_or("build failed");
        failed.lock().unwrap().insert(cases[0].id.clone(), format!("clang: {}", line.split("error:").last().unwrap().trim()));
        return;
    }
    let all = cases.len();
    while !cases.is_empty() {
        let first = all - cases.len();
        let (seen, status) = run_limited(&bin, first);
        for (line, c) in seen.iter().zip(cases) {
            if !line.ends_with(" 0") {
                failed.lock().unwrap().insert(c.id.clone(), "wrong value".into());
            }
        }
        cases = &cases[seen.len()..];
        if let Some((culprit, rest)) = cases.split_first() {
            failed.lock().unwrap().insert(culprit.id.clone(), format!("the program stopped: {status}"));
            cases = rest;
        }
    }
    let _ = std::fs::remove_file(&bin);
}

/// Runs the program from case `first`. The lines it printed, and how it ended.
fn run_limited(bin: &Path, first: usize) -> (Vec<String>, String) {
    let out = bin.with_extension("txt");
    let mut child = Command::new(bin).stdin(Stdio::piped()).stdout(std::fs::File::create(&out).unwrap()).stderr(Stdio::null()).spawn().unwrap();
    let _ = writeln!(child.stdin.take().unwrap(), "{first}");
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s.to_string();
        }
        if start.elapsed() > Duration::from_secs(10) {
            child.kill().unwrap();
            child.wait().unwrap();
            break "did not finish".into();
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    (std::fs::read_to_string(out).unwrap().lines().map(String::from).collect(), status)
}

fn run_cases(dir: &Path, cases: &[Case]) -> BTreeMap<String, String> {
    let failed = Mutex::new(BTreeMap::new());
    let good = Mutex::new(BTreeSet::new());
    parallel(cases.len(), |w, i| {
        let file = dir.join(format!("front{w}.ty"));
        std::fs::write(&file, program(&[&cases[i]])).unwrap();
        match compile(&file) {
            Ok(()) => drop(good.lock().unwrap().insert(i)),
            Err(why) => drop(failed.lock().unwrap().insert(cases[i].id.clone(), format!("rejected: {why}"))),
        }
    });
    let good: Vec<&Case> = good.into_inner().unwrap().into_iter().map(|i| &cases[i]).collect();
    let batches: Vec<&[&Case]> = good.chunks(BATCH).collect();
    parallel(batches.len(), |_, i| run_batch(dir, &format!("batch{i}"), batches[i], &failed));
    failed.into_inner().unwrap()
}

fn combine(dir: &Path) -> (usize, BTreeMap<String, String>) {
    let singles = singles();
    let mut failed = run_cases(dir, &singles);
    let pairs = pairs(&failed.keys().cloned().collect());
    println!("{} pieces of syntax alone: {} fail. {} combinations of the rest.", singles.len(), failed.len(), pairs.len());
    let mut ids = HashSet::new();
    singles.iter().chain(&pairs).for_each(|c| assert!(ids.insert(&c.id), "two cases are called {}", c.id));
    failed.extend(run_cases(dir, &pairs));
    (singles.len() + pairs.len(), failed)
}

fn mutate(dir: &Path, seed: u64) -> (usize, BTreeMap<String, String>) {
    let mut corpus: Vec<Vec<String>> = Vec::new();
    for d in std::fs::read_dir(SAMPLES).unwrap() {
        if let Ok(text) = std::fs::read_to_string(d.unwrap().path().join("main.ty")) {
            corpus.push(tokens(&text));
        }
    }
    corpus.extend(FEATURES.iter().map(|(_, d, b)| tokens(&format!("{DECLS}{d}\nfn main() -> Int32 {{ {b} }}"))));
    corpus.sort();
    let words: Vec<String> = corpus.concat().into_iter().chain(["99999999999999999999", "&&", "select", "unsafe", "\"", "'", "é", "..", "0.", ">>"].map(String::from))
        .collect::<BTreeSet<_>>().into_iter().collect();
    let failed = Mutex::new(BTreeMap::new());
    const N: usize = 60_000;
    let accepted = AtomicUsize::new(0);
    let busy: Vec<Mutex<Option<Instant>>> = (0..64).map(|_| Mutex::new(None)).collect();
    let finished = AtomicUsize::new(0);
    std::thread::scope(|s| {
        s.spawn(|| while finished.load(SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(200));
            for (w, b) in busy.iter().enumerate() {
                if b.lock().unwrap().is_some_and(|t| t.elapsed() > Duration::from_secs(20)) {
                    println!("NEW  the compiler hangs on {}", dir.join(format!("front{w}.ty")).display());
                    std::process::exit(1);
                }
            }
        });
        // Without this, a bug in the fuzzer itself would leave the watcher waiting.
        let result = catch_unwind(AssertUnwindSafe(|| parallel(N, |w, i| {
            let mut s = (seed.wrapping_mul(0x9E3779B97F4A7C15) ^ (i as u64).wrapping_mul(0xD1B54A32D192ED03)) | 1;
            let mut rnd = |n: usize| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s % n as u64) as usize
            };
            let mut t = corpus[rnd(corpus.len())].clone();
            for _ in 0..1 + rnd(4) {
                if t.is_empty() {
                    break;
                }
                let at = rnd(t.len());
                match rnd(6) {
                    0 => drop(t.remove(at)),
                    1 => t.insert(at, t[at].clone()),
                    2 => { let to = rnd(t.len()); t.swap(at, to) }
                    3 => t[at] = words[rnd(words.len())].clone(),
                    4 => t.insert(at, words[rnd(words.len())].clone()),
                    _ => t.truncate(at + 1),
                }
            }
            let file = dir.join(format!("front{w}.ty"));
            std::fs::write(&file, t.join(" ")).unwrap();
            *busy[w].lock().unwrap() = Some(Instant::now());
            let result = compile(&file);
            if result.is_ok() {
                accepted.fetch_add(1, SeqCst);
            }
            if let Err(why) = result {
                if let Some(at) = why.strip_prefix("PANIC ") {
                    let keep = dir.join(format!("panic{i}.ty"));
                    std::fs::copy(&file, &keep).unwrap();
                    failed.lock().unwrap().entry(format!("panic in {at}")).or_insert(keep.display().to_string());
                }
            }
            *busy[w].lock().unwrap() = None;
        })));
        finished.store(1, SeqCst);
        result.unwrap_or_else(|e| std::panic::resume_unwind(e));
    });
    println!("{} damaged programs still compile", accepted.into_inner());
    (N, failed.into_inner().unwrap())
}

/// Source text of each token, so that joining them with spaces is a program.
fn tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    Lexer::new(text.to_string()).tokenize().iter()
        .map(|t| chars[t.span.start.min(chars.len())..t.span.end.min(chars.len())].iter().collect::<String>())
        .filter(|t| !t.is_empty()).collect()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let update = args.iter().any(|a| a == "--update");
    let words: Vec<&String> = args.iter().filter(|a| *a != "--update").collect();
    let mode = words.first().map_or("combine", |s| s.as_str());
    std::panic::set_hook(Box::new(|info| {
        // No line number: it changes with every edit. No values from the program.
        let file = info.location().map_or("?", |l| l.file()).replace('\\', "/");
        let text = info.payload().downcast_ref::<String>().cloned().or(info.payload().downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
        let text: String = text.lines().next().unwrap_or("").split(['"', '`']).step_by(2).collect::<Vec<_>>().join("…");
        let text: String = text.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
        PANIC.with(|p| *p.borrow_mut() = format!("{}: {text}", file.rsplit("src/").next().unwrap()));
        if !COMPILING.get() {
            eprintln!("{info}");
        }
    }));
    let dir: PathBuf = std::env::temp_dir().join(format!("typhoon-fuzz-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let start = Instant::now();
    let (total, failed) = match mode {
        "combine" => combine(&dir),
        "mutate" => {
            let seed = words.get(1).map_or(1, |s| s.parse().expect("SEED is a number"));
            println!("seed {seed}");
            mutate(&dir, seed)
        }
        _ => panic!("typhoon-fuzz [combine | mutate [SEED]] [--update]"),
    };

    let text = std::fs::read_to_string(KNOWN).unwrap_or_default();
    let mine = |id: &str| id.starts_with("panic in ") == (mode == "mutate");
    let known: BTreeSet<&str> = text.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split(" => ").next()).filter(|l| !l.is_empty()).collect();
    let new: Vec<_> = failed.iter().filter(|(id, _)| !known.contains(id.as_str())).collect();
    // A random run may simply not meet a known panic.
    let fixed: Vec<_> = known.iter().filter(|id| mode == "combine" && mine(id) && !failed.contains_key(**id)).collect();
    println!("{total} programs in {:.0} s: {} fail, {} of them new.", start.elapsed().as_secs_f64(), failed.len(), new.len());
    if update {
        let mut all: BTreeMap<String, String> = text.lines().filter_map(|l| l.split_once(" => "))
            .filter(|(id, _)| !mine(id) || mode == "mutate").map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let short = |w: &String| match mode {
            "mutate" => "the compiler crashes".to_string(),
            // Leave out positions and file names: they change with every edit.
            _ => w.split(", context:").next().unwrap().split(" [span").next().unwrap().split(".ty:").last().unwrap().chars().take(160).collect(),
        };
        all.extend(failed.iter().map(|(id, why)| (id.clone(), short(why))));
        let head: String = text.lines().take_while(|l| l.starts_with('#')).map(|l| format!("{l}\n")).collect();
        std::fs::write(KNOWN, head + &all.iter().map(|(a, b)| format!("{a} => {b}\n")).collect::<String>()).unwrap();
    } else {
        new.iter().for_each(|(id, why)| println!("NEW    {id}\n         {why}"));
        fixed.iter().for_each(|id| println!("FIXED  {id}\n         remove it from known.txt"));
    }
    if update || new.is_empty() && fixed.is_empty() {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    println!("programs are in {}", dir.display());
    std::process::exit(1);
}
