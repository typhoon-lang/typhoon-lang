//! What each function may do, found once all of them are written. Then loops that allocate
//! nothing lose their `rounds`, and small functions lose their safepoint and are put into
//! the loops that call them.
//!
//! emit.rs marks the lines this is about with a comment at their end.

use super::emit::NO_ALLOC;
use super::typeregistry::IrFunction;
use std::collections::{HashMap, HashSet};

/// A function with at most this many lines, those of the functions it calls included, is small.
const SMALL: usize = 60;
/// How many lines other functions may add to one. Each line can take stack.
const ADDED: usize = 300;

pub const TICK: &str = " ;tick";
pub const LOOP: &str = " ;loop";

#[derive(Default, Clone, Copy, PartialEq)]
struct Does {
    allocate: bool,
    /// Marks arrays as shared. Whoever writes to one then copies it first.
    share: bool,
    write: bool,
}

impl Does {
    fn or(self, other: Does) -> Does {
        Does { allocate: self.allocate || other.allocate, share: self.share || other.share, write: self.write || other.write }
    }
}

pub struct Effects {
    does: HashMap<String, Does>,
    pub calls: HashMap<String, HashSet<String>>,
}

impl Effects {
    pub fn of<'f>(functions: impl Iterator<Item = &'f IrFunction>) -> Effects {
        let calls: HashMap<_, _> = functions.map(|f| (f.name.clone(), called_in(f.body.lines()))).collect();
        let mut effects = Effects { does: calls.keys().map(|f| (f.clone(), Does::default())).collect(), calls };
        loop {
            let does: HashMap<_, _> = effects.calls.iter().map(|(f, callees)| (f.clone(), effects.all(callees.iter()))).collect();
            if does == effects.does {
                return effects;
            }
            effects.does = does;
        }
    }

    fn all<'c>(&self, callees: impl Iterator<Item = &'c String>) -> Does {
        callees.map(|name| self.one(name)).fold(Does::default(), Does::or)
    }

    fn one(&self, name: &str) -> Does {
        match name {
            _ if self.does.contains_key(name) => self.does[name],
            "array.share" => Does { share: true, ..Does::default() },
            "array.slot" => Does { write: true, ..Does::default() },
            _ => Does { allocate: !NO_ALLOC.iter().any(|known| format!("@{name}(").starts_with(known)), ..Does::default() },
        }
    }

    pub fn allocates<'c>(&self, callees: impl Iterator<Item = &'c String>) -> bool {
        let does = self.all(callees);
        does.allocate || does.share && does.write
    }

    pub fn reaches_itself(&self, f: &str) -> bool {
        let (mut seen, mut next) = (HashSet::new(), vec![f]);
        while let Some(g) = next.pop() {
            for callee in self.calls.get(g).into_iter().flatten() {
                if callee == f {
                    return true;
                }
                if seen.insert(callee) {
                    next.push(callee);
                }
            }
        }
        false
    }
}

/// The names of the functions that are called in this code, except to free memory.
pub fn called_in<'l>(lines: impl Iterator<Item = &'l str>) -> HashSet<String> {
    lines.filter(|line| !line.contains(" ;r")).filter_map(callee).map(str::to_string).collect()
}

fn callee(line: &str) -> Option<&str> {
    Some(line.split_once("call ")?.1.split_once('@')?.1.split_once('(')?.0.trim())
}

/// The mark of the lines that free the memory of loop `id`.
pub fn rounds_mark(id: usize) -> String {
    format!(" ;r{id}.")
}

/// Written after the loop: what is called in it.
pub fn rounds_note(id: usize, callees: &HashSet<String>) -> String {
    let mut callees: Vec<_> = callees.iter().map(String::as_str).collect();
    callees.sort_unstable();
    format!("  ;rounds {id} {}", callees.join(" "))
}

pub fn drop_idle_rounds(functions: &mut [IrFunction], effects: &Effects) {
    for f in functions {
        let idle: Vec<String> = f.body.lines()
            .filter_map(|line| line.strip_prefix("  ;rounds "))
            .filter_map(|note| {
                let mut words = note.split(' ').map(str::to_string);
                let id = words.next()?.parse().ok()?;
                let callees: Vec<String> = words.filter(|name| !name.is_empty()).collect();
                (!effects.allocates(callees.iter())).then(|| rounds_mark(id))
            })
            .collect();
        keep_lines(f, |line| !idle.iter().any(|mark| line.ends_with(mark.as_str())));
    }
}

fn keep_lines(f: &mut IrFunction, keep: impl Fn(&str) -> bool) {
    f.body = f.body.lines().filter(|line| keep(line)).collect::<Vec<_>>().join("\n");
}

/// Goes back to a label that came before.
fn has_loop(body: &str) -> bool {
    let mut seen = HashSet::new();
    body.lines().any(|line| {
        if let Some((label, _)) = line.split_once(':').filter(|_| !line.starts_with([' ', ';'])) {
            seen.insert(label);
        }
        line.trim_start().starts_with("br ")
            && line.split("label %").skip(1).any(|to| seen.contains(to.split([',', ' ']).next().unwrap()))
    })
}

fn size(f: &IrFunction) -> usize {
    f.body.lines().filter(|line| !line.trim_start().starts_with(';') && !line.ends_with(TICK)).count()
}

pub fn put_small_into_loops(functions: &mut [IrFunction], effects: &Effects) {
    let mut small: HashMap<String, usize> = HashMap::new();
    loop {
        let more: Vec<_> = functions.iter()
            .filter(|f| !small.contains_key(&f.name) && !has_loop(&f.body))
            .filter_map(|f| {
                let inner = f.body.lines().filter_map(callee).filter(|name| effects.calls.contains_key(*name));
                let inner = inner.map(|name| small.get(name)).sum::<Option<usize>>()?;
                Some((f.name.clone(), size(f) + inner)).filter(|(_, size)| *size <= SMALL)
            })
            .collect();
        if more.is_empty() {
            break;
        }
        small.extend(more);
    }
    for f in functions {
        let is_small = small.contains_key(&f.name);
        if is_small {
            keep_lines(f, |line| !line.ends_with(TICK));
        }
        let mut added = 0;
        let body = f.body.lines().map(|line| {
            let Some(size) = callee(line).and_then(|name| small.get(name)) else { return line.to_string() };
            let call = line.strip_suffix(LOOP);
            if (call.is_none() && !is_small) || added + size > ADDED {
                return line.to_string();
            }
            added += size;
            format!("{} alwaysinline", call.unwrap_or(line))
        });
        f.body = body.collect::<Vec<_>>().join("\n");
    }
}
