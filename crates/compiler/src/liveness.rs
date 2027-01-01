//! Who owns what. A `Buf`, socket, listener or file, and a value that holds one,
//! has a single owner. Everything else is a plain value: copied, never moved.
use crate::ast::*;
use crate::free_names::free_names;
use crate::span::Span;
use crate::type_inference::InferType;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// What the code generator needs to free the memory of loops and recursion.
#[derive(Clone, Debug, Default)]
pub struct Ownership {
    /// For the body of each loop: the variables from outside that no round can change, not
    /// even through a method. "" is the array that `for` goes through.
    pub steady: HashMap<NodeId, HashSet<String>>,
    /// For each function: whether a parameter is owned, so that methods can change it.
    pub owned_params: HashMap<String, Vec<bool>>,
    /// For the body of each `conc`: the parts of each variable from outside that it names,
    /// as `h.read`. Another task may have the rest.
    pub named: HashMap<NodeId, BTreeSet<String>>,
}

type Checked = Result<(), String>;

/// A variable, or a part of it: `h.read`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    var: u32,
    part: String,
}

/// Where and how something went away.
#[derive(Clone, Debug, PartialEq)]
struct Gone {
    at: Span,
    /// "given away", or "finished by `close`".
    how: String,
    /// The function that did it, and the line in it.
    inside: Option<(String, usize)>,
}

const RETURNED: &str = "returned";

impl Gone {
    fn given(at: Span) -> Self {
        Self { at, how: "given away".to_string(), inside: None }
    }

    /// What a call of `func` at `at` does, when this is what its body does.
    fn through(&self, func: &str, at: Span) -> Self {
        // The line in `func` is a call of another function.
        if let Some((other, _)) = &self.inside {
            let verb = self.how.split(" by ").next().unwrap_or_default();
            return Self { at, how: format!("{verb} by `{other}`"), inside: Some((plain(func).to_string(), self.at.line as usize)) };
        }
        // Only the library calls the functions that finish something.
        if self.how == "finished" {
            return Self { at, how: format!("finished by `{}`", plain(func)), inside: None };
        }
        Self { at, how: self.how.clone(), inside: Some((plain(func).to_string(), self.at.line as usize)) }
    }

    fn advice(&self) -> String {
        match &self.inside {
            Some((func, _)) if self.how == RETURNED => format!(": use what `{func}` returned"),
            _ => String::new(),
        }
    }

    /// The same without where it was called.
    fn way(&self) -> String {
        match &self.inside {
            Some((func, _)) if self.how == RETURNED => format!("returned by `{func}`"),
            Some((func, line)) => format!("{} in `{}` (line {})", self.how, func, line),
            None => self.how.clone(),
        }
    }

    fn show(&self) -> String {
        match &self.inside {
            Some((func, _)) if self.how == RETURNED => format!("returned by `{}` on line {}", func, self.at.line),
            Some((func, line)) => format!("{} in `{}` (line {}), called on line {}", self.how, func, line, self.at.line),
            None => format!("{} on line {}", self.how, self.at.line),
        }
    }
}

/// The parts of a value that go away, "" for the whole.
type Parts = BTreeMap<String, Gone>;

/// A name in an expression that is not evaluated to the end: what goes away then, and
/// how often it had been assigned to.
type Waiting = (Place, Parts, Option<u32>, Span);

#[derive(Clone, Debug, Default)]
struct Binding {
    /// Two variables may have the same name, never the same id.
    id: u32,
    name: String,
    mutable: bool,
    owned: bool,
    /// The parts that are gone; "" is the whole.
    moved: Parts,
    /// How often it was assigned to.
    changes: u32,
    /// A name a pattern gave to a part of another variable: taking it takes that part.
    view: Option<Place>,
    /// What it looked at was replaced here.
    stale: Option<Span>,
}

/// What we know at one point of the program.
#[derive(Clone, Debug, Default)]
struct State {
    scopes: Vec<Vec<Binding>>,
    /// The program never gets here.
    dead: bool,
}

pub struct LiveAnalyzer<'a> {
    types: Option<&'a HashMap<NodeId, InferType>>,
    state: State,
    next_id: u32,
    owned: HashSet<String>,
    /// For each function and parameter: the parts it takes. It only uses the others.
    takes: HashMap<String, Vec<Parts>>,
    params: Vec<u32>,
    param_takes: Vec<Parts>,
    /// How many of them are what a closure captured.
    captures: usize,
    /// The fields of each struct, and whether they are owned.
    fields: HashMap<String, Vec<(String, bool)>>,
    breaks: Vec<State>,
    continues: Vec<State>,
    /// Arrays that a `for` is going through.
    walked: Vec<Place>,
    /// In a task: the parts of what it captured that its body names, and whether they are owned.
    named: Vec<(Place, bool)>,
    /// What would have taken one value out of an array.
    from_array: Option<Gone>,
    in_task: bool,
    /// `None` in a generic function: its types are not known.
    steady: Option<HashMap<NodeId, HashSet<String>>>,
    found: Ownership,
}

const OWNED: [&str; 6] = ["Buf", "Socket", "Listener", "ReadSocket", "WriteSocket", "File"];
/// In the path of a place: one of the values in an array.
const ELEMENT: &str = "[]";
/// What a variant holds, whichever it is: `Ok(a) | Err(a)` names one thing.
const PAYLOAD: &str = "()";

impl<'a> LiveAnalyzer<'a> {
    pub fn with_types(types: &'a HashMap<NodeId, InferType>) -> Self {
        Self { types: Some(types), ..Self::new() }
    }

    pub fn new() -> Self {
        Self {
            types: None,
            state: State::default(),
            next_id: 0,
            owned: OWNED.iter().map(|n| n.to_string()).collect(),
            takes: HashMap::new(),
            params: vec![],
            param_takes: vec![],
            captures: 0,
            fields: HashMap::new(),
            breaks: vec![],
            continues: vec![],
            walked: vec![],
            named: vec![],
            from_array: None,
            in_task: false,
            steady: None,
            found: Ownership::default(),
        }
    }

    pub fn analyze_module(&mut self, module: &Module) -> Result<&Ownership, Vec<String>> {
        self.find_owned_types(module);
        for decl in &module.declarations {
            match &decl.node {
                DeclarationKind::Function { name, params, .. } => {
                    self.takes.insert(name.name.clone(), vec![Parts::new(); params.len()]);
                }
                DeclarationKind::Struct { name, fields, .. } => {
                    let fields = fields.iter().map(|(field, ty)| (field.name.clone(), self.owned_type(ty)));
                    self.fields.insert(name.name.clone(), fields.collect());
                }
                _ => {}
            }
        }
        // A function takes what its body takes, perhaps through another function.
        loop {
            let mut errors = vec![];
            let before = self.takes.clone();
            for decl in &module.declarations {
                let DeclarationKind::Function { name, params, body, generics, .. } = &decl.node else { continue };
                self.in_task = false;
                self.steady = generics.is_empty().then(HashMap::new);
                self.state = State { scopes: vec![vec![]], dead: false };
                self.param_takes = vec![Parts::new(); params.len()];
                // See expand.rs: the captures of a closure are its first parameters.
                let captures = name.name.strip_prefix("closure$_").and_then(|rest| rest.split_once("$_"));
                self.captures = captures.map_or(0, |(_, count)| count.parse().expect("a number"));
                self.params.clear();
                for p in params {
                    let owned = self.owned_type(&p.type_annotation);
                    let id = self.add(&p.name.name, false, owned, None);
                    self.params.push(id);
                }
                let checked = self.block(body, true);
                if let Some(steady) = self.steady.take() {
                    self.found.steady.extend(steady);
                    let owned = params.iter().map(|p| self.owned_type(&p.type_annotation)).collect();
                    self.found.owned_params.insert(name.name.clone(), owned);
                }
                if let Err(e) = checked {
                    errors.push(e);
                    (self.breaks, self.continues, self.walked) = (vec![], vec![], vec![]);
                }
                let known = self.takes.get_mut(&name.name).expect("listed above");
                for (known, found) in known.iter_mut().zip(&self.param_takes) {
                    for (part, gone) in found {
                        known.entry(part.clone()).or_insert_with(|| gone.clone());
                    }
                }
            }
            if self.takes == before {
                return if errors.is_empty() { Ok(&self.found) } else { Err(errors) };
            }
        }
    }

    // ── types ────────────────────────────────────────────────────────────────

    fn find_owned_types(&mut self, module: &Module) {
        loop {
            let before = self.owned.len();
            for decl in &module.declarations {
                let (name, held): (_, Vec<&Type>) = match &decl.node {
                    DeclarationKind::Struct { name, fields, .. } => (name, fields.iter().map(|(_, t)| t).collect()),
                    DeclarationKind::Enum { name, variants, .. } => {
                        let held = variants.iter().flat_map(|v| match v.node.payload.as_ref().map(|p| &p.node) {
                            Some(EnumVariantPayloadKind::Tuple(types)) => types.iter().collect(),
                            Some(EnumVariantPayloadKind::Unit(ty)) => vec![ty],
                            Some(EnumVariantPayloadKind::Struct(fields)) => fields.iter().map(|(_, t)| t).collect(),
                            None => vec![],
                        });
                        (name, held.collect())
                    }
                    _ => continue,
                };
                if held.iter().any(|ty| self.owned_type(ty)) {
                    self.owned.insert(name.name.clone());
                }
            }
            if self.owned.len() == before {
                return;
            }
        }
    }

    fn owned_type(&self, ty: &Type) -> bool {
        !matches!(ty.node.name.as_str(), "Ref" | "ref" | "Chan" | "chan")
            && (self.owned.contains(&ty.node.name) || ty.node.generic_args.iter().any(|a| self.owned_type(a)))
    }

    fn owned_infer(&self, ty: &InferType) -> bool {
        match ty {
            InferType::Con(name) => self.owned.contains(name),
            InferType::App(name, args) => {
                !matches!(name.as_str(), "Ref" | "Chan")
                    && (self.owned.contains(name) || args.iter().any(|a| self.owned_infer(a)))
            }
            _ => false,
        }
    }

    fn type_of(&self, id: NodeId) -> Option<&InferType> {
        self.types.and_then(|types| types.get(&id))
    }

    fn is_owned(&self, expr: &Expression) -> bool {
        match &expr.node {
            ExpressionKind::Identifier(id) => self.find(&id.name).is_some_and(|b| b.owned),
            _ => self.type_of(expr.id).is_some_and(|ty| self.owned_infer(ty)),
        }
    }

    // ── variables ────────────────────────────────────────────────────────────

    fn add(&mut self, name: &str, mutable: bool, owned: bool, view: Option<Place>) -> u32 {
        self.next_id += 1;
        let binding = Binding { id: self.next_id, name: name.to_string(), mutable, owned, view, ..Default::default() };
        self.state.scopes.last_mut().expect("a scope").push(binding);
        self.next_id
    }

    fn find(&self, name: &str) -> Option<&Binding> {
        self.state.scopes.iter().rev().flat_map(|s| s.iter().rev()).find(|b| b.name == name)
    }

    fn by_id(&self, id: u32) -> Option<&Binding> {
        self.state.scopes.iter().flatten().find(|b| b.id == id)
    }

    fn by_id_mut(&mut self, id: u32) -> Option<&mut Binding> {
        self.state.scopes.iter_mut().flatten().find(|b| b.id == id)
    }

    /// The variable and part that `expr` names, if it names one.
    fn place(&self, expr: &Expression) -> Option<Place> {
        let (base, part) = match &expr.node {
            ExpressionKind::Identifier(id) => {
                let b = self.find(&id.name)?;
                return Some(b.view.clone().unwrap_or(Place { var: b.id, part: String::new() }));
            }
            ExpressionKind::FieldAccess { base, field } => (base, field.name.as_str()),
            ExpressionKind::IndexAccess { base, .. } => (base, ELEMENT),
            _ => return None,
        };
        let base = self.place(base)?;
        Some(Place { part: join_path(&base.part, part), ..base })
    }

    /// The place as the program would write it.
    fn show(&self, place: &Place) -> String {
        let name = self.by_id(place.var).map_or("", |b| b.name.as_str());
        let fields = place.part.split('.').map(plain).take_while(|p| p.starts_with(|c: char| c.is_lowercase() || c == '_'));
        fields.fold(plain(name).to_string(), |all, field| format!("{all}.{field}"))
    }

    /// `place` must still be here, whole.
    fn check_here(&self, place: &Place, at: Span) -> Checked {
        let Some(binding) = self.by_id(place.var) else { return Ok(()) };
        if let Some(line) = binding.stale.map(|s| s.line) {
            return Err(format!(
                "what `{}` looked at was replaced on line {} [span {}]",
                self.show(place), line, format_span(at)
            ));
        }
        match binding.moved.iter().find(|(gone, _)| overlap(gone, &place.part)) {
            Some((part, gone)) => {
                Err(format!(
                    "`{}` was {} and cannot be used again{} [span {}]",
                    self.show(&Place { var: place.var, part: part.clone() }), gone.show(), gone.advice(), format_span(at)
                ))
            }
            None => Ok(()),
        }
    }

    /// Like `check_here`, with the name that the program uses for it.
    fn check_named(&self, expr: &Expression, place: &Place) -> Checked {
        self.check_here(place, expr.span).map_err(|error| {
            let ExpressionKind::Identifier(id) = &expr.node else { return error };
            let looks = self.find(&id.name).is_some_and(|b| b.view.is_some());
            match error.strip_prefix('`').and_then(|e| e.split_once('`')) {
                Some((_, rest)) if looks => format!("`{}`{}", plain(&id.name), rest),
                _ => error,
            }
        })
    }

    fn take(&mut self, place: &Place, at: Span) -> Checked {
        self.take_as(place, Gone::given(at))
    }

    fn take_as(&mut self, place: &Place, gone: Gone) -> Checked {
        let at = gone.at;
        self.check_here(place, at)?;
        if place.part.split('.').any(|part| part == ELEMENT) {
            self.from_array = Some(gone);
            return Err(format!(
                "one value cannot leave the array `{}`: take them all with `for` [span {}]",
                self.show(place), format_span(at)
            ));
        }
        if let Some(i) = self.params.iter().position(|id| *id == place.var) {
            if i < self.captures {
                return Err(format!(
                    "a closure can run more than once, so it cannot give away `{}` [span {}]",
                    self.show(place), format_span(at)
                ));
            }
            self.param_takes[i].entry(place.part.clone()).or_insert_with(|| gone.clone());
        }
        if let Some(binding) = self.by_id_mut(place.var) {
            binding.moved.insert(place.part.clone(), gone);
        }
        Ok(())
    }

    /// Scope 0 of a task holds what it captured.
    fn note(&mut self, place: &Place, owned: bool) {
        if self.state.scopes[0].iter().any(|b| b.id == place.var) {
            self.named.push((place.clone(), owned));
        }
    }

    // ── expressions ──────────────────────────────────────────────────────────

    /// `take`: whether what is around `expr` keeps the value.
    fn expr(&mut self, expr: &Expression, take: bool) -> Checked {
        if let Some(place) = self.place(expr) {
            self.indexes(expr)?;
            let owned = self.is_owned(expr);
            self.note(&place, owned);
            if !owned {
                return self.check_here(&place, expr.span);
            }
            self.check_named(expr, &place)?;
            return if take { self.take(&place, expr.span) } else { Ok(()) };
        }
        match &expr.node {
            // expand.rs leaves no closures.
            ExpressionKind::Identifier(_) | ExpressionKind::Placeholder(_) | ExpressionKind::Closure { .. } => Ok(()),
            ExpressionKind::Literal(lit) => match &lit.kind {
                LiteralKind::Array(items) => self.keep(vec![], items.iter().collect()),
                _ => Ok(()),
            },
            ExpressionKind::Block(block) => self.block(block, take),
            ExpressionKind::StructInit { fields, .. } => self.keep(vec![], fields.iter().map(|(_, e)| e).collect()),
            ExpressionKind::MergeExpression { base, fields } => {
                let first = self.merge_base(base.as_deref(), fields)?;
                self.keep(first, fields.iter().map(|(_, e)| e).collect())
            }
            ExpressionKind::Call { func, args } => self.call(func, &args.iter().collect::<Vec<_>>(), expr.span),
            ExpressionKind::BinaryOp { op: Operator::Assign, left, right } => self.assign(left, right),
            ExpressionKind::BinaryOp { op: Operator::And | Operator::Or, left, right } => {
                self.expr(left, false)?;
                self.may_not_run(right, "the right side of `&&` or `||`")
            }
            ExpressionKind::BinaryOp { op, left, right } => {
                if *op == Operator::Add {
                    return self.keep(vec![], vec![left, right]);
                }
                self.expr(left, false)?;
                self.expr(right, false)
            }
            ExpressionKind::Cast { expr: inner, target_type } => {
                self.expr(inner, true)?;
                if expr.node.chan_constructor_type().is_some() {
                    return Ok(());
                }
                self.check_cast(inner, &target_type.node.name, expr.span)
            }
            ExpressionKind::UnaryOp { expr, .. } => self.expr(expr, false),
            ExpressionKind::TryOperator { expr } => self.expr(expr, true),
            // The rest of a value nobody named goes away here.
            ExpressionKind::FieldAccess { base, .. } => self.expr(base, true),
            ExpressionKind::IndexAccess { base, index } => {
                self.expr(base, true)?;
                self.expr(index, false)
            }
            ExpressionKind::Pipe { left, right } => match &right.node {
                ExpressionKind::Call { func, args } => {
                    let args: Vec<_> = std::iter::once(&**left).chain(args).collect();
                    self.call(func, &args, expr.span)
                }
                _ => self.call(right, &[&**left], expr.span),
            },
            ExpressionKind::Match { expr, arms } => self.match_arms(expr, arms, take),
            ExpressionKind::IfLet { pattern, expr, then, else_branch } => {
                let from = self.look(expr)?;
                let then_end = self.branch(|s| {
                    s.state.scopes.push(vec![]);
                    s.bind(pattern, false, &from)?;
                    s.block(then, take)
                })?;
                let other = match else_branch {
                    Some(e) => self.branch(|s| s.expr(e, take))?,
                    None => self.state.clone(),
                };
                self.go_on_after(vec![then_end, other]);
                Ok(())
            }
        }
    }

    fn check_cast(&self, from: &Expression, to: &str, at: Span) -> Checked {
        let number = |name: &str| {
            name.starts_with("Int") || name.starts_with("Float") || matches!(name, "Byte" | "Bool" | "Char")
        };
        match self.type_of(from.id) {
            Some(InferType::Con(from)) if from != to && !(number(from) && number(to)) => Err(format!(
                "`{}` cannot become `{}`: `as` is for numbers [span {}]",
                plain(from), plain(to), format_span(at)
            )),
            _ => Ok(()),
        }
    }

    /// The `i` in a place like `xs[i].f`.
    fn indexes(&mut self, place: &Expression) -> Checked {
        match &place.node {
            ExpressionKind::FieldAccess { base, .. } => self.indexes(base),
            ExpressionKind::IndexAccess { base, index } => {
                self.indexes(base)?;
                // The array is read before its index is computed.
                let place = self.place(base).filter(|_| self.is_owned(base));
                let changes = |s: &Self| place.as_ref().and_then(|p| s.by_id(p.var)).map(|b| b.changes);
                let before = changes(self);
                self.expr(index, false)?;
                match &place {
                    Some(place) if changes(self) != before => Err(format!(
                        "`{}` cannot be replaced while it is being used here [span {}]",
                        self.show(place), format_span(base.span)
                    )),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    /// A method is a function whose first argument is what stands before the dot.
    fn call(&mut self, func: &Expression, args: &[&Expression], at: Span) -> Checked {
        let mut all = vec![];
        let (name, method) = match &func.node {
            ExpressionKind::FieldAccess { base, field } => {
                all.push(&**base);
                let ty = match self.type_of(base.id) {
                    Some(InferType::Con(name)) | Some(InferType::App(name, _)) => name.as_str(),
                    _ => "",
                };
                (format!("__ty_method__{}__{}", ty, field.name), true)
            }
            ExpressionKind::Identifier(id) => (id.name.clone(), false),
            _ => {
                self.expr(func, false)?;
                (String::new(), false)
            }
        };
        all.extend(args);
        let known = self.takes.get(&name).cloned();
        let of_runtime = !method && (name.starts_with("__ty_") || name.starts_with("ty_"));
        let ends = ["__close", "__split", "_buf_into_str"].iter().any(|end| name.ends_with(end));
        let whole = |how: String| Parts::from([(String::new(), Gone { at, how, inside: None })]);
        let used = all.into_iter().enumerate().map(|(i, arg)| {
            let takes = match &known {
                Some(known) => known.get(i).into_iter().flatten()
                    .map(|(part, gone)| (part.clone(), gone.through(&name, at))).collect(),
                None if of_runtime && ends && i == 0 => whole("finished".to_string()),
                None if of_runtime || (method && i == 0) => Parts::new(),
                None => whole("given away".to_string()),
            };
            (arg, takes)
        });
        self.together(vec![], used.collect())
    }

    /// The values of an array or a struct.
    fn keep(&mut self, first: Vec<(Place, Span)>, values: Vec<&Expression>) -> Checked {
        let used = values.into_iter().map(|e| (e, Parts::from([(String::new(), Gone::given(e.span))])));
        self.together(first, used.collect())
    }

    /// `{ ...base, field: value }` takes from `base` only what it does not replace.
    fn merge_base(&mut self, base: Option<&Expression>, fields: &[(Identifier, Expression)]) -> Result<Vec<(Place, Span)>, String> {
        let mut first = vec![];
        if let Some(base) = base {
            let known = match self.type_of(base.id) {
                Some(InferType::Con(name)) => self.fields.get(name).cloned(),
                _ => None,
            };
            match (self.place(base).filter(|_| self.is_owned(base)), known) {
                (Some(place), Some(all)) => {
                    self.indexes(base)?;
                    let gone = |b: &Binding| b.stale.is_some() || b.moved.keys().any(|gone| within(&place.part, gone));
                    if self.by_id(place.var).is_some_and(gone) {
                        return self.check_here(&place, base.span).map(|_| vec![]);
                    }
                    let replaced = |field: &String| fields.iter().any(|(name, _)| name.name == *field);
                    for (field, owned) in all.into_iter().filter(|(field, _)| !replaced(field)) {
                        let part = Place { var: place.var, part: join_path(&place.part, &field) };
                        if owned {
                            first.push((part, base.span));
                        } else {
                            self.note(&part, false);
                        }
                    }
                }
                _ => self.expr(base, true)?,
            }
        }
        Ok(first)
    }

    /// Everything in one call, struct or array is evaluated from left to right. What
    /// is only named goes away once all of it is evaluated.
    fn together(&mut self, first: Vec<(Place, Span)>, values: Vec<(&Expression, Parts)>) -> Checked {
        let mut waiting = vec![];
        for (place, span) in first {
            self.wait_for(&mut waiting, place, Parts::from([(String::new(), Gone::given(span))]), span)?;
        }
        for (value, takes) in values {
            self.evaluate(&mut waiting, value, takes)?;
        }
        for (place, _, changes, span) in &waiting {
            self.check_here(place, *span)?;
            if self.by_id(place.var).map(|b| b.changes) != *changes {
                return Err(format!(
                    "`{}` cannot be replaced while it is being used here [span {}]",
                    self.show(place), format_span(*span)
                ));
            }
        }
        for (i, (place, _, _, span)) in waiting.iter().enumerate() {
            for (j, (other, takes, _, _)) in waiting.iter().enumerate() {
                let gone = |part: &String| other.var == place.var && overlap(&join_path(&other.part, part), &place.part);
                // `take` has a better message for a value of an array.
                let element = |part: &String| join_path(&other.part, part).split('.').any(|p| p == ELEMENT);
                if let Some((_, gone)) = takes.iter().find(|(part, _)| i != j && gone(part) && !element(part)) {
                    return Err(format!(
                        "`{}` cannot be used twice here, because it is {} [span {}]",
                        self.show(place), gone.way(), format_span(*span)
                    ));
                }
            }
        }
        for (place, takes, _, span) in waiting {
            self.check_here(&place, span)?;
            for (part, gone) in &takes {
                // One path may take a part, another one all of it.
                if takes.keys().any(|other| other != part && within(part, other)) {
                    continue;
                }
                self.take_as(&Place { var: place.var, part: join_path(&place.part, part) }, gone.clone())?;
            }
        }
        Ok(())
    }

    /// `Some`, `Ok` and other variants of enums.
    fn is_variant(&self, func: &Expression) -> bool {
        matches!(&func.node, ExpressionKind::Identifier(id)
            if plain(&id.name).starts_with(|c: char| c.is_uppercase()) && !self.takes.contains_key(&id.name))
    }

    /// The values in a struct, array or variant that is written here wait with the others.
    fn evaluate(&mut self, waiting: &mut Vec<Waiting>, value: &Expression, takes: Parts) -> Checked {
        if let Some(place) = self.place(value).filter(|_| self.is_owned(value)) {
            self.indexes(value)?;
            self.check_named(value, &place)?;
            return self.wait_for(waiting, place, takes, value.span);
        }
        let held: Vec<&Expression> = match &value.node {
            ExpressionKind::Literal(Literal { kind: LiteralKind::Array(items), .. }) => items.iter().collect(),
            ExpressionKind::StructInit { fields, .. } => fields.iter().map(|(_, e)| e).collect(),
            ExpressionKind::Call { func, args } if self.is_variant(func) => args.iter().collect(),
            ExpressionKind::MergeExpression { base, fields } => {
                for (place, span) in self.merge_base(base.as_deref(), fields)? {
                    self.wait_for(waiting, place, Parts::from([(String::new(), Gone::given(span))]), span)?;
                }
                fields.iter().map(|(_, e)| e).collect()
            }
            _ => return self.expr(value, true),
        };
        held.into_iter().try_for_each(|e| self.evaluate(waiting, e, Parts::from([(String::new(), Gone::given(e.span))])))
    }

    fn wait_for(&mut self, waiting: &mut Vec<Waiting>, place: Place, takes: Parts, span: Span) -> Checked {
        self.note(&place, true);
        self.check_here(&place, span)?;
        let changes = self.by_id(place.var).map(|b| b.changes);
        waiting.push((place, takes, changes, span));
        Ok(())
    }

    fn assign(&mut self, target: &Expression, value: &Expression) -> Checked {
        let mut root = target;
        while let ExpressionKind::FieldAccess { base, .. } | ExpressionKind::IndexAccess { base, .. } = &root.node {
            root = base;
        }
        let ExpressionKind::Identifier(id) = &root.node else {
            return Err(format!("Only a `let mut` variable can be assigned to [span {}]", format_span(target.span)));
        };
        if self.find(&id.name).is_some_and(|b| self.params.contains(&b.id)) {
            return Err(format!(
                "Cannot assign to '{}': what a function gets does not change, return the changed value [span {}]",
                id.name, format_span(target.span)
            ));
        }
        if self.in_task && self.state.scopes[0].iter().any(|b| Some(b.id) == self.find(&id.name).map(|b| b.id)) {
            return Err(format!(
                "Cannot assign to '{}': the task has its own, send the result on a channel [span {}]",
                id.name, format_span(target.span)
            ));
        }
        if self.find(&id.name).is_some_and(|b| !b.mutable) {
            return Err(format!(
                "Cannot assign to '{}': it is not declared with `let mut` [span {}]",
                id.name, format_span(target.span)
            ));
        }
        self.indexes(target)?;
        self.expr(value, true)?;
        let Some(place) = self.place(target) else { return Ok(()) };
        if self.walked.iter().any(|w| w.var == place.var && overlap(&w.part, &place.part)) {
            return Err(format!(
                "`{}` cannot change while `for` goes through it [span {}]",
                self.show(&place), format_span(target.span)
            ));
        }
        // Part of something that is gone cannot be filled in again.
        let whole = |gone: &&String| **gone != place.part && within(&place.part, gone);
        if let Some(gone) = self.by_id(place.var).and_then(|b| b.moved.keys().find(whole)).cloned() {
            return self.check_here(&Place { var: place.var, part: gone }, target.span);
        }
        if let Some(binding) = self.by_id_mut(place.var) {
            binding.moved.retain(|gone, _| !within(gone, &place.part));
            binding.changes += 1;
        }
        // `xs += x` leaves the values that were there.
        let grows = matches!(&value.node, ExpressionKind::BinaryOp { op: Operator::Add, left, .. }
            if self.place(left).as_ref() == Some(&place));
        let elements = join_path(&place.part, ELEMENT);
        // Names that look at the old value are of no use now.
        for binding in self.state.scopes.iter_mut().flatten() {
            if grows && binding.view.as_ref().is_some_and(|v| v.var == place.var && within(&v.part, &elements)) {
                continue;
            }
            if binding.view.as_ref().is_some_and(|v| v.var == place.var && overlap(&v.part, &place.part)) {
                binding.view = None;
                binding.stale = Some(target.span);
            }
        }
        Ok(())
    }

    /// `expr` may not run, so it cannot take or replace anything.
    fn may_not_run(&mut self, expr: &Expression, what: &str) -> Checked {
        let before = self.state.clone();
        self.expr(expr, false)?;
        for old in before.scopes.iter().flatten() {
            let Some(new) = self.by_id(old.id) else { continue };
            if new.changes != old.changes && new.owned {
                return Err(format!("`{}` cannot be replaced in {} [span {}]", plain(&old.name), what, format_span(expr.span)));
            }
            if let Some((_, gone)) = new.moved.iter().find(|(part, _)| !old.moved.contains_key(*part)) {
                return Err(format!(
                    "`{}` cannot be {} in {}, which may not run [span {}]",
                    plain(&old.name), gone.way(), what, format_span(gone.at)
                ));
            }
        }
        let after = std::mem::take(&mut self.state);
        self.state = before.clone();
        self.go_on_after(vec![before, after]);
        Ok(())
    }

    // ── patterns ─────────────────────────────────────────────────────────────

    /// The names in a pattern look at a variable, and own their part of a new value.
    fn look(&mut self, expr: &Expression) -> Result<Option<Place>, String> {
        let place = self.place(expr);
        self.expr(expr, place.is_none())?;
        Ok(place)
    }

    fn bind(&mut self, pattern: &Pattern, mutable: bool, from: &Option<Place>) -> Checked {
        let part = |name: &str| from.as_ref().map(|p| Place { var: p.var, part: join_path(&p.part, name) });
        match &pattern.node {
            PatternKind::Identifier(id) => {
                let owned = self.type_of(pattern.id).is_some_and(|ty| self.owned_infer(ty));
                let view = from.clone().filter(|_| owned);
                // What may be replaced must be its own.
                if let (true, Some(place)) = (mutable, &view) {
                    self.take(place, id.span)?;
                }
                self.add(&id.name, mutable, owned, view.filter(|_| !mutable));
                Ok(())
            }
            PatternKind::EnumVariant { payload: Some(inner), .. } => {
                let part = part(PAYLOAD);
                self.bind(inner, mutable, &part)
            }
            PatternKind::Struct { fields, .. } => fields.iter().try_for_each(|(field, inner)| {
                let part = part(&field.name);
                self.bind(inner, mutable, &part)
            }),
            PatternKind::Array(items) => items.iter().try_for_each(|item| match &item.node {
                PatternKind::Rest(rest) => self.bind(rest, mutable, &part(ELEMENT)),
                _ => self.bind(item, mutable, &part(ELEMENT)),
            }),
            PatternKind::Or(either, _) => self.bind(either, mutable, from),
            PatternKind::Guard { pattern, .. } => self.bind(pattern, mutable, from),
            _ => Ok(()),
        }
    }

    fn match_arms(&mut self, expr: &Expression, arms: &[MatchArm], take: bool) -> Checked {
        let from = self.look(expr)?;
        let mut ends = vec![];
        for arm in arms {
            ends.push(self.branch(|s| {
                s.state.scopes.push(vec![]);
                s.bind(&arm.node.pattern, false, &from)?;
                if let PatternKind::Guard { guard, .. } = &arm.node.pattern.node {
                    s.may_not_run(guard, "a guard")?;
                }
                if let Some(guard) = &arm.node.guard {
                    s.may_not_run(guard, "a guard")?;
                }
                s.expr(&arm.node.body, take)
            })?);
        }
        self.go_on_after(ends);
        Ok(())
    }

    // ── statements ───────────────────────────────────────────────────────────

    fn block(&mut self, block: &Block, take: bool) -> Checked {
        self.state.scopes.push(vec![]);
        block.statements.iter().try_for_each(|s| self.statement(s))?;
        block.trailing_expression.iter().try_for_each(|e| self.expr(e, take))?;
        self.state.scopes.pop();
        Ok(())
    }

    fn statement(&mut self, stmt: &Statement) -> Checked {
        match &stmt.node {
            StatementKind::LetBinding { mutable, pattern, initializer, else_block, .. } => {
                if let Some(id) = pattern.get_identifier() {
                    let owned = self.is_owned(initializer)
                        || self.type_of(pattern.id).is_some_and(|ty| self.owned_infer(ty));
                    self.expr(initializer, true)?;
                    self.add(&id.name, *mutable, owned, None);
                    return Ok(());
                }
                let from = self.look(initializer)?;
                if let Some(block) = else_block {
                    let other = self.branch(|s| s.block(block, false))?;
                    self.go_on_after(vec![self.state.clone(), other]);
                }
                self.bind(pattern, *mutable, &from)
            }
            StatementKind::Const { name, initializer, .. } => {
                let owned = self.is_owned(initializer);
                self.expr(initializer, true)?;
                self.add(&name.name, false, owned, None);
                Ok(())
            }
            StatementKind::Expression(expr) => self.expr(expr, self.place(expr).is_none()),
            StatementKind::Return(value) => {
                match value.as_ref().and_then(|e| Some((e, self.place(e).filter(|_| self.is_owned(e))?))) {
                    Some((e, place)) => {
                        self.indexes(e)?;
                        self.note(&place, true);
                        self.check_named(e, &place)?;
                        self.take_as(&place, Gone { how: RETURNED.to_string(), ..Gone::given(e.span) })?;
                    }
                    None => value.iter().try_for_each(|e| self.expr(e, true))?,
                }
                self.state.dead = true;
                Ok(())
            }
            StatementKind::Break => {
                self.breaks.push(self.state.clone());
                self.state.dead = true;
                Ok(())
            }
            StatementKind::Continue => {
                self.continues.push(self.state.clone());
                self.state.dead = true;
                Ok(())
            }
            StatementKind::Empty | StatementKind::UseDeclaration(_) => Ok(()),
            StatementKind::If { condition, then_branch, else_branch } => {
                self.expr(condition, false)?;
                let then_end = self.branch(|s| s.block(then_branch, false))?;
                let other = match else_branch.as_ref().map(|e| &e.node) {
                    Some(ElseBranchKind::Block(b)) => self.branch(|s| s.block(b, false))?,
                    Some(ElseBranchKind::If(stmt)) => self.branch(|s| s.statement(stmt))?,
                    None => self.state.clone(),
                };
                self.go_on_after(vec![then_end, other]);
                Ok(())
            }
            StatementKind::Match { expr, arms } => self.match_arms(expr, arms, false),
            StatementKind::Conc { body } => self.conc(body),
            StatementKind::Loop { kind, body } => self.loop_(kind, body),
        }
    }

    fn conc(&mut self, body: &Block) -> Checked {
        let outside = std::mem::replace(&mut self.state, State { scopes: vec![vec![]], dead: false });
        let find = |name: &str| outside.scopes.iter().rev().flat_map(|s| s.iter().rev()).find(|b| b.name == *name);
        let mut captured = HashMap::new();
        for name in free_names(body) {
            let Some(binding) = find(&name) else { continue };
            let place = binding.view.clone().unwrap_or(Place { var: binding.id, part: String::new() });
            captured.insert(self.add(&name, false, binding.owned, None), place);
        }
        let outer = (std::mem::take(&mut self.named), std::mem::take(&mut self.breaks), std::mem::take(&mut self.continues), std::mem::take(&mut self.walked));
        let around = std::mem::replace(&mut self.in_task, true);
        let checked = self.block(body, false);
        self.in_task = around;
        let (named, read): (BTreeSet<_>, BTreeSet<_>) = std::mem::take(&mut self.named).into_iter().partition(|(_, owned)| *owned);
        let named: BTreeSet<Place> = named.into_iter().map(|(place, _)| place).collect();
        let parts = named.iter().chain(read.iter().map(|(place, _)| place));
        let parts = parts.filter_map(|p| Some(join_path(&self.by_id(p.var)?.name, &p.part))).collect();
        self.found.named.insert(body.block_id, parts);
        (self.named, self.breaks, self.continues, self.walked) = outer;
        self.state = outside;
        checked?;
        let outside = |place: &Place| {
            let from = &captured[&place.var];
            Place { var: from.var, part: join_path(&from.part, &place.part) }
        };
        for (place, _) in &read {
            self.note(&outside(place), false);
            self.check_here(&outside(place), body.span)?;
        }
        // The task takes the parts it names, not the variables they are in.
        for place in &named {
            if named.iter().any(|p| p.var == place.var && p.part != place.part && within(&place.part, &p.part)) {
                continue;
            }
            let place = outside(place);
            self.note(&place, true);
            self.take_as(&place, Gone { how: "given to a task".to_string(), ..Gone::given(body.span) })?;
        }
        Ok(())
    }

    fn loop_(&mut self, kind: &LoopKind, body: &Block) -> Checked {
        match &kind.node {
            LoopKindKind::For { pattern, iterator, .. } => {
                let named = self.place(iterator);
                let place = named.clone().filter(|_| self.is_owned(iterator));
                self.expr(iterator, place.is_none())?;
                let Some(place) = place else {
                    let changes = |s: &Self| named.as_ref().and_then(|p| s.by_id(p.var)).map(|b| b.changes);
                    let before = changes(self);
                    self.rounds(None, Some(pattern), &None, body)?;
                    if let (true, Some(steady)) = (before.is_some() && changes(self) == before, &mut self.steady) {
                        steady.entry(body.block_id).or_default().insert(String::new());
                    }
                    return Ok(());
                };
                // The loop takes the array only if its body takes what is in it.
                let element = Some(Place { var: place.var, part: join_path(&place.part, ELEMENT) });
                let before = (self.state.clone(), self.breaks.clone(), self.continues.clone(), self.param_takes.clone(), self.named.clone());
                self.walked.push(place.clone());
                self.from_array = None;
                let looked = self.rounds(None, Some(pattern), &element, body);
                let Err(why) = looked else {
                    self.walked.pop();
                    return Ok(());
                };
                (self.state, self.breaks, self.continues, self.param_takes, self.named) = before;
                let taken = match self.from_array.take() {
                    Some(gone) => self.take_as(&place, gone).and_then(|_| self.rounds(None, Some(pattern), &None, body)),
                    None => Err(why),
                };
                self.walked.pop();
                taken
            }
            LoopKindKind::While { condition, .. } => self.rounds(Some(condition), None, &None, body),
            LoopKindKind::Block(_) => self.rounds(None, None, &None, body),
        }
    }

    fn rounds(&mut self, condition: Option<&Expression>, pattern: Option<&Pattern>, from: &Option<Place>, body: &Block) -> Checked {
        let always = |c: &Expression| {
            matches!(&c.node, ExpressionKind::Literal(Literal { kind: LiteralKind::Bool(true), .. }))
        };
        let endless = pattern.is_none() && condition.is_none_or(always);
        let outer = (std::mem::take(&mut self.breaks), std::mem::take(&mut self.continues));
        let first = self.state.clone();
        let mut head = first.clone();
        loop {
            self.state = head.clone();
            let mut round = || -> Result<State, String> {
                condition.iter().try_for_each(|c| self.expr(c, false))?;
                let exit = self.state.clone();
                self.state.scopes.push(vec![]);
                pattern.iter().try_for_each(|p| self.bind(p, false, from))?;
                self.block(body, false)?;
                Ok(exit)
            };
            let result = round();
            let breaks = std::mem::take(&mut self.breaks);
            let mut again = std::mem::take(&mut self.continues);
            let exit = match result {
                Ok(exit) => exit,
                Err(error) => {
                    (self.breaks, self.continues) = outer;
                    // The first round went well: a later one misses what an earlier one took.
                    let gone = head.scopes.iter().flatten().zip(first.scopes.iter().flatten()).find_map(|(now, then)| {
                        if !error.starts_with(&format!("`{}", plain(&now.name))) {
                            return None;
                        }
                        let (part, gone) = now.moved.iter().find(|(part, _)| !then.moved.contains_key(*part))?;
                        Some((part.clone(), gone.clone(), now.id))
                    });
                    return Err(match gone {
                        Some((part, gone, var)) => format!(
                            "`{}` is {} here each time round the loop, but that can happen only once{} [span {}]",
                            self.show(&Place { var, part }), gone.way(), gone.advice(), format_span(gone.at)
                        ),
                        None => error,
                    });
                }
            };
            again.push(std::mem::take(&mut self.state));
            again.insert(0, head.clone());
            let next = merge(again, head.scopes.len());
            if same_moves(&next, &head) {
                (self.breaks, self.continues) = outer;
                let mut ends = breaks;
                if !endless {
                    ends.push(exit);
                }
                if ends.is_empty() {
                    ends.push(State { dead: true, ..head.clone() });
                }
                self.state = merge(ends, head.scopes.len());
                for (mine, round) in self.state.scopes.iter_mut().flatten().zip(next.scopes.iter().flatten()) {
                    mine.changes = mine.changes.max(round.changes);
                }
                if let Some(steady) = &mut self.steady {
                    let mut names = HashMap::new(); // an inner variable hides an outer one
                    for (then, now) in first.scopes.iter().flatten().zip(next.scopes.iter().flatten()) {
                        names.insert(&then.name, !then.owned && then.changes == now.changes);
                    }
                    let names = names.into_iter().filter(|(_, steady)| *steady).map(|(name, _)| name.clone());
                    steady.insert(body.block_id, names.collect());
                }
                return Ok(());
            }
            head = next;
        }
    }

    /// Runs `check` from here, and returns to here.
    fn branch(&mut self, check: impl FnOnce(&mut Self) -> Checked) -> Result<State, String> {
        let here = self.state.clone();
        check(self)?;
        Ok(std::mem::replace(&mut self.state, here))
    }

    fn go_on_after(&mut self, ends: Vec<State>) {
        self.state = merge(ends, self.state.scopes.len());
    }
}

/// What holds after any of `ends`: what is gone in one is gone. Those the program
/// never reaches do not count.
fn merge(mut ends: Vec<State>, depth: usize) -> State {
    if ends.iter().any(|e| !e.dead) {
        ends.retain(|e| !e.dead);
    }
    let mut ends = ends.into_iter();
    let mut all = ends.next().unwrap_or_default();
    all.scopes.truncate(depth);
    for end in ends {
        for (mine, theirs) in all.scopes.iter_mut().flatten().zip(end.scopes.iter().take(depth).flatten()) {
            for (part, gone) in &theirs.moved {
                mine.moved.entry(part.clone()).or_insert_with(|| gone.clone());
            }
            mine.changes = mine.changes.max(theirs.changes);
            if theirs.stale.is_some() {
                (mine.stale, mine.view) = (theirs.stale, None);
            }
        }
    }
    all
}

fn same_moves(a: &State, b: &State) -> bool {
    a.scopes.iter().flatten().zip(b.scopes.iter().flatten())
        .all(|(a, b)| a.moved.keys().eq(b.moved.keys()) && a.stale.is_some() == b.stale.is_some())
}

fn join_path(base: &str, part: &str) -> String {
    match (base, part) {
        (base, "") => base.to_string(),
        ("", part) => part.to_string(),
        _ => format!("{base}.{part}"),
    }
}

/// Whether `part` is `whole` or in it.
fn within(part: &str, whole: &str) -> bool {
    whole.is_empty() || part == whole || part.strip_prefix(whole).is_some_and(|rest| rest.starts_with('.'))
}

fn overlap(a: &str, b: &str) -> bool {
    within(a, b) || within(b, a)
}

/// The name as the program has it, without the namespace.
fn plain(name: &str) -> &str {
    let name = name.split_once('$').map_or(name, |(name, _)| name);
    name.rsplit("__").next().unwrap_or(name)
}

fn format_span(span: Span) -> String {
    format!("{}:{} ({}..{})", span.line, span.col, span.start, span.end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Lexer;
    use crate::parser::Parser;
    use crate::type_inference::TypeChecker;

    // Methods are functions by now, see desugar.rs.
    const HEAD: &str = "namespace main\nstruct File { id: Int32 }\nstruct H { f: File, n: Int32 }\nextern \"C\" { fn __ty_rt__File__close(self: File) }\nfn __ty_method__File__close(self: File) { __ty_rt__File__close(self); }\nfn end(f: File) -> Int32 { f.close(); return 1; }\nfn look(f: File) -> Int32 { return f.id; }\n";

    fn check(params: &str, body: &str) -> (Vec<String>, Ownership) {
        let source = format!("{HEAD}fn t({params}) -> Int32 {{ {body} return 0; }}");
        let module = Parser::new(Lexer::new(source).tokenize()).parse_module().unwrap();
        let mut checker = TypeChecker::new();
        checker.check_module(&module).unwrap_or_else(|e| panic!("{body}: {e:?}"));
        let mut analyzer = LiveAnalyzer::with_types(checker.types());
        let errors = analyzer.analyze_module(&module).err().unwrap_or_default();
        (errors, analyzer.found)
    }

    fn errors(params: &str, body: &str) -> Vec<String> {
        check(params, body).0
    }

    #[test]
    fn only_let_mut_variables_can_be_assigned() {
        for body in ["xs[0] = 2;", "xs += 2;", "xs = xs + 2;"] {
            assert_eq!(errors("", &format!("let mut xs = [1]; {body}")), Vec::<String>::new(), "{body}");
            assert!(errors("", &format!("let xs = [1]; {body}"))[0].contains("let mut"), "{body}");
            assert!(!errors("xs: [Int32]", body).is_empty(), "a parameter: {body}");
            assert!(!errors("", &format!("let mut xs = [1]; conc {{ {body} }}")).is_empty(), "a task: {body}");
        }
    }

    #[test]
    fn values_are_shared_and_owned_things_have_one_owner() {
        for body in ["let a = n; let b = n;", "conc { let a = n; } let b = n;", "let a = look(f); look(f); end(f);"] {
            assert_eq!(errors("f: File, n: Int32", body), Vec::<String>::new(), "{body}");
        }
        for body in [
            "let a = f; look(f);",
            "end(f); look(f);",
            "conc { look(f); } look(f);",
            "let h = H { f: f, n: 1 }; look(f);",
            "let g = [f]; look(f);",
            "look(f) + { f.close(); 1 }; f.close();",
        ] {
            assert!(!errors("f: File, n: Int32", body).is_empty(), "{body}");
        }
    }

    #[test]
    fn what_a_branch_gives_away_is_gone_unless_it_leaves() {
        for body in [
            "if b { end(f); } look(f);",
            "match 1 { 1 => { end(f); } _ => {} } look(f);",
            "while b { end(f); }",
            "while b { if b { end(f); continue; } }",
            "while b { if b { end(f); break; } } look(f);",
        ] {
            assert!(!errors("f: File, b: Bool", body).is_empty(), "{body}");
        }
        for body in [
            "if b { end(f); return 1; } end(f);",
            "if b { end(f); } else { end(f); }",
            "while b { end(f); break; }",
            "while b { if b { end(f); return 1; } } end(f);",
        ] {
            assert_eq!(errors("f: File, b: Bool", body), Vec::<String>::new(), "{body}");
        }
    }

    #[test]
    fn a_message_names_the_function_and_the_way() {
        assert!(errors("f: File", "end(f); look(f);")[0].contains("finished by `close` in `end`"));
        assert!(errors("f: File", "conc { look(f); } look(f);")[0].contains("given to a task"));
    }

    #[test]
    fn steady_is_what_no_round_changes() {
        let steady = |params: &str, body: &str| {
            let (errors, found) = check(params, body);
            assert_eq!(errors, Vec::<String>::new(), "{body}");
            let mut names: Vec<_> = found.steady.into_values().flatten().collect();
            names.sort();
            names.join(" ")
        };
        let xs = "b: Bool, n: Int32, xs: [Int32]";
        assert_eq!(steady(xs, "let mut ys = xs; while b { ys += n; }"), "b n xs");
        assert_eq!(steady(xs, "let mut ys = xs; while b { ys[0] = n; }"), "b n xs");
        assert_eq!(steady(xs, "let mut ys = xs; while b { if b { ys += n; continue; } }"), "b n xs");
        assert_eq!(steady(xs, "for x in xs { n; }"), " b n xs");
        assert_eq!(steady(xs, "let mut ys = xs; for y in ys { ys += n; }"), "b n xs");
        assert_eq!(steady("b: Bool, f: File", "while b { look(f); }"), "b");
        assert_eq!(steady("b: Bool, f: File", "let fs = [f]; while b { b; }"), "b");
    }
}
