use crate::ast::*;
use crate::expand::symbol;
use crate::flow::{block_diverges, expr_diverges};
use crate::free_names::free_names_in;
use crate::span::Span;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeError {
    UnknownIdentifier {
        name: String,
        span: Option<Span>,
    },
    TypeMismatch {
        expected: InferType,
        actual: InferType,
        context: String,
        span: Option<Span>,
    },
    OccursCheck {
        var: TypeVarId,
        ty: InferType,
        span: Option<Span>,
    },
    /// Any other broken rule, in words for the person who wrote the program.
    Rule {
        title: &'static str,
        message: String,
        span: Span,
    },
}

fn rule<T>(title: &'static str, span: Span, message: String) -> Result<T, TypeError> {
    Err(TypeError::Rule { title, message, span })
}

/// The name as written in the source: `P` for `main__P`, also for one of the versions
/// of something generic, see `symbol`.
pub fn plain_name(name: &str) -> &str {
    let name = name.split_once('$').map_or(name, |(name, _)| name);
    match name.rsplit_once("__") {
        Some((namespace, plain)) if !namespace.is_empty() && !plain.is_empty() => plain,
        _ => name,
    }
}

/// A type as written in the source, from its name: `(Int32, [Str])`.
pub fn shown(name: &str) -> String {
    fn next<'n>(words: &mut std::iter::Peekable<impl Iterator<Item = &'n str>>) -> String {
        let head = plain_name(words.next().unwrap_or_default());
        let count = words.peek().and_then(|word| word.parse::<usize>().ok());
        let Some(count) = count else { return head.to_string() };
        words.next();
        show_type(head, (0..count).map(|_| next(words)).collect())
    }
    next(&mut name.split('$').peekable())
}

fn show_type(name: &str, mut args: Vec<String>) -> String {
    match name {
        "Array" => format!("[{}]", args.join(", ")),
        "Tuple" => format!("({})", args.join(", ")),
        "Fn" => {
            let ret = args.pop().unwrap_or_default();
            format!("({}) -> {ret}", args.join(", "))
        }
        "Ref" if args.len() == 1 && args[0].starts_with("chan<") => args.remove(0),
        "Ref" => format!("ref {}", args.join(", ")),
        "Chan" => format!("chan<{}>", args.join(", ")),
        _ => format!("{}<{}>", plain_name(name), args.join(", ")),
    }
}

/// A struct or enum cannot hold itself, except in an array.
fn check_types_end(module: &Module) -> Result<(), TypeError> {
    fn names<'t>(ty: &'t Type, all: &mut Vec<&'t str>) {
        if !matches!(ty.node.name.as_str(), "Array" | "Ref" | "ref" | "Chan" | "chan" | "Fn") {
            all.push(&ty.node.name);
            ty.node.generic_args.iter().for_each(|arg| names(arg, all));
        }
    }
    let mut holds: HashMap<&str, Vec<&str>> = HashMap::new();
    for decl in &module.declarations {
        let (name, types): (_, Vec<&Type>) = match &decl.node {
            DeclarationKind::Struct { name, fields, .. } => (name, fields.iter().map(|(_, ty)| ty).collect()),
            DeclarationKind::Enum { name, variants, .. } => {
                let types = variants.iter().flat_map(|v| match v.node.payload.as_ref().map(|p| &p.node) {
                    Some(EnumVariantPayloadKind::Tuple(types)) => types.iter().collect(),
                    Some(EnumVariantPayloadKind::Unit(ty)) => vec![ty],
                    Some(EnumVariantPayloadKind::Struct(fields)) => fields.iter().map(|(_, ty)| ty).collect(),
                    None => vec![],
                });
                (name, types.collect())
            }
            _ => continue,
        };
        types.into_iter().for_each(|ty| names(ty, holds.entry(&name.name).or_default()));
    }
    for decl in &module.declarations {
        let (DeclarationKind::Struct { name, .. } | DeclarationKind::Enum { name, .. }) = &decl.node else { continue };
        let (mut seen, mut next) = (HashSet::new(), vec![name.name.as_str()]);
        while let Some(held) = next.pop().and_then(|ty| holds.get(ty)) {
            if held.contains(&name.name.as_str()) {
                let own = plain_name(&name.name);
                return rule("Type without end", name.span, format!("`{own}` holds itself: use an array, `[{own}]`"));
            }
            next.extend(held.iter().filter(|ty| holds.contains_key(**ty) && seen.insert(**ty)));
        }
    }
    Ok(())
}

impl TypeError {
    pub fn span(&self) -> Option<Span> {
        match self {
            TypeError::UnknownIdentifier { span, .. } => *span,
            TypeError::TypeMismatch { span, .. } => *span,
            TypeError::OccursCheck { span, .. } => *span,
            TypeError::Rule { span, .. } => Some(*span),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeVarId(pub usize);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum InferType {
    Var(TypeVarId),
    Con(String),
    App(String, Vec<InferType>),
    Fn(Vec<InferType>, Box<InferType>),
}

impl InferType {
    /// How many arrays are nested: 0 for Int32, 2 for [[Int32]].
    pub fn array_depth(&self) -> usize {
        match self {
            InferType::App(name, args) if name == "Array" && args.len() == 1 => {
                1 + args[0].array_depth()
            }
            _ => 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Scheme {
    pub vars: Vec<TypeVarId>,
    pub ty: InferType,
}

impl Scheme {
    pub fn mono(ty: InferType) -> Self {
        Self {
            vars: Vec::new(),
            ty,
        }
    }
}

/// How `?` leaves the function.
#[derive(Debug, Clone)]
pub struct Try {
    /// On `None`, and not on `Err`.
    pub option: bool,
    /// What turns the error into the one that the function returns.
    pub convert: Option<(String, Vec<InferType>)>,
    /// The interface and the type of the error, if the function returns any error of that interface.
    pub interface: Option<(String, InferType)>,
}

/// What the checker found out about the function it checked last, besides the types.
/// expand.rs rewrites the function with it.
#[derive(Debug, Default)]
pub struct Facts {
    /// By the name of a function, or by a call of a method: the function that is meant, and
    /// its type arguments.
    pub functions: HashMap<NodeId, (String, Vec<InferType>)>,
    /// Calls of a value: `f(x)` where `f` is a variable.
    pub value_calls: HashSet<NodeId>,
    /// Names of functions that are used as a value.
    pub function_values: HashSet<NodeId>,
    /// The variables from outside that a closure uses.
    pub captures: HashMap<NodeId, Vec<(String, InferType)>>,
    /// Values that go where any value of an interface can be: the interface, and their own type.
    pub into_interface: HashMap<NodeId, (String, InferType)>,
    pub tries: HashMap<NodeId, Try>,
}

/// The first part of a type: `Array` of `[Int32]`.
pub fn head(ty: &InferType) -> Option<&str> {
    match ty {
        InferType::Con(name) | InferType::App(name, _) => Some(name),
        _ => None,
    }
}

#[derive(Debug, Default)]
pub struct Registry {
    pub struct_fields: HashMap<String, HashMap<String, InferType>>,
    /// The type parameters of structs and functions that have some, in order.
    pub struct_vars: HashMap<String, Vec<TypeVarId>>,
    pub generic_fns: HashMap<String, Vec<TypeVarId>>,
    /// How many type parameters each type of the program has.
    arity: HashMap<String, usize>,
    /// The type parameters of each interface.
    pub interfaces: HashMap<String, usize>,
    /// Interface, type, and type parameters of each `impl`.
    impls: Vec<(Type, Type, Vec<GenericParam>)>,
    pub enum_variants: HashMap<String, (String, Vec<TypeVarId>, Option<InferType>)>,
    pub extern_fns: HashSet<String>,
}

#[derive(Debug)]
pub struct Solver {
    next_var: usize,
    subst: HashMap<TypeVarId, InferType>,
    rigid: HashSet<TypeVarId>,
}

fn numeric_rank(name: &str) -> Option<u8> {
    match name {
        "Int8" => Some(0),
        "Int16" => Some(1),
        "Int32" => Some(2),
        "Int64" => Some(3),
        "Float16" => Some(10),
        "Float32" => Some(11),
        "Float64" => Some(12),
        _ => None,
    }
}

/// The smallest and largest value of an integer type.
fn int_range(ty: &InferType) -> Option<(i64, i64)> {
    let InferType::Con(name) = ty else { return None };
    match name.as_str() {
        "Int8" => Some((i8::MIN.into(), i8::MAX.into())),
        "Int16" => Some((i16::MIN.into(), i16::MAX.into())),
        "Int32" => Some((i32::MIN.into(), i32::MAX.into())),
        "Int64" => Some((i64::MIN, i64::MAX)),
        "Byte" => Some((0, 255)),
        _ => None,
    }
}

fn is_float(ty: &InferType) -> bool {
    matches!(ty, InferType::Con(name) if numeric_rank(name).is_some_and(|rank| rank >= 10))
}

/// The wider of two number types. None if they are not both integers or both
/// floats.
fn wider(a: &InferType, b: &InferType) -> Option<InferType> {
    let (InferType::Con(x), InferType::Con(y)) = (a, b) else { return None };
    let (x, y) = (numeric_rank(x)?, numeric_rank(y)?);
    ((x < 10) == (y < 10)).then(|| if x >= y { a.clone() } else { b.clone() })
}

/// The value of a number literal that takes its type from where it stands.
fn plain_number(expr: &Expression) -> Option<&LiteralKind> {
    match &expr.node {
        ExpressionKind::Literal(Literal {
            kind: kind @ (LiteralKind::Int(_, None) | LiteralKind::Float(_, None)),
            ..
        }) => Some(kind),
        _ => None,
    }
}

/// How many arrays are nested in an array literal.
/// The name or field written first in an array: `row` in `[[row]]`.
fn literal_inner(expr: &Expression) -> Option<&Expression> {
    match &expr.node {
        ExpressionKind::Literal(Literal { kind: LiteralKind::Array(items), .. }) => literal_inner(items.first()?),
        ExpressionKind::Identifier(_) | ExpressionKind::FieldAccess { .. } => Some(expr),
        _ => None,
    }
}

fn literal_depth(expr: &Expression) -> usize {
    match &expr.node {
        ExpressionKind::Literal(Literal { kind: LiteralKind::Array(items), .. }) => {
            1 + items.first().map_or(0, literal_depth)
        }
        _ => 0,
    }
}

impl Solver {
    pub fn new() -> Self {
        Self {
            next_var: 0,
            subst: HashMap::new(),
            rigid: HashSet::new(),
        }
    }

    pub fn fresh_var(&mut self) -> InferType {
        let id = TypeVarId(self.next_var);
        self.next_var += 1;
        InferType::Var(id)
    }

    pub fn fresh_rigid_var(&mut self) -> InferType {
        let id = TypeVarId(self.next_var);
        self.next_var += 1;
        self.rigid.insert(id);
        InferType::Var(id)
    }

    pub fn apply(&self, ty: &InferType) -> InferType {
        match ty {
            InferType::Var(var) => self
                .subst
                .get(var)
                .cloned()
                .map(|t| self.apply(&t))
                .unwrap_or(InferType::Var(*var)),
            InferType::Con(name) => InferType::Con(name.clone()),
            InferType::App(name, args) => InferType::App(
                name.clone(),
                args.iter().map(|arg| self.apply(arg)).collect(),
            ),
            InferType::Fn(params, ret) => InferType::Fn(
                params.iter().map(|p| self.apply(p)).collect(),
                Box::new(self.apply(ret)),
            ),
        }
    }

    pub fn unify(
        &mut self,
        left: &InferType,
        right: &InferType,
        span: Option<Span>,
    ) -> Result<(), TypeError> {
        let left = self.apply(left);
        let right = self.apply(right);
        if std::env::var_os("TY_DEBUG_TYPES").is_some() {
            eprintln!("[ty-debug] unify {:?} ~ {:?} @ {:?}", left, right, span);
        }
        match (left, right) {
            (InferType::Var(a), InferType::Var(b)) if a == b => Ok(()),
            (InferType::Var(a), ty) | (ty, InferType::Var(a)) => self.bind_var(a, ty, span),
            (InferType::Con(a), InferType::Con(b)) if a == b => Ok(()),
            (InferType::Con(a), InferType::Con(b)) => {
                // Widening is allowed only for a value on its way to a place of a
                // wider type, see TypeChecker::fits.
                Err(TypeError::TypeMismatch {
                    expected: InferType::Con(a),
                    actual: InferType::Con(b),
                    context: "unification".into(),
                    span,
                })
            }
            (InferType::App(a, a_args), InferType::App(b, b_args))
                if a == b && a_args.len() == b_args.len() =>
            {
                for (x, y) in a_args.iter().zip(b_args.iter()) {
                    self.unify(x, y, span)?;
                }
                Ok(())
            }
            (InferType::Fn(a_params, a_ret), InferType::Fn(b_params, b_ret))
                if a_params.len() == b_params.len() =>
            {
                for (x, y) in a_params.iter().zip(b_params.iter()) {
                    self.unify(x, y, span)?;
                }
                self.unify(&*a_ret, &*b_ret, span)
            }
            (expected, actual) => Err(TypeError::TypeMismatch {
                expected: {
                    if std::env::var_os("TY_DEBUG_TYPES").is_some() {
                        eprintln!(
                            "[ty-debug] unify mismatch expected={:?} actual={:?} @ {:?}",
                            expected, actual, span
                        );
                    }
                    expected
                },
                actual,
                context: "unification".into(),
                span,
            }),
        }
    }

    fn bind_var(
        &mut self,
        var: TypeVarId,
        ty: InferType,
        span: Option<Span>,
    ) -> Result<(), TypeError> {
        let ty = self.apply(&ty);
        if ty == InferType::Var(var) {
            return Ok(());
        }
        if self.rigid.contains(&var) {
            return Err(TypeError::TypeMismatch {
                expected: InferType::Var(var),
                actual: ty,
                context: "rigid type parameter".into(),
                span,
            });
        }
        if self.occurs_in(var, &ty) {
            return Err(TypeError::OccursCheck { var, ty, span });
        }
        self.subst.insert(var, ty);
        Ok(())
    }

    fn occurs_in(&self, var: TypeVarId, ty: &InferType) -> bool {
        match self.apply(ty) {
            InferType::Var(other) => other == var,
            InferType::Con(_) => false,
            InferType::App(_, args) => args.iter().any(|arg| self.occurs_in(var, arg)),
            InferType::Fn(params, ret) => {
                params.iter().any(|param| self.occurs_in(var, &param)) || self.occurs_in(var, &ret)
            }
        }
    }
}

impl InferType {
    /// Human-readable type name, resolving type variables through the solver.
    pub fn display(&self, solver: &Solver) -> String {
        let ty = solver.apply(self);
        match &ty {
            InferType::Var(_) => "<unknown>".to_string(),
            InferType::Con(name) => shown(name),
            InferType::App(name, args) => {
                show_type(name, args.iter().map(|a| a.display(solver)).collect())
            }
            InferType::Fn(params, ret) => {
                show_type("Fn", params.iter().chain([&**ret]).map(|t| t.display(solver)).collect())
            }
        }
    }
}

#[derive(Debug)]
pub struct TypeChecker {
    pub solver: Solver,
    pub registry: Registry,
    pub scopes: Vec<HashMap<String, Scheme>>,
    pub types: HashMap<NodeId, InferType>,
    pub specializations: HashMap<(String, Vec<InferType>), String>,
    pub current_return: Option<InferType>,
    in_loop: bool,
    pub facts: Facts,
}

impl TypeChecker {
    pub fn new() -> Self {
        Self {
            solver: Solver::new(),
            registry: Registry::default(),
            scopes: vec![HashMap::new()],
            types: HashMap::new(),
            specializations: HashMap::new(),
            current_return: None,
            in_loop: false,
            facts: Facts::default(),
        }
    }

    pub fn insert_local(&mut self, name: String, scheme: Scheme) {
        self.scopes.last_mut().unwrap().insert(name, scheme);
    }

    pub fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    pub fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    /// The type of the block's value, which stands where `expected` is wanted.
    pub fn check_block(
        &mut self,
        block: &Block,
        expected: Option<&InferType>,
    ) -> Result<InferType, TypeError> {
        self.push_scope();
        for stmt in &block.statements {
            self.check_statement(stmt)?;
        }
        let result = match &block.trailing_expression {
            Some(expr) => self.infer(expr, expected)?,
            // It never gets to have a value, so it fits everywhere.
            None if block_diverges(block) => self.solver.fresh_var(),
            None => InferType::Con("Unit".into()),
        };
        self.pop_scope();
        Ok(self.solver.apply(&result))
    }

    fn check_loop_body(&mut self, body: &Block) -> Result<(), TypeError> {
        let outer = std::mem::replace(&mut self.in_loop, true);
        self.check_block(body, None)?;
        self.in_loop = outer;
        Ok(())
    }

    // ── Values and the places they go to ──────────────────────────────────────

    /// Checks that `expr` can be used where a value of type `expected` belongs.
    fn check(&mut self, expr: &Expression, expected: &InferType) -> Result<(), TypeError> {
        let actual = self.infer(expr, Some(expected))?;
        self.fits_at(expr, &actual, expected)
    }

    /// Like `fits` for the value of `expr`, which may also go where its interface is wanted.
    fn fits_at(&mut self, expr: &Expression, actual: &InferType, expected: &InferType) -> Result<(), TypeError> {
        let (actual, expected) = (self.solver.apply(actual), self.solver.apply(expected));
        let Some(interface) = self.interface_of(&expected) else { return self.fits(&actual, &expected, expr.span) };
        if actual == expected || matches!(actual, InferType::Var(_)) {
            return self.fits(&actual, &expected, expr.span);
        }
        if !self.implements(&actual, &interface, &[], 0) {
            return self.lacks_interface(&actual, &interface, expr.span);
        }
        self.facts.into_interface.insert(expr.id, (interface, actual));
        Ok(())
    }

    fn lacks_interface(&self, ty: &InferType, interface: &str, span: Span) -> Result<(), TypeError> {
        let (ty, interface) = (ty.display(&self.solver), plain_name(interface));
        rule(
            "interface not implemented",
            span,
            format!("`{ty}` is not a `{interface}`: write `impl {interface} for {ty} {{ ... }}`"),
        )
    }

    fn interface_of(&self, ty: &InferType) -> Option<String> {
        match ty {
            InferType::Con(name) if self.registry.interfaces.contains_key(name) => Some(name.clone()),
            _ => None,
        }
    }

    /// Runs `attempt`, and forgets what it found out about types unless it succeeds.
    fn attempt<T, E>(&mut self, attempt: impl FnOnce(&mut Self) -> Result<T, E>) -> Result<T, E> {
        let before = self.solver.subst.clone();
        let result = attempt(self);
        if result.is_err() {
            self.solver.subst = before;
        }
        result
    }

    /// Whether `ty` has the interface, with these type arguments.
    pub fn implements(&mut self, ty: &InferType, interface: &str, args: &[InferType], depth: usize) -> bool {
        let ty = self.solver.apply(ty);
        if depth > 20 || ty == InferType::Con(interface.to_string()) {
            return depth <= 20;
        }
        let impls: Vec<_> = self.registry.impls.iter()
            .filter(|(of, own, _)| of.node.name == interface && Some(own.node.name.as_str()) == head(&ty))
            .cloned()
            .collect();
        impls.into_iter().any(|(of, own, generics)| {
            self.attempt(|s| {
                let (vars, _) = s.type_params(&generics);
                let own = s.lower_type(&own, &vars)?;
                s.solver.unify(&own, &ty, None)?;
                for (of, wanted) in of.node.generic_args.iter().zip(args) {
                    let of = s.lower_type(of, &vars)?;
                    s.solver.unify(&of, wanted, None)?;
                }
                match s.missing_bound(&generics, &vars, depth + 1)? {
                    Some(_) => rule("", Span::default(), String::new()),
                    None => Ok(()),
                }
            })
            .is_ok()
        })
    }

    /// The first type parameter, by name, with a type that lacks an interface it needs.
    pub fn missing_bound(
        &mut self,
        generics: &[GenericParam],
        vars: &HashMap<String, TypeVarId>,
        depth: usize,
    ) -> Result<Option<(String, String)>, TypeError> {
        for generic in generics {
            let name = &generic.node.name.name;
            let ty = self.solver.apply(&InferType::Var(vars[name]));
            for bound in &generic.node.bounds {
                let bound = &bound.node.type_name;
                if !self.registry.interfaces.contains_key(&bound.node.name) {
                    return rule("not an interface", bound.span, format!("`{}` is not an interface", plain_name(&bound.node.name)));
                }
                let args = bound.node.generic_args.iter().map(|arg| self.lower_type(arg, vars)).collect::<Result<Vec<_>, _>>()?;
                if !self.implements(&ty, &bound.node.name, &args, depth) {
                    return Ok(Some((name.clone(), plain_name(&bound.node.name).to_string())));
                }
            }
        }
        Ok(None)
    }

    /// New type variables for the parameters, by name and in order.
    fn type_params(&mut self, generics: &[GenericParam]) -> (HashMap<String, TypeVarId>, Vec<TypeVarId>) {
        let mut ordered = vec![];
        for _ in generics {
            let InferType::Var(id) = self.solver.fresh_var() else { unreachable!() };
            ordered.push(id);
        }
        let names = generics.iter().map(|g| g.node.name.name.clone());
        (names.zip(ordered.iter().copied()).collect(), ordered)
    }

    /// Like unify, but a number may also go to a wider type of its family.
    fn fits(&mut self, actual: &InferType, expected: &InferType, span: Span) -> Result<(), TypeError> {
        let actual = self.solver.apply(actual);
        let expected = self.solver.apply(expected);
        match wider(&actual, &expected) {
            Some(wide) if wide == expected => Ok(()),
            Some(_) => {
                let (from, to) = (actual.display(&self.solver), expected.display(&self.solver));
                rule(
                    "mismatched types",
                    span,
                    format!("expected `{to}`, found `{from}`, which may not fit: write `as {to}` to cut it"),
                )
            }
            None => self.solver.unify(&expected, &actual, Some(span)),
        }
    }

    /// The one type that values of type `a` and `b` can both have.
    fn join(&mut self, a: &InferType, b: &InferType, span: Span) -> Result<InferType, TypeError> {
        let (a, b) = (self.solver.apply(a), self.solver.apply(b));
        if let Some(wide) = wider(&a, &b) {
            return Ok(wide);
        }
        self.solver.unify(&a, &b, Some(span))?;
        Ok(self.solver.apply(&a))
    }

    /// The type of all `arms`, whose values go where `expected` is wanted.
    fn check_arms(
        &mut self,
        scrutinee: &InferType,
        arms: &[MatchArm],
        span: Span,
        expected: Option<&InferType>,
    ) -> Result<InferType, TypeError> {
        let mut result: Option<InferType> = None;
        for arm in arms {
            self.push_scope();
            self.bind_pattern(&arm.node.pattern, scrutinee)?;
            if let Some(guard) = &arm.node.guard {
                self.check(guard, &InferType::Con("Bool".into()))?;
            }
            let ty = self.infer(&arm.node.body, expected)?;
            self.pop_scope();
            if expr_diverges(&arm.node.body) {
                continue;
            }
            result = Some(match (result, expected.map(|t| self.solver.apply(t))) {
                (_, Some(place)) if !matches!(place, InferType::Var(_)) => {
                    self.fits_at(&arm.node.body, &ty, &place)?;
                    place
                }
                (Some(so_far), _) => self.join(&so_far, &ty, arm.node.body.span)?,
                (None, _) => ty,
            });
        }
        self.check_all_covered(scrutinee, arms, span)?;
        Ok(result.unwrap_or_else(|| self.solver.fresh_var()))
    }

    fn check_all_covered(
        &mut self,
        scrutinee: &InferType,
        arms: &[MatchArm],
        span: Span,
    ) -> Result<(), TypeError> {
        // A guard can be false, so its arm does not cover anything for sure.
        let patterns: Vec<&Pattern> = arms
            .iter()
            .filter(|arm| arm.node.guard.is_none())
            .map(|arm| &arm.node.pattern)
            .collect();
        match self.not_covered(&patterns, scrutinee) {
            Some(missing) => rule(
                "match leaves out a case",
                span,
                format!("`{missing}` is not handled: add an arm for it, or `_ =>` for all the rest"),
            ),
            None => Ok(()),
        }
    }

    /// A value of type `ty` that no pattern matches, written as a pattern.
    fn not_covered(&self, patterns: &[&Pattern], ty: &InferType) -> Option<String> {
        let rows = patterns.iter().map(|p| vec![*p]).collect();
        self.missing(rows, &[self.solver.apply(ty)]).map(|mut missing| missing.remove(0))
    }

    /// Values of these types, one for each column, that no row matches. Looks at the kinds
    /// of values in the first column one after another: "Warnings for pattern matching"
    /// (Maranget, 2007).
    fn missing(&self, rows: Vec<Vec<&Pattern>>, types: &[InferType]) -> Option<Vec<String>> {
        let Some((ty, other_types)) = types.split_first() else {
            return rows.is_empty().then(Vec::new);
        };
        // `a | b` is two rows, and a name matches everything.
        let mut flat: Vec<(Option<&PatternKind>, Vec<&Pattern>)> = vec![];
        for row in rows {
            let (first, rest) = row.split_first().expect("as many as there are types");
            let mut either = vec![*first];
            while let Some(pattern) = either.pop() {
                match &pattern.node {
                    PatternKind::Or(a, b) => either.extend([&**b, &**a]),
                    PatternKind::Wildcard | PatternKind::Identifier(_) | PatternKind::Rest(_) => flat.push((None, rest.to_vec())),
                    PatternKind::Guard { .. } => {}
                    other => flat.push((Some(other), rest.to_vec())),
                }
            }
        }
        let any = Spanned::new_dummy(PatternKind::Wildcard, Span::default());
        // What is missing if the first value is of one kind, which holds values of types `held`.
        // `parts` tells what a pattern of that kind says about them.
        let of_kind = |held: &[InferType], parts: &dyn Fn(&PatternKind) -> Option<Vec<Option<Pattern>>>| {
            let owned: Vec<(Vec<Option<Pattern>>, &Vec<&Pattern>)> = flat.iter()
                .filter_map(|(first, rest)| Some((first.map_or_else(|| Some(vec![None; held.len()]), |p| parts(p))?, rest)))
                .collect();
            let rows = owned.iter().map(|(held, rest)| {
                held.iter().map(|p| p.as_ref().unwrap_or(&any)).chain(rest.iter().copied()).collect()
            });
            let types: Vec<_> = held.iter().chain(other_types).map(|ty| self.solver.apply(ty)).collect();
            let mut missing = self.missing(rows.collect(), &types)?;
            let rest = missing.split_off(held.len());
            Some((missing, rest))
        };
        let joined = |first: String, rest: Vec<String>| std::iter::once(first).chain(rest).collect::<Vec<_>>();

        if flat.iter().all(|(first, _)| first.is_none()) {
            return of_kind(&[], &|_| None).map(|(_, rest)| joined("_".into(), rest));
        }
        if *ty == InferType::Con("Bool".into()) {
            return [true, false].into_iter().find_map(|value| {
                let same = |p: &PatternKind| {
                    matches!(p, PatternKind::Literal(Literal { kind: LiteralKind::Bool(b), .. }) if *b == value).then(Vec::new)
                };
                of_kind(&[], &same).map(|(_, rest)| joined(value.to_string(), rest))
            });
        }
        if let Some(elem) = self.array_elem_type(ty) {
            let split = |p: &PatternKind| match p {
                PatternKind::Array(items) => {
                    let rest = items.iter().position(|p| matches!(p.node, PatternKind::Rest(_)));
                    Some((items.clone(), rest))
                }
                _ => None,
            };
            // Arrays longer than every pattern are all alike.
            let longest = flat.iter().filter_map(|(first, _)| split((*first)?)).map(|(items, _)| items.len()).max();
            return (0..=longest.unwrap_or(0) + 1).find_map(|len| {
                let parts = |p: &PatternKind| {
                    let (mut items, rest) = split(p)?;
                    match rest {
                        Some(at) if items.len() <= len + 1 => {
                            items.splice(at..=at, std::iter::repeat_n(any.clone(), len + 1 - items.len()));
                        }
                        _ if items.len() == len => {}
                        _ => return None,
                    }
                    Some(items.into_iter().map(Some).collect())
                };
                let (held, rest) = of_kind(&vec![elem.clone(); len], &parts)?;
                Some(joined(format!("[{}]", held.join(", ")), rest))
            });
        }
        if let Some(fields) = self.fields_of(ty) {
            let types: Vec<_> = fields.iter().map(|(_, ty)| ty.clone()).collect();
            let parts = |p: &PatternKind| match p {
                PatternKind::Struct { fields: given, .. } => Some(
                    fields.iter().map(|(name, _)| given.iter().find(|(f, _)| f.name == *name).map(|(_, p)| p.clone())).collect(),
                ),
                _ => None,
            };
            let (held, rest) = of_kind(&types, &parts)?;
            let name = ty.display(&self.solver);
            if name.starts_with('(') {
                return Some(joined(format!("({})", held.join(", ")), rest));
            }
            let named = fields.iter().zip(&held).filter(|(_, held)| *held != "_");
            let named: Vec<String> = named.map(|((name, _), held)| format!("{name}: {held}, ")).collect();
            return Some(joined(format!("{} {{ {}.. }}", name.split('<').next().unwrap_or_default(), named.concat()), rest));
        }
        let mut variants: Vec<_> = self
            .registry
            .enum_variants
            .iter()
            .filter(|(_, (owner, _, _))| Some(owner.as_str()) == head(ty))
            .collect();
        if variants.is_empty() {
            // Numbers and texts: there is always another one.
            return of_kind(&[], &|_| None).map(|(_, rest)| joined("_".into(), rest));
        }
        variants.sort_by_key(|(name, _)| name.as_str());
        variants.into_iter().find_map(|(name, (_, _, payload))| {
            let held: Vec<_> = payload.iter().map(|payload| self.enum_payload(ty, payload)).collect();
            let parts = |p: &PatternKind| match p {
                PatternKind::EnumVariant { variant_name, payload, .. } if variant_name.name == *name => {
                    Some(held.iter().map(|_| payload.as_deref().cloned()).collect())
                }
                _ => None,
            };
            let (held, rest) = of_kind(&held, &parts)?;
            let name = plain_name(name);
            Some(joined(match held.first() {
                // `Move { x: 1, .. }` and `Two(1, _)`, as they are written.
                Some(held) if held.starts_with('(') => format!("{name}{held}"),
                Some(held) if held.starts_with("fields {") => held.replacen("fields", name, 1),
                Some(held) => format!("{name}({held})"),
                None => name.to_string(),
            }, rest))
        })
    }

    /// The fields of a struct or tuple, in the order of their names.
    fn fields_of(&self, ty: &InferType) -> Option<Vec<(String, InferType)>> {
        let mut fields: Vec<_> = match self.solver.apply(ty) {
            InferType::App(name, args) if name == "Tuple" => {
                return Some(args.into_iter().enumerate().map(|(i, ty)| (i.to_string(), ty)).collect());
            }
            InferType::App(name, args) => {
                let vars = self.registry.struct_vars.get(&name)?.iter().copied().zip(args).collect();
                let fields = self.registry.struct_fields.get(&name)?.iter();
                fields.map(|(field, ty)| (field.clone(), Self::substitute_ty(ty, &vars))).collect()
            }
            InferType::Con(name) => self.registry.struct_fields.get(&name)?.clone().into_iter().collect(),
            _ => return None,
        };
        fields.sort_by_key(|(name, _)| (name.parse::<usize>().unwrap_or(0), name.clone()));
        Some(fields)
    }

    /// The type a variant holds, for this use of a generic enum.
    fn enum_payload(&self, enum_ty: &InferType, payload: &InferType) -> InferType {
        match enum_ty {
            InferType::App(name, args) => {
                Self::substitute_ty(payload, &self.build_enum_var_mapping(name, args))
            }
            _ => payload.clone(),
        }
    }

    fn check_fields(
        &mut self,
        owner: &InferType,
        given: &[(Identifier, Expression)],
    ) -> Result<(), TypeError> {
        for (i, (field, value)) in given.iter().enumerate() {
            if given[..i].iter().any(|(other, _)| other.name == field.name) {
                return rule("field given twice", field.span, format!("`{}` already has a value", field.name));
            }
            let ty = self.field_type(owner, field)?;
            self.check(value, &ty)?;
        }
        Ok(())
    }

    fn field_type(&self, owner: &InferType, field: &Identifier) -> Result<InferType, TypeError> {
        let owner = self.solver.apply(owner);
        if let InferType::Var(_) = owner {
            return self.unknown_type(field.span);
        }
        let fields = self.fields_of(&owner).unwrap_or_default();
        if let Some((_, ty)) = fields.iter().find(|(name, _)| *name == field.name) {
            return Ok(ty.clone());
        }
        let names: Vec<&str> = fields.iter().map(|(name, _)| name.as_str()).collect();
        let has = match names.as_slice() {
            [] => "it has no fields".to_string(),
            _ => format!("it has `{}`", names.join("`, `")),
        };
        rule("no such field", field.span, format!("`{}` has no field `{}`: {has}", owner.display(&self.solver), field.name))
    }

    fn unknown_type<T>(&self, span: Span) -> Result<T, TypeError> {
        rule("type not known yet", span, "write the type of this value where it is declared, as in `|x: Int32|` or `let xs: [Int32]`".into())
    }

    pub fn reset(&mut self) {
        self.solver = Solver::new();
        self.registry = Registry::default();
        self.scopes = vec![HashMap::new()];
        self.current_return = None;
        self.types.clear();
        self.facts = Facts::default();
        self.specializations.clear();
    }

    pub fn types(&self) -> &HashMap<NodeId, InferType> {
        &self.types
    }

    fn debug_types_enabled() -> bool {
        std::env::var_os("TY_DEBUG_TYPES").is_some()
    }

    fn debug_type_event(&self, event: &str, span: Span, ty: &InferType) {
        if Self::debug_types_enabled() {
            eprintln!(
                "[ty-debug] {} @ {}:{}-{}:{} => {:?}",
                event, span.line, span.col, span.line, span.end, ty
            );
        }
    }

    fn debug_type_note(&self, event: &str) {
        if Self::debug_types_enabled() {
            eprintln!("[ty-debug] {}", event);
        }
    }

    pub fn seed_builtins(&mut self) {
        for (alias, imported) in [
            ("__ty_buf_new", "ty_buf_new"),
            ("__ty_buf_push_str", "ty_buf_push_str"),
            ("__ty_buf_into_str", "ty_buf_into_str"),
        ] {
            if let Some(scheme) = self.lookup(imported).cloned() {
                self.set_global(alias.into(), scheme);
            }
        }
    }

    pub fn check_module(&mut self, module: &Module) -> Result<(), TypeError> {
        self.declare_module(module)?;
        for decl in &module.declarations {
            if let DeclarationKind::Function { name, .. } = &decl.node {
                self.check_function(name, decl)?;
            }
        }
        self.finalize_types();
        Ok(())
    }

    /// Everything that function bodies can name.
    pub fn declare_module(&mut self, module: &Module) -> Result<(), TypeError> {
        self.reset();
        check_types_end(module)?;
        self.collect_type_info(module)?;
        self.predeclare_functions(module)?;
        self.seed_builtins();
        for decl in &module.declarations {
            if let DeclarationKind::Const { type_annotation, initializer, .. } = &decl.node {
                self.check_initializer(type_annotation.as_ref(), initializer)?;
            }
        }
        Ok(())
    }

    pub fn finalize_types(&mut self) {
        let keys: Vec<NodeId> = self.types.keys().cloned().collect();
        for k in keys {
            if let Some(ty) = self.types.get(&k).cloned() {
                self.types.insert(k, self.solver.apply(&ty));
            }
        }
    }

    pub fn lower_function_signature(
        &mut self,
        decl: &Declaration,
    ) -> Result<(Scheme, Vec<InferType>, InferType, InferType), TypeError> {
        let (generics, params, return_type) = match &decl.node {
            DeclarationKind::Function {
                generics,
                params,
                return_type,
                ..
            } => (generics, params, return_type),
            _ => unreachable!(),
        };

        let (generic_vars, ordered) = self.type_params(generics);
        if let (false, DeclarationKind::Function { name, .. }) = (generics.is_empty(), &decl.node) {
            self.registry.generic_fns.insert(name.name.clone(), ordered);
        }

        let mut param_tys = Vec::new();
        for param in params {
            param_tys.push(self.lower_type(&param.type_annotation, &generic_vars)?);
        }

        let ret_ty = match return_type {
            Some(ty) => self.lower_type(ty, &generic_vars)?,
            None => InferType::Con("Unit".into()),
        };

        let fn_ty = InferType::Fn(param_tys.clone(), Box::new(ret_ty.clone()));
        let scheme = self.generalize(&fn_ty, None);
        Ok((scheme, param_tys, ret_ty, fn_ty))
    }

    pub fn check_function(
        &mut self,
        name: &Identifier,
        decl: &Declaration,
    ) -> Result<(), TypeError> {
        let (scheme, param_tys, ret_ty, fn_ty) = self.lower_function_signature(decl)?;
        self.set_global(name.name.clone(), scheme);

        match &decl.node {
            DeclarationKind::Function { params, body, .. } => {
                self.current_return = Some(ret_ty.clone());
                self.push_scope();
                for (param, ty) in params.iter().zip(param_tys.iter()) {
                    self.insert_local(param.name.name.clone(), Scheme::mono(ty.clone()));
                }
                self.check_block(body, None)?;
                self.pop_scope();
                self.current_return = None;
                if ret_ty != InferType::Con("Unit".into()) && !block_diverges(body) {
                    return rule(
                        "missing return",
                        name.span,
                        format!(
                            "`{}` must return a value of type `{}`, but can reach its end without one",
                            plain_name(&name.name),
                            ret_ty.display(&self.solver)
                        ),
                    );
                }
            }
            _ => unreachable!(),
        };

        let final_ty = self.solver.apply(&fn_ty);
        let final_scheme = self.generalize(&final_ty, Some(&name.name));
        self.set_global(name.name.clone(), final_scheme);
        Ok(())
    }

    pub fn predeclare_functions(&mut self, module: &Module) -> Result<(), TypeError> {
        for decl in &module.declarations {
            match &decl.node {
                DeclarationKind::Function { name, .. } => {
                    let (scheme, _, _, _) = self.lower_function_signature(decl)?;
                    self.set_global(name.name.clone(), scheme);
                }
                // A value of an interface has its methods.
                DeclarationKind::Interface { name, generics, methods } if generics.is_empty() => {
                    let own = TypeKind { name: name.name.clone(), generic_args: vec![] };
                    for sig in methods.iter().filter(|sig| sig.node.generics.is_empty()) {
                        let sig = crate::expand::with_self(sig, &own);
                        let params = sig.params.iter().map(|p| self.lower_type(&p.type_annotation, &HashMap::new())).collect::<Result<_, _>>()?;
                        let ret = sig.return_type.as_ref().map(|ty| self.lower_type(ty, &HashMap::new())).transpose()?;
                        let ret = ret.unwrap_or_else(|| InferType::Con("Unit".into()));
                        let symbol = format!("__ty_method__{}__{}", name.name, sig.name.name);
                        self.set_global(symbol, Scheme::mono(InferType::Fn(params, Box::new(ret))));
                    }
                }
                DeclarationKind::UnsafeOrExtern(uoe) => {
                    if let UnsafeOrExternKind::Extern { declarations, .. } = &uoe.node {
                        for sig in declarations {
                            let FunctionSignatureKind {
                                name,
                                generics,
                                params,
                                return_type,
                                out_result,
                                ..
                            } = &sig.node;
                            if name.name.contains("ty_str_byte")
                                || name.name.starts_with("ty_buf_push")
                            {
                            }
                            let mut generic_vars = HashMap::new();
                            for g in generics {
                                generic_vars.insert(g.node.name.name.clone(), {
                                    let var = self.solver.fresh_rigid_var();
                                    if let InferType::Var(id) = var {
                                        id
                                    } else {
                                        unreachable!()
                                    }
                                });
                            }
                            let (effective_params, effective_ret) = if *out_result {
                                // out_result=true means the stored params/return_type ARE
                                // already the Typhoon-level signature; register as-is.
                                (params.clone(), return_type.clone())
                            } else if params.last().map(|p| p.name.name == "out") == Some(true)
                                && return_type.is_none()
                            {
                                // Raw C-ABI shape snuck in without @ty_sig: strip the trailing
                                // out-param and use its type as the return.
                                let mut ps = params.clone();
                                let out_param = ps.pop().unwrap();
                                (ps, Some(out_param.type_annotation))
                            } else {
                                (params.clone(), return_type.clone())
                            };

                            let param_tys: Vec<InferType> = effective_params
                                .iter()
                                .map(|p| self.lower_type(&p.type_annotation, &generic_vars))
                                .collect::<Result<_, _>>()?;
                            let ret_ty = match &effective_ret {
                                Some(ty) => self.lower_type(ty, &generic_vars)?,
                                None => InferType::Con("Unit".into()),
                            };
                            let fn_ty = InferType::Fn(param_tys.clone(), Box::new(ret_ty.clone()));
                            self.debug_type_note(&format!(
                                "predeclare extern `{}` params={:?} ret={:?}",
                                name.name, param_tys, ret_ty
                            ));
                            let scheme = self.generalize(&fn_ty, None);
                            self.set_global(name.name.clone(), scheme);
                            self.registry.extern_fns.insert(name.name.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn collect_type_info(&mut self, module: &Module) -> Result<(), TypeError> {
        for decl in &module.declarations {
            match &decl.node {
                DeclarationKind::Struct { name, generics, .. } | DeclarationKind::Enum { name, generics, .. } => {
                    self.registry.arity.insert(name.name.clone(), generics.len());
                }
                DeclarationKind::Interface { name, generics, .. } => {
                    self.registry.interfaces.insert(name.name.clone(), generics.len());
                    self.registry.arity.insert(name.name.clone(), generics.len());
                }
                DeclarationKind::Impl { trait_name, type_name, generics, .. } => {
                    self.registry.impls.push((trait_name.clone(), type_name.clone(), generics.clone()));
                }
                _ => {}
            }
        }
        for decl in &module.declarations {
            match &decl.node {
                DeclarationKind::Struct {
                    name,
                    generics,
                    fields,
                    ..
                } => {
                    let (generic_vars, ordered) = self.type_params(generics);
                    if !generics.is_empty() {
                        self.registry.struct_vars.insert(name.name.clone(), ordered);
                    }
                    let mut map = HashMap::new();
                    for (field_id, field_ty) in fields {
                        let lowered = self.lower_type(field_ty, &generic_vars)?;
                        map.insert(field_id.name.clone(), lowered);
                    }
                    self.registry.struct_fields.insert(name.name.clone(), map);
                }
                DeclarationKind::Enum {
                    name,
                    generics,
                    variants,
                } => {
                    let (generic_vars, ordered_vars) = self.type_params(generics);
                    let enum_ty = if generic_vars.is_empty() {
                        InferType::Con(name.name.clone())
                    } else {
                        InferType::App(
                            name.name.clone(),
                            ordered_vars.iter().map(|id| InferType::Var(*id)).collect(),
                        )
                    };
                    for variant in variants {
                        let variant_name = variant.node.name.name.clone();
                        let payload_ty = match &variant.node.payload {
                            None => None,
                            Some(p) => match &p.node {
                                EnumVariantPayloadKind::Tuple(types) if types.len() == 1 => {
                                    Some(self.lower_type(&types[0], &generic_vars)?)
                                }
                                EnumVariantPayloadKind::Unit(ty) => {
                                    Some(self.lower_type(ty, &generic_vars)?)
                                }
                                EnumVariantPayloadKind::Tuple(_)
                                | EnumVariantPayloadKind::Struct(_) => {
                                    Some(self.solver.fresh_var())
                                }
                            },
                        };
                        self.registry.enum_variants.insert(
                            variant_name.clone(),
                            (name.name.clone(), ordered_vars.clone(), payload_ty.clone()),
                        );
                        if let Some(ref inner) = payload_ty {
                            self.set_global(
                                variant_name.clone(),
                                Scheme {
                                    vars: ordered_vars.clone(),
                                    ty: InferType::Fn(
                                        vec![inner.clone()],
                                        Box::new(enum_ty.clone()),
                                    ),
                                },
                            );
                        } else {
                            self.set_global(
                                variant_name.clone(),
                                Scheme { vars: ordered_vars.clone(), ty: enum_ty.clone() },
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn set_global(&mut self, name: String, scheme: Scheme) {
        self.scopes.first_mut().unwrap().insert(name, scheme);
    }

    pub fn lookup(&self, name: &str) -> Option<&Scheme> {
        for scope in self.scopes.iter().rev() {
            if let Some(scheme) = scope.get(name) {
                return Some(scheme);
            }
        }
        None
    }

    fn make_enum_ty(&self, variant: &str, inner: InferType) -> InferType {
        // Look up enum name from variant
        let Some((enum_name, _, _)) = self.registry.enum_variants.get(variant) else {
            // Fallback: if we don't have variant info, assume it's the variant name itself
            // This shouldn't happen for well-formed code
            return InferType::App(variant.to_string(), vec![inner]);
        };
        InferType::App(enum_name.clone(), vec![inner])
    }

    fn array_elem_type(&self, ty: &InferType) -> Option<InferType> {
        match self.solver.apply(ty) {
            InferType::App(name, args) if name == "Array" && args.len() == 1 => {
                Some(args[0].clone())
            }
            _ => None,
        }
    }

    pub fn bind_pattern(
        &mut self,
        pattern: &Pattern,
        expected: &InferType,
    ) -> Result<(), TypeError> {
        self.types.insert(pattern.id, self.solver.apply(expected));
        match &pattern.node {
            PatternKind::Wildcard => Ok(()),
            PatternKind::Identifier(id) => {
                let bound_ty = self.solver.apply(expected);
                self.debug_type_event(
                    &format!("bind pattern `{}`", id.name),
                    pattern.span,
                    &bound_ty,
                );
                // For the ownership check, which copies numbers and moves the rest.
                self.types.insert(pattern.id, bound_ty.clone());
                self.insert_local(id.name.clone(), Scheme::mono(bound_ty));
                Ok(())
            }
            PatternKind::Literal(lit) => {
                let ty = self.literal_type(lit, Some(expected))?;
                self.solver.unify(expected, &ty, Some(pattern.span))
            }
            PatternKind::Or(left, right) => {
                let names = |pattern: &Pattern| {
                    let mut binders = HashMap::new();
                    pattern.collect_binders(&mut binders);
                    binders.into_keys().collect::<HashSet<_>>()
                };
                let (on_left, on_right) = (names(left), names(right));
                if let Some(name) = on_left.symmetric_difference(&on_right).next() {
                    return rule(
                        "name bound on one side only",
                        pattern.span,
                        format!("`{name}` must be in both patterns of `|`, or it has no value"),
                    );
                }
                self.bind_pattern(left, expected)?;
                let left_types: Vec<_> = on_left.iter().filter_map(|n| self.lookup(n).cloned()).collect();
                self.bind_pattern(right, expected)?;
                for (name, left_ty) in on_left.iter().zip(left_types) {
                    if let Some(right_ty) = self.lookup(name).cloned() {
                        self.solver.unify(&left_ty.ty, &right_ty.ty, Some(pattern.span))?;
                    }
                }
                Ok(())
            }
            PatternKind::Guard { pattern, guard } => {
                self.bind_pattern(pattern, expected)?;
                self.check(guard, &InferType::Con("Bool".into()))
            }
            PatternKind::EnumVariant { variant_name, payload, .. } => {
                let name = &variant_name.name;
                let Some((enum_name, vars, holds)) = self.registry.enum_variants.get(name).cloned() else {
                    return rule(
                        "unknown variant",
                        variant_name.span,
                        format!(
                            "no enum here has a variant `{0}`; to use one from elsewhere, import it: `use path::{0};`",
                            plain_name(name)
                        ),
                    );
                };
                let args: Vec<_> = vars.iter().map(|_| self.solver.fresh_var()).collect();
                let enum_ty = if args.is_empty() {
                    InferType::Con(enum_name)
                } else {
                    InferType::App(enum_name, args)
                };
                let shown = plain_name(name);
                if self.solver.unify(expected, &enum_ty, Some(pattern.span)).is_err() {
                    let (InferType::Con(owner) | InferType::App(owner, _)) = &enum_ty else { unreachable!() };
                    return rule(
                        "variant of another type",
                        pattern.span,
                        format!(
                            "`{shown}` belongs to `{}`, but this value is `{}`",
                            plain_name(owner),
                            self.solver.apply(expected).display(&self.solver)
                        ),
                    );
                }
                match (payload, holds) {
                    (Some(inner), Some(holds)) => {
                        let holds = self.enum_payload(&enum_ty, &holds);
                        self.bind_pattern(inner, &holds)
                    }
                    (None, None) => Ok(()),
                    (Some(inner), None) => rule(
                        "variant without a value",
                        inner.span,
                        format!("`{shown}` holds no value: write only `{shown}`"),
                    ),
                    (None, Some(_)) => rule(
                        "variant with a value",
                        pattern.span,
                        format!("`{shown}` holds a value: write `{shown}(_)` to ignore it"),
                    ),
                }
            }
            PatternKind::Struct { struct_name, fields, ignore_rest } => {
                let name = &struct_name.name;
                let owner = if name == "Tuple" {
                    InferType::App(name.clone(), fields.iter().map(|_| self.solver.fresh_var()).collect())
                } else if self.registry.struct_fields.contains_key(name) {
                    self.new_struct(name)
                } else {
                    return rule("unknown struct", struct_name.span, format!("there is no struct or variant `{}` with fields here", plain_name(name)));
                };
                if self.solver.unify(expected, &owner, Some(pattern.span)).is_err() {
                    let found = self.solver.apply(expected).display(&self.solver);
                    let message = match name.as_str() {
                        "Tuple" => format!("this pattern is for {} values together, but this value is `{found}`", fields.len()),
                        _ => format!("this pattern is for `{}`, but this value is `{found}`", plain_name(name)),
                    };
                    return rule("pattern of another type", pattern.span, message);
                }
                for (i, (field, inner)) in fields.iter().enumerate() {
                    if fields[..i].iter().any(|(other, _)| other.name == field.name) {
                        return rule("field given twice", field.span, format!("`{}` already has a pattern", field.name));
                    }
                    let ty = self.field_type(&owner, field)?;
                    self.bind_pattern(inner, &ty)?;
                }
                let all = self.fields_of(&owner).unwrap_or_default();
                let left: Vec<String> = all.into_iter().map(|(name, _)| name).filter(|name| !fields.iter().any(|(f, _)| f.name == *name)).collect();
                if !ignore_rest && !left.is_empty() {
                    return rule("field left out", pattern.span, format!("name `{}` too, or write `..` to ignore the other fields", left.join("`, `")));
                }
                Ok(())
            }
            PatternKind::Array(items) => {
                let elem = self.solver.fresh_var();
                let array = InferType::App("Array".into(), vec![elem.clone()]);
                if self.solver.unify(expected, &array, Some(pattern.span)).is_err() {
                    let found = self.solver.apply(expected).display(&self.solver);
                    return rule("pattern of another type", pattern.span, format!("this pattern is for an array, but this value is `{found}`"));
                }
                items.iter().try_for_each(|item| match &item.node {
                    PatternKind::Rest(rest) => self.bind_pattern(rest, &array),
                    _ => self.bind_pattern(item, &elem),
                })
            }
            PatternKind::Rest(inner) => self.bind_pattern(inner, expected),
        }
    }

    /// The type of a literal. A number without a suffix takes the type of the
    /// place it stands in, if that is a number type of the same family.
    fn literal_type(
        &mut self,
        lit: &Literal,
        expected: Option<&InferType>,
    ) -> Result<InferType, TypeError> {
        let expected = expected.map(|t| self.solver.apply(t));
        let ty = match &lit.kind {
            LiteralKind::Int(value, suffix) => {
                let ty = match suffix.as_deref() {
                    Some("i8") => InferType::Con("Int8".into()),
                    Some("i16") => InferType::Con("Int16".into()),
                    Some("i32") => InferType::Con("Int32".into()),
                    Some("i64") => InferType::Con("Int64".into()),
                    Some("u8") => InferType::Con("Byte".into()),
                    _ => expected
                        .filter(|t| int_range(t).is_some())
                        .unwrap_or_else(|| InferType::Con("Int32".into())),
                };
                let (min, max) = int_range(&ty).unwrap();
                if !(min..=max).contains(value) {
                    return rule(
                        "number out of range",
                        lit.span,
                        format!("`{value}` does not fit in `{}` ({min} to {max})", ty.display(&self.solver)),
                    );
                }
                ty
            }
            LiteralKind::Float(_, suffix) => match suffix.as_deref() {
                Some("f16") => InferType::Con("Float16".into()),
                Some("f32") => InferType::Con("Float32".into()),
                Some("f64") => InferType::Con("Float64".into()),
                _ => expected.filter(is_float).unwrap_or_else(|| InferType::Con("Float32".into())),
            },
            LiteralKind::Bool(_) => InferType::Con("Bool".into()),
            LiteralKind::Str(_) => InferType::Con("Str".into()),
            LiteralKind::Array(items) => {
                let wanted = expected
                    .and_then(|t| self.array_elem_type(&t))
                    .filter(|t| !matches!(t, InferType::Var(_)));
                let mut elem = wanted.clone().unwrap_or_else(|| self.solver.fresh_var());
                for item in items {
                    if wanted.is_some() {
                        self.check(item, &elem)?;
                    } else {
                        let ty = self.infer(item, None)?;
                        elem = self.join(&elem, &ty, item.span)?;
                    }
                }
                InferType::App("Array".into(), vec![elem])
            }
        };
        Ok(ty)
    }

    /// Both operands of an arithmetic operator or a comparison. A plain number
    /// next to a typed one gets its type: `b + 1` is an Int8 if `b` is.
    fn infer_operands(
        &mut self,
        op: &Operator,
        left: &Expression,
        right: &Expression,
        expected: Option<&InferType>,
    ) -> Result<(InferType, InferType), TypeError> {
        let near = |other: &InferType, number: &LiteralKind| match number {
            LiteralKind::Int(value, _) => {
                int_range(other).is_some_and(|(min, max)| (min..=max).contains(value))
            }
            _ => is_float(other),
        };
        let shift = matches!(op, Operator::Shl | Operator::Shr);
        Ok(match (plain_number(left), plain_number(right)) {
            (Some(number), None) if !shift => {
                let right_ty = self.infer(right, expected)?;
                let place = Some(&right_ty).filter(|t| near(t, number));
                (self.infer(left, place)?, right_ty)
            }
            (None, Some(number)) => {
                let left_ty = self.infer(left, expected)?;
                let elem = self.array_elem_type(&left_ty);
                let place = Some(elem.as_ref().unwrap_or(&left_ty)).filter(|t| near(t, number));
                let right_ty = self.infer(right, place)?;
                (left_ty, right_ty)
            }
            _ => {
                let left_ty = self.infer(left, expected)?;
                // `xs + f(x)`: the arguments tell what a function of a program returns.
                let call = matches!(&right.node, ExpressionKind::Call { func, .. }
                    if !matches!(&func.node, ExpressionKind::Identifier(id) if plain_name(&id.name).starts_with(|c: char| c.is_uppercase())));
                let mut depth = literal_depth(right);
                if let (true, Some(inner)) = (depth > 0, literal_inner(right)) {
                    depth += self.infer(inner, None).map_or(0, |ty| self.solver.apply(&ty).array_depth());
                }
                let right_ty = match self.array_elem_type(&left_ty) {
                    Some(_) if depth >= left_ty.array_depth() => {
                        self.infer(right, Some(&left_ty))?
                    }
                    Some(elem) => self.infer(right, Some(&elem).filter(|_| !call))?,
                    None => self.infer(right, expected)?,
                };
                (left_ty, right_ty)
            }
        })
    }

    /// `ty` as a number type; anything that is not one is an error.
    fn number_type(&mut self, ty: &InferType, span: Span) -> Result<InferType, TypeError> {
        match self.solver.apply(ty) {
            InferType::Con(name) if numeric_rank(&name).is_some() => Ok(InferType::Con(name)),
            other => {
                let int = InferType::Con("Int32".into());
                self.solver.unify(&int, &other, Some(span))?;
                Ok(int)
            }
        }
    }

    fn infer_binary(
        &mut self,
        op: &Operator,
        left: &Expression,
        right: &Expression,
        span: Span,
        expected: Option<&InferType>,
    ) -> Result<InferType, TypeError> {
        let bool_ty = InferType::Con("Bool".into());
        match op {
            Operator::Spread => {
                let wanted = expected.map(|t| self.solver.apply(t)).filter(|t| matches!(t, InferType::App(name, _) if name == "Array"));
                let array = wanted.unwrap_or_else(|| InferType::App("Array".into(), vec![self.solver.fresh_var()]));
                for side in [left, right] {
                    let ty = self.infer(side, Some(&array))?;
                    if self.array_elem_type(&ty).is_none() && !matches!(ty, InferType::Var(_)) {
                        return rule("not an array", side.span, format!("`...` takes the values out of an array, not out of `{}`", ty.display(&self.solver)));
                    }
                    self.solver.unify(&array, &ty, Some(side.span))?;
                }
                Ok(array)
            }
            // Reading `xs[i]` gives an Option, but it is assigned a plain element.
            Operator::Assign if matches!(left.node, ExpressionKind::IndexAccess { .. }) => {
                let left_ty = self.infer(left, None)?;
                match self.solver.apply(&left_ty) {
                    InferType::App(name, args) if name == "Option" && args.len() == 1 => {
                        self.check(right, &args[0])?;
                    }
                    _ => {
                        self.infer(right, None)?;
                    }
                }
                Ok(InferType::Con("Unit".into()))
            }
            Operator::Assign => {
                let left_ty = self.infer(left, None)?;
                self.check(right, &left_ty)?;
                Ok(left_ty)
            }
            Operator::Add
            | Operator::Sub
            | Operator::Mul
            | Operator::Div
            | Operator::Mod
            | Operator::Shl
            | Operator::Shr
            | Operator::BitAnd
            | Operator::BitOr
            | Operator::BitXor => {
                let (left_ty, right_ty) = self.infer_operands(op, left, right, expected)?;
                if let Some(elem) = self.array_elem_type(&left_ty).filter(|_| *op == Operator::Add) {
                    // `xs + ys` joins two arrays, `xs + z` appends one element.
                    if right_ty.array_depth() >= left_ty.array_depth() {
                        self.solver.unify(&left_ty, &right_ty, Some(right.span))?;
                    } else {
                        self.fits_at(right, &right_ty, &elem)?;
                    }
                    return Ok(left_ty);
                }
                let str_ty = InferType::Con("Str".into());
                if *op == Operator::Add && (left_ty == str_ty || right_ty == str_ty) {
                    let (other, at) = if left_ty == str_ty { (&right_ty, right.span) } else { (&left_ty, left.span) };
                    if self.solver.unify(&str_ty, other, Some(at)).is_err() {
                        return rule(
                            "text and something else",
                            at,
                            format!("`+` joins Str with Str, not with `{}`: write the value in a text, as in `\"{{value}}\"`", other.display(&self.solver)),
                        );
                    }
                    return Ok(str_ty);
                }
                let left_ty = self.number_type(&left_ty, left.span)?;
                let right_ty = self.number_type(&right_ty, right.span)?;
                let result = match wider(&left_ty, &right_ty) {
                    Some(wide) => wide,
                    None => {
                        self.solver.unify(&left_ty, &right_ty, Some(right.span))?;
                        left_ty
                    }
                };
                let whole_only = !matches!(
                    op,
                    Operator::Add | Operator::Sub | Operator::Mul | Operator::Div | Operator::Mod
                );
                if whole_only && is_float(&result) {
                    return rule(
                        "bits of a decimal number",
                        span,
                        format!("this operator needs integers, not `{}`", result.display(&self.solver)),
                    );
                }
                Ok(result)
            }
            Operator::Eq
            | Operator::Ne
            | Operator::Lt
            | Operator::Gt
            | Operator::Le
            | Operator::Ge => {
                let (left_ty, right_ty) = self.infer_operands(op, left, right, None)?;
                let ty = self.join(&left_ty, &right_ty, span)?;
                let ordered = matches!(&ty, InferType::Con(name)
                    if numeric_rank(name).is_some() || matches!(name.as_str(), "Byte" | "Char"));
                let equal_only = matches!(op, Operator::Eq | Operator::Ne);
                let equatable = ordered
                    || matches!(&ty, InferType::Var(_))
                    || matches!(&ty, InferType::Con(name) if matches!(name.as_str(), "Bool" | "Str"));
                if !(ordered || equal_only && equatable) {
                    let what = if equal_only {
                        "`==` and `!=` compare numbers, Bool and Str"
                    } else {
                        "this operator compares numbers"
                    };
                    return rule(
                        "values that cannot be compared",
                        span,
                        format!("{what}, not `{}`", ty.display(&self.solver)),
                    );
                }
                Ok(bool_ty)
            }
            Operator::And | Operator::Or => {
                self.check(left, &bool_ty)?;
                self.check(right, &bool_ty)?;
                Ok(bool_ty)
            }
            _ => {
                self.infer(left, None)?;
                self.infer(right, None)?;
                Ok(self.solver.fresh_var())
            }
        }
    }

    fn instantiate_ty(
        &mut self,
        ty: &InferType,
        mapping: &HashMap<TypeVarId, InferType>,
    ) -> InferType {
        match ty {
            InferType::Var(var) => mapping.get(var).cloned().unwrap_or(InferType::Var(*var)),
            InferType::Con(name) => InferType::Con(name.clone()),
            InferType::App(name, args) => InferType::App(
                name.clone(),
                args.iter()
                    .map(|a| self.instantiate_ty(a, mapping))
                    .collect(),
            ),
            InferType::Fn(params, ret) => InferType::Fn(
                params
                    .iter()
                    .map(|p| self.instantiate_ty(p, mapping))
                    .collect(),
                Box::new(self.instantiate_ty(ret, mapping)),
            ),
        }
    }

    fn build_enum_var_mapping(
        &self,
        enum_name: &str,
        concrete_args: &[InferType],
    ) -> HashMap<TypeVarId, InferType> {
        let ordered_vars = self
            .registry
            .enum_variants
            .values()
            .find(|(name, _, _)| name == enum_name)
            .map(|(_, vars, _)| vars.as_slice())
            .unwrap_or(&[]);
        ordered_vars
            .iter()
            .zip(concrete_args.iter())
            .map(|(var_id, concrete)| (*var_id, concrete.clone()))
            .collect()
    }

    fn substitute_ty(ty: &InferType, mapping: &HashMap<TypeVarId, InferType>) -> InferType {
        match ty {
            InferType::Var(var) => mapping.get(var).cloned().unwrap_or(InferType::Var(*var)),
            InferType::Con(name) => InferType::Con(name.clone()),
            InferType::App(name, args) => InferType::App(
                name.clone(),
                args.iter()
                    .map(|a| Self::substitute_ty(a, mapping))
                    .collect(),
            ),
            InferType::Fn(params, ret) => InferType::Fn(
                params
                    .iter()
                    .map(|p| Self::substitute_ty(p, mapping))
                    .collect(),
                Box::new(Self::substitute_ty(ret, mapping)),
            ),
        }
    }

    /// The type of a variable: the annotated one, or else the initializer's.
    fn check_initializer(
        &mut self,
        annotation: Option<&Type>,
        initializer: &Expression,
    ) -> Result<InferType, TypeError> {
        match annotation {
            Some(annotation) => {
                let annotated = self.lower_type(annotation, &HashMap::new())?;
                self.check(initializer, &annotated)?;
                Ok(annotated)
            }
            None => self.infer(initializer, None),
        }
    }

    fn check_statement(&mut self, stmt: &Statement) -> Result<(), TypeError> {
        let bool_ty = InferType::Con("Bool".into());
        match &stmt.node {
            StatementKind::LetBinding {
                pattern,
                type_annotation,
                initializer,
                else_block,
                ..
            } => {
                let ty = self.check_initializer(type_annotation.as_ref(), initializer)?;
                if let Some(block) = else_block {
                    self.check_block(block, None)?;
                    if !block_diverges(block) {
                        return rule(
                            "`else` must leave",
                            block.span,
                            "after this block the names in the pattern have no value: end it with `return`, `break` or `continue`".into(),
                        );
                    }
                }
                self.bind_pattern(pattern, &ty)?;
                if else_block.is_none() {
                    if let Some(missing) = self.not_covered(&[pattern], &ty) {
                        return rule(
                            "pattern may not match",
                            pattern.span,
                            format!("`{missing}` is not handled: add `else {{ ... }}` after the value"),
                        );
                    }
                }
            }
            StatementKind::Expression(expr) => {
                self.infer(expr, None)?;
            }
            StatementKind::Const {
                name,
                type_annotation,
                initializer,
            } => {
                let ty = self.check_initializer(type_annotation.as_ref(), initializer)?;
                self.insert_local(name.name.clone(), Scheme::mono(self.solver.apply(&ty)));
            }
            StatementKind::Return(value) => {
                let expected = self
                    .current_return
                    .clone()
                    .unwrap_or_else(|| InferType::Con("Unit".into()));
                match value {
                    Some(expr) => self.check(expr, &expected)?,
                    None => {
                        self.solver.unify(&expected, &InferType::Con("Unit".into()), Some(stmt.span))?
                    }
                }
            }
            StatementKind::Conc { body } => {
                // `return` ends the task, and a loop outside is not the task's.
                let ret = self.current_return.replace(InferType::Con("Unit".into()));
                let in_loop = std::mem::replace(&mut self.in_loop, false);
                self.check_block(body, None)?;
                self.in_loop = in_loop;
                self.current_return = ret;
            }
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.check(condition, &bool_ty)?;
                self.check_block(then_branch, None)?;
                match else_branch.as_ref().map(|e| &e.node) {
                    Some(ElseBranchKind::Block(block)) => {
                        self.check_block(block, None)?;
                    }
                    Some(ElseBranchKind::If(stmt)) => self.check_statement(stmt)?,
                    None => {}
                }
            }
            StatementKind::Match { expr, arms } => {
                let scrutinee = self.infer(expr, None)?;
                for arm in arms {
                    self.push_scope();
                    self.bind_pattern(&arm.node.pattern, &scrutinee)?;
                    if let Some(guard) = &arm.node.guard {
                        self.check(guard, &bool_ty)?;
                    }
                    self.infer(&arm.node.body, None)?;
                    self.pop_scope();
                }
                self.check_all_covered(&scrutinee, arms, expr.span)?;
            }
            StatementKind::Loop { kind, body } => match &kind.node {
                LoopKindKind::For {
                    pattern, iterator, ..
                } => {
                    let iter_ty = self.infer(iterator, None)?;
                    let elem = self.solver.fresh_var();
                    let array = InferType::App("Array".into(), vec![elem.clone()]);
                    self.solver.unify(&array, &iter_ty, Some(iterator.span))?;
                    self.push_scope();
                    self.bind_pattern(pattern, &elem)?;
                    if let Some(missing) = self.not_covered(&[pattern], &elem) {
                        return rule(
                            "pattern may not match",
                            pattern.span,
                            format!("`{missing}` is not handled: use a name here and a `match` inside the loop"),
                        );
                    }
                    self.check_loop_body(body)?;
                    self.pop_scope();
                }
                LoopKindKind::While { condition, .. } => {
                    self.check(condition, &bool_ty)?;
                    self.check_loop_body(body)?;
                }
                LoopKindKind::Block(block) => self.check_loop_body(block)?,
            },
            StatementKind::Break | StatementKind::Continue if !self.in_loop => {
                let word = if matches!(stmt.node, StatementKind::Break) { "break" } else { "continue" };
                return rule(
                    "not in a loop",
                    stmt.span,
                    format!("`{word}` needs a `for` or `while` around it, in the same task"),
                );
            }
            StatementKind::Break
            | StatementKind::Continue
            | StatementKind::Empty
            | StatementKind::UseDeclaration(_) => {}
        }
        Ok(())
    }

    /// Codegen reads `types`, so every expression must be recorded, including
    /// the ones `infer_expression_kind` returns early for (method calls).
    /// `expected` is the type of the place the value goes to, if it is known.
    fn infer(
        &mut self,
        expr: &Expression,
        expected: Option<&InferType>,
    ) -> Result<InferType, TypeError> {
        let ty = self.infer_expression_kind(expr, expected)?;
        let applied = self.solver.apply(&ty);
        self.types.insert(expr.id, applied.clone());
        Ok(applied)
    }

    fn infer_expression_kind(
        &mut self,
        expr: &Expression,
        expected: Option<&InferType>,
    ) -> Result<InferType, TypeError> {
        let ty = match &expr.node {
            ExpressionKind::Literal(lit) => self.literal_type(lit, expected)?,
            ExpressionKind::Identifier(id) => {
                let ty = self.variable_type(id, expr.id)?;
                if matches!(ty, InferType::Fn(..)) && !self.is_local(&id.name) {
                    if id.name.starts_with("ty_") || id.name.starts_with("__ty_rt__") {
                        return rule("runtime function used as a value", id.span, format!("`{}` can only be called", id.name));
                    }
                    self.facts.function_values.insert(expr.id);
                }
                ty
            }
            ExpressionKind::Closure { params, return_type, body } => self.infer_closure(expr, params, return_type.as_ref(), body, expected)?,
            ExpressionKind::Cast {
                expr: inner,
                target_type,
            } => {
                let dst_ty = self.lower_type(target_type, &HashMap::new())?;
                // `300 as Int8` cuts an Int32, but `5000000000 as Int64` is exact.
                let place = match plain_number(inner) {
                    Some(LiteralKind::Int(value, _)) => {
                        int_range(&dst_ty).is_some_and(|(min, max)| (min..=max).contains(value))
                    }
                    Some(_) => is_float(&dst_ty),
                    None => false,
                };
                let src_ty = self.infer(inner, Some(&dst_ty).filter(|_| place))?;
                if expr.node.chan_constructor_type().is_some() {
                    self.solver.unify(&src_ty, &dst_ty, Some(expr.span))?;
                    return Ok(dst_ty);
                }
                let is_scalar = |t: &InferType| {
                    matches!(t,
                        InferType::Con(n) if matches!(n.as_str(),
                            "Int8" | "Int16" | "Int32" | "Int64" |
                            "Byte" | "Float16" | "Float32" | "Float64" |
                            "Bool" | "Str" | "Char"
                        )
                    )
                };
                let is_ptr_like = |t: &InferType| {
                    matches!(t,
                        InferType::Con(n) if matches!(n.as_str(),
                            "Str" | "Chan"
                        ) || self.registry.struct_fields.get(n).is_some_and(HashMap::is_empty)
                    )
                };
                // Reject struct/enum -> numeric (and vice-versa) early with a
                // clear error; every other combination is left to codegen.
                let src_is_aggregate = !is_scalar(&src_ty) && !is_ptr_like(&src_ty);
                let dst_is_aggregate = !is_scalar(&dst_ty) && !is_ptr_like(&dst_ty);
                if src_is_aggregate || dst_is_aggregate {
                    return Err(TypeError::TypeMismatch {
                        expected: dst_ty,
                        actual: src_ty,
                        context: "invalid cast".into(),
                        span: Some(inner.span),
                    });
                }
                dst_ty
            }
            ExpressionKind::UnaryOp { op: Operator::Not, expr: inner } => {
                let bool_ty = InferType::Con("Bool".into());
                self.check(inner, &bool_ty)?;
                bool_ty
            }
            ExpressionKind::UnaryOp { expr: inner, .. } => {
                let ty = self.infer(inner, expected)?;
                self.number_type(&ty, inner.span)?
            }
            ExpressionKind::BinaryOp { op, left, right } => {
                self.infer_binary(op, left, right, expr.span, expected)?
            }
            ExpressionKind::Call { func, args } => {
                if let ExpressionKind::Identifier(id) = &func.node {
                    if id.name == "chan" {
                        if let Some(room) = args.first() {
                            self.check(room, &InferType::Con("Int32".into()))?;
                        }
                        return Ok(InferType::App(
                            "Ref".into(),
                            vec![InferType::App("Chan".into(), vec![self.solver.fresh_var()])],
                        ));
                    }
                    if let ("__ty_buf_push", [buf, value]) = (id.name.as_str(), &args[..]) {
                        self.infer(buf, None)?;
                        return self.check_in_text(value);
                    }
                    if let ("__ty_element", [base, index]) = (id.name.as_str(), &args[..]) {
                        let base_ty = self.infer(base, None)?;
                        self.check(index, &InferType::Con("Int32".into()))?;
                        return self.element_type(&base_ty, base.span);
                    }
                    if let ("__ty_select", [_, chans @ ..]) = (id.name.as_str(), &args[..]) {
                        return self.infer_select(&args[0], chans);
                    }
                    if args.is_empty() && self.registry.struct_fields.contains_key(&id.name) {
                        return Ok(InferType::Con(id.name.clone()));
                    }
                }
                if let ExpressionKind::FieldAccess { base, field } = &func.node {
                    return self.infer_method_call(base, field, args, expr.span, func.id, expr.id);
                }
                let name = match &func.node {
                    ExpressionKind::Identifier(id) => plain_name(&id.name),
                    _ => "this",
                };
                let callee = match &func.node {
                    ExpressionKind::Identifier(id) if !self.is_local(&id.name) => {
                        let several = self.same_name(&id.name);
                        if several.len() > 1 {
                            return self.infer_one_of(&several, func, args, expr.span);
                        }
                        self.variable_type(id, func.id)?
                    }
                    _ => {
                        self.facts.value_calls.insert(expr.id);
                        self.infer(func, None)?
                    }
                };
                if let InferType::Var(_) = callee {
                    let params = args.iter().map(|_| self.solver.fresh_var()).collect();
                    let called = InferType::Fn(params, Box::new(self.solver.fresh_var()));
                    self.solver.unify(&callee, &called, Some(func.span))?;
                }
                let InferType::Fn(params, ret) = self.solver.apply(&callee) else {
                    return rule(
                        "not a function",
                        func.span,
                        format!("`{name}` is `{}`, not a function", callee.display(&self.solver)),
                    );
                };
                // The place decides what a generic call returns: `Ok(1)` where a
                // Result<Int64, Str> belongs holds an Int64.
                if let Some(expected) = expected.filter(|_| !self.free_type_vars(&ret).is_empty()) {
                    let expected = self.solver.apply(expected);
                    // A value may still become one of the interface that is wanted.
                    if self.interface_of(&expected).is_none() {
                        self.solver.unify(&expected, &ret, Some(expr.span))?;
                    }
                }
                self.check_args(name, &params, args, expr.span)?;
                *ret
            }
            ExpressionKind::FieldAccess { base, field } => {
                let base_ty = self.infer(base, None)?;
                self.field_type(&base_ty, field)?
            }
            ExpressionKind::IndexAccess { base, index } => {
                let base_ty = self.infer(base, None)?;
                self.check(index, &InferType::Con("Int32".into()))?;
                let elem = self.element_type(&base_ty, base.span)?;
                self.make_enum_ty("Some", elem)
            }
            ExpressionKind::StructInit { name, fields } => {
                if name.name == "Tuple" {
                    let wanted = match expected.map(|t| self.solver.apply(t)) {
                        Some(InferType::App(name, args)) if name == "Tuple" && args.len() == fields.len() => args,
                        _ => fields.iter().map(|_| self.solver.fresh_var()).collect(),
                    };
                    for ((_, value), place) in fields.iter().zip(&wanted) {
                        // Like the values of an array: a place not known yet takes what comes.
                        self.check(value, place)?;
                    }
                    return Ok(InferType::App("Tuple".into(), wanted));
                }
                let shown = plain_name(&name.name);
                let Some(declared) = self.registry.struct_fields.get(&name.name) else {
                    return rule("unknown struct", name.span, format!("there is no struct `{shown}`"));
                };
                if matches!(shown, "File" | "Socket" | "Listener" | "ReadSocket" | "WriteSocket") && declared.is_empty() {
                    return rule("not made with `{}`", expr.span, format!("a `{shown}` comes from the function that opens it"));
                }
                let mut missing: Vec<String> = declared
                    .keys()
                    .filter(|field| !fields.iter().any(|(given, _)| given.name == **field))
                    .cloned()
                    .collect();
                missing.sort_unstable();
                let owner = self.new_struct(&name.name);
                if let (Some(expected), InferType::App(..)) = (expected.map(|t| self.solver.apply(t)), &owner) {
                    if head(&expected) == head(&owner) {
                        self.solver.unify(&expected, &owner, Some(expr.span))?;
                    }
                }
                self.check_fields(&owner, fields)?;
                if !missing.is_empty() {
                    return rule(
                        "missing field",
                        expr.span,
                        format!("`{shown}` also needs `{}`", missing.join("`, `")),
                    );
                }
                owner
            }
            ExpressionKind::MergeExpression { base, fields } => {
                let Some(base) = base else {
                    return rule("nothing to copy", expr.span, "write `{ ...value, field: new }`".into());
                };
                let base_ty = self.infer(base, None)?;
                if self.fields_of(&base_ty).is_none() {
                    return rule(
                        "not a struct",
                        base.span,
                        format!("`...` copies a struct, not `{}`", base_ty.display(&self.solver)),
                    );
                }
                self.check_fields(&base_ty, fields)?;
                base_ty
            }
            ExpressionKind::Block(block) => self.check_block(block, expected)?,
            ExpressionKind::Pipe { left, right } => {
                let left_ty = self.infer(left, None)?;
                let right_ty = self.infer(right, None)?;
                let ret = self.solver.fresh_var();
                self.solver.unify(
                    &right_ty,
                    &InferType::Fn(vec![left_ty], Box::new(ret.clone())),
                    Some(expr.span),
                )?;
                ret
            }
            ExpressionKind::Match {
                expr: scrutinee,
                arms,
            } => {
                let scrutinee_ty = self.infer(scrutinee, None)?;
                self.check_arms(&scrutinee_ty, arms, scrutinee.span, expected)?
            }
            ExpressionKind::TryOperator { expr: inner } => self.infer_try(expr, inner)?,
            ExpressionKind::IfLet {
                pattern,
                expr: matched,
                then,
                else_branch,
            } => {
                let matched_ty = self.infer(matched, None)?;
                self.push_scope();
                self.bind_pattern(pattern, &matched_ty)?;
                self.check_block(then, None)?;
                self.pop_scope();
                if let Some(else_branch) = else_branch {
                    self.infer(else_branch, None)?;
                }
                InferType::Con("Unit".into())
            }
            ExpressionKind::Placeholder(_) => self.solver.fresh_var(),
        };
        let applied = self.solver.apply(&ty);
        self.debug_type_event("expression", expr.span, &applied);
        Ok(applied)
    }

    fn element_type(&self, array: &InferType, span: Span) -> Result<InferType, TypeError> {
        match self.array_elem_type(array) {
            Some(elem) => Ok(elem),
            None => rule(
                "not an array",
                span,
                format!("only an array has `[i]`, not `{}`", array.display(&self.solver)),
            ),
        }
    }

    /// The value of `{value}` in a text.
    fn check_in_text(&mut self, value: &Expression) -> Result<InferType, TypeError> {
        let ty = self.infer(value, None)?;
        if int_range(&ty).is_some() || is_float(&ty) || matches!(&ty, InferType::Con(name) if name == "Str" || name == "Bool") {
            return Ok(InferType::Con("Unit".into()));
        }
        rule(
            "value that is not text",
            value.span,
            format!("`{{...}}` in a text takes Str, a number or Bool, not `{}`", ty.display(&self.solver)),
        )
    }

    /// `id` at `node`; notes which function it is if it has type parameters.
    fn variable_type(&mut self, id: &Identifier, node: NodeId) -> Result<InferType, TypeError> {
        let Some(scheme) = self.lookup(&id.name).cloned() else {
            let owners: Vec<&str> = self.registry.enum_variants.iter()
                .filter(|(variant, _)| variant.contains(".__") && plain_name(variant) == id.name)
                .map(|(_, (owner, _, _))| plain_name(owner))
                .collect();
            if let [owner, ..] = owners[..] {
                let count = if owners.len() == 1 { "the enum" } else { "more than one enum" };
                return rule("variant without its enum", id.span, format!("`{0}` belongs to {count}: write `{owner}::{0}`", id.name));
            }
            return Err(TypeError::UnknownIdentifier {
                name: id.name.clone(),
                span: Some(id.span),
            });
        };
        if self.is_local(&id.name) {
            return Ok(self.solver.apply(&scheme.ty));
        }
        Ok(self.use_function(&id.name, &scheme, node))
    }

    /// The type of global `name` here, with new type variables for its parameters.
    fn use_function(&mut self, name: &str, scheme: &Scheme, node: NodeId) -> InferType {
        let params = self.registry.generic_fns.get(name).cloned().unwrap_or_default();
        let vars = scheme.vars.iter().chain(&params).map(|var| (*var, self.solver.fresh_var())).collect();
        if !params.is_empty() || name.contains('$') {
            let args = params.iter().map(|var| Self::substitute_ty(&InferType::Var(*var), &vars)).collect();
            self.facts.functions.insert(node, (name.to_string(), args));
        }
        let ty = self.instantiate_ty(&scheme.ty, &vars);
        self.solver.apply(&ty)
    }

    fn is_local(&self, name: &str) -> bool {
        self.scopes.iter().skip(1).any(|scope| scope.contains_key(name))
    }

    /// The functions for one method of a type: two interfaces, or `From<A>` and `From<B>`,
    /// can each have one. See `lower`, which numbers them.
    fn same_name(&self, symbol: &str) -> Vec<String> {
        if !symbol.starts_with("__ty_method__") || self.lookup(symbol).is_none() {
            return vec![symbol.to_string()];
        }
        let others = (2..).map(|i| format!("{symbol}$_{i}")).take_while(|name| self.lookup(name).is_some());
        std::iter::once(symbol.to_string()).chain(others).collect()
    }

    /// `AppError::from(e)`, where the argument decides.
    fn infer_one_of(&mut self, names: &[String], func: &Expression, args: &[Expression], span: Span) -> Result<InferType, TypeError> {
        let mut result = None;
        for name in names {
            let Some(scheme) = self.lookup(name).cloned() else { continue };
            let found = self.attempt(|s| {
                let InferType::Fn(params, ret) = s.use_function(name, &scheme, func.id) else { unreachable!() };
                s.facts.functions.entry(func.id).or_insert((name.clone(), vec![]));
                s.check_args(plain_name(name), &params, args, span)?;
                Ok(s.solver.apply(&ret))
            });
            if found.is_ok() {
                return found;
            }
            self.facts.functions.remove(&func.id);
            result.get_or_insert(found);
        }
        result.expect("there is at least one")
    }

    /// The function for method `name` of `ty`, and its type arguments.
    pub fn method_of(&mut self, ty: &InferType, name: &str) -> Option<(String, Vec<InferType>)> {
        let node = NodeId(u32::MAX);
        let symbols = self.same_name(&format!("__ty_method__{}__{name}", head(ty)?));
        symbols.iter().find_map(|symbol| {
            let scheme = self.lookup(symbol)?.clone();
            self.attempt(|s| {
                let InferType::Fn(params, _) = s.use_function(symbol, &scheme, node) else { return Err(()) };
                s.solver.unify(params.first().ok_or(())?, ty, None).map_err(|_| ())
            })
            .ok()?;
            let (_, args) = self.facts.functions.remove(&node).unwrap_or_default();
            Some((symbol.clone(), args.iter().map(|arg| self.solver.apply(arg)).collect()))
        })
    }

    /// A value of struct `name`, whose type arguments are not known yet.
    fn new_struct(&mut self, name: &str) -> InferType {
        match self.registry.struct_vars.get(name).map(Vec::len) {
            Some(count) => InferType::App(name.to_string(), (0..count).map(|_| self.solver.fresh_var()).collect()),
            None => InferType::Con(name.to_string()),
        }
    }

    fn infer_closure(
        &mut self,
        closure: &Expression,
        params: &[(Identifier, Option<Type>)],
        return_type: Option<&Type>,
        body: &Expression,
        expected: Option<&InferType>,
    ) -> Result<InferType, TypeError> {
        let (wanted, wanted_ret) = match expected.map(|t| self.solver.apply(t)) {
            Some(InferType::Fn(wanted, ret)) if wanted.len() == params.len() => (wanted, Some(*ret)),
            _ => (params.iter().map(|_| self.solver.fresh_var()).collect(), None),
        };
        let mut types = vec![];
        for ((_, ty), wanted) in params.iter().zip(wanted) {
            types.push(match ty {
                Some(ty) => self.lower_type(ty, &HashMap::new())?,
                None => wanted,
            });
        }
        let ret = match return_type {
            Some(ty) => self.lower_type(ty, &HashMap::new())?,
            None => wanted_ret.unwrap_or_else(|| self.solver.fresh_var()),
        };
        let used = free_names_in(std::slice::from_ref(closure));
        let captures = used.into_iter().filter(|name| self.is_local(name));
        let captures = captures.filter_map(|name| Some((name.clone(), self.lookup(&name)?.ty.clone()))).collect();
        self.facts.captures.insert(closure.id, captures);

        let outer_return = self.current_return.replace(ret.clone());
        let in_loop = std::mem::replace(&mut self.in_loop, false);
        self.push_scope();
        for ((name, _), ty) in params.iter().zip(&types) {
            self.insert_local(name.name.clone(), Scheme::mono(ty.clone()));
        }
        let value = self.infer(body, Some(&ret))?;
        self.pop_scope();
        // `|x| ch.send(x)` also fits where nothing is returned.
        let nothing = self.solver.apply(&ret) == InferType::Con("Unit".into());
        if !nothing && !expr_diverges(body) {
            self.fits_at(body, &value, &ret)?;
        }
        self.in_loop = in_loop;
        self.current_return = outer_return;
        Ok(InferType::Fn(types, Box::new(ret)))
    }

    /// `value?`
    fn infer_try(&mut self, expr: &Expression, inner: &Expression) -> Result<InferType, TypeError> {
        let inner_ty = self.infer(inner, None)?;
        let returned = self.current_return.clone().unwrap_or_else(|| InferType::Con("Unit".into()));
        let returned = self.solver.apply(&returned);
        let wrong_return = |s: &Self, wanted: &str| {
            let found = returned.display(&s.solver);
            rule("`?` has nowhere to go", expr.span, format!("`?` returns early, so the function must return `{wanted}`, not `{found}`"))
        };
        let (name, args) = match &inner_ty {
            InferType::App(name, args) => (name.as_str(), args.clone()),
            _ => ("", vec![]),
        };
        match name {
            "Option" => {
                let wanted = InferType::App("Option".into(), vec![self.solver.fresh_var()]);
                if self.solver.unify(&returned, &wanted, Some(expr.span)).is_err() {
                    return wrong_return(self, "Option");
                }
                self.facts.tries.insert(expr.id, Try { option: true, convert: None, interface: None });
                Ok(args[0].clone())
            }
            "Result" => {
                let to = self.solver.fresh_var();
                let wanted = InferType::App("Result".into(), vec![self.solver.fresh_var(), to.clone()]);
                if self.solver.unify(&returned, &wanted, Some(expr.span)).is_err() {
                    return wrong_return(self, "Result");
                }
                let (from, to) = (self.solver.apply(&args[1]), self.solver.apply(&to));
                let mut found = Try { option: false, convert: None, interface: None };
                if from != to && !matches!(from, InferType::Var(_)) && !matches!(to, InferType::Var(_)) {
                    if let Some(interface) = self.interface_of(&to).filter(|i| self.implements(&from, i, &[], 0)) {
                        found.interface = Some((interface, from));
                    } else if let Some(convert) = self.conversion(&from, &to) {
                        found.convert = Some(convert);
                    } else if wider(&from, &to).is_none_or(|wide| wide != to) && self.attempt(|s| s.solver.unify(&from, &to, None)).is_err() {
                        let (from, to) = (from.display(&self.solver), to.display(&self.solver));
                        return rule(
                            "error of another type",
                            expr.span,
                            format!("this fails with `{from}`, but the function returns `{to}`: write `impl From<{from}> for {to} {{ ... }}`"),
                        );
                    }
                }
                self.facts.tries.insert(expr.id, found);
                Ok(args[0].clone())
            }
            _ => rule(
                "`?` on a plain value",
                inner.span,
                format!("`?` needs a Result or an Option, not `{}`", inner_ty.display(&self.solver)),
            ),
        }
    }

    /// The function of `impl From<from> for to`.
    fn conversion(&mut self, from: &InferType, to: &InferType) -> Option<(String, Vec<InferType>)> {
        let interfaces: Vec<String> = self.registry.interfaces.keys().filter(|name| plain_name(name) == "From").cloned().collect();
        if !interfaces.iter().any(|name| self.implements(to, name, std::slice::from_ref(from), 0)) {
            return None;
        }
        // Like a method of `from`, but named after the type it makes.
        let node = NodeId(u32::MAX);
        self.same_name(&format!("__ty_method__{}__from", head(to)?)).iter().find_map(|symbol| {
            let scheme = self.lookup(symbol)?.clone();
            self.attempt(|s| {
                let InferType::Fn(params, ret) = s.use_function(symbol, &scheme, node) else { return Err(()) };
                s.solver.unify(params.first().ok_or(())?, from, None).map_err(|_| ())?;
                s.solver.unify(&ret, to, None).map_err(|_| ())
            })
            .ok()?;
            let (_, args) = self.facts.functions.remove(&node).unwrap_or_default();
            Some((symbol.clone(), args))
        })
    }

    /// The number of the channel that had something, and what each `recv` gave.
    fn infer_select(&mut self, wait: &Expression, chans: &[Expression]) -> Result<InferType, TypeError> {
        self.infer(wait, None)?;
        let mut parts = vec![InferType::Con("Int32".into())];
        for chan in chans {
            let elem = self.solver.fresh_var();
            let wanted = InferType::App("Ref".into(), vec![InferType::App("Chan".into(), vec![elem.clone()])]);
            let ty = self.infer(chan, None)?;
            if self.solver.unify(&wanted, &ty, Some(chan.span)).is_err() {
                return rule("not a channel", chan.span, format!("`recv(...)` in `select` takes a channel, not `{}`", ty.display(&self.solver)));
            }
            parts.push(self.make_enum_ty("Some", elem));
        }
        let parts: Vec<_> = parts.iter().map(|part| self.solver.apply(part)).collect();
        // Once the program is expanded, every tuple type is a struct.
        let name = symbol("Tuple", &parts);
        Ok(match self.registry.struct_fields.contains_key(&name) {
            true => InferType::Con(name),
            false => InferType::App("Tuple".into(), parts),
        })
    }

    fn check_args(
        &mut self,
        name: &str,
        params: &[InferType],
        args: &[Expression],
        span: Span,
    ) -> Result<(), TypeError> {
        if params.len() != args.len() {
            let s = if params.len() == 1 { "" } else { "s" };
            return rule(
                "wrong number of arguments",
                span,
                format!("`{name}` takes {} argument{s}, but got {}", params.len(), args.len()),
            );
        }
        args.iter().zip(params).try_for_each(|(arg, param)| self.check(arg, param))
    }

    fn infer_method_call(
        &mut self,
        base: &Expression,
        method: &Identifier,
        args: &[Expression],
        span: Span,
        func: NodeId,
        node: NodeId,
    ) -> Result<InferType, TypeError> {
        let base_ty = self.infer(base, None)?;
        let receiver = match self.solver.apply(&base_ty) {
            InferType::App(name, args) if name == "Ref" && args.len() == 1 => self.solver.apply(&args[0]),
            other => other,
        };
        let name = method.name.as_str();
        let con = |name: &str| InferType::Con(name.into());
        // These have no declaration: code generation knows them.
        let built_in = match &receiver {
            InferType::App(ty, _) if ty == "Array" && name == "len" => Some((vec![], con("Int32"))),
            InferType::App(ty, elem) if ty == "Chan" => match name {
                "send" => Some((elem.clone(), con("Bool"))),
                "close" => Some((vec![], con("Unit"))),
                "try_send" => Some((elem.clone(), self.make_enum_ty("Some", con("Unit")))),
                "recv" | "try_recv" => Some((vec![], self.make_enum_ty("Some", elem[0].clone()))),
                _ => None,
            },
            InferType::Con(ty) if ty == "Str" => match name {
                "length" => Some((vec![], con("Int64"))),
                "at" => Some((vec![con("Int64")], con("Int8"))),
                _ => None,
            },
            _ => None,
        };
        if let Some((params, ret)) = built_in {
            self.check_args(name, &params, args, span)?;
            return Ok(ret);
        }

        if let InferType::Var(_) = receiver {
            return self.unknown_type(base.span);
        }
        // A field can hold a function.
        if let Some(InferType::Fn(params, ret)) = self.fields_of(&receiver).and_then(|all| all.into_iter().find(|(f, _)| f == name)).map(|(_, ty)| ty) {
            self.facts.value_calls.insert(node);
            self.types.insert(func, InferType::Fn(params.clone(), ret.clone()));
            self.check_args(name, &params, args, span)?;
            return Ok(*ret);
        }
        let (InferType::Con(type_name) | InferType::App(type_name, _)) = &receiver else {
            return rule(
                "no such method",
                method.span,
                format!("`{}` has no method `{name}`", receiver.display(&self.solver)),
            );
        };
        let first = format!("__ty_method__{type_name}__{name}");
        let chosen = match &self.same_name(&first)[..] {
            [only] => only.clone(),
            _ => self.method_of(&receiver, name).map_or(first, |(symbol, _)| symbol),
        };
        let in_runtime = format!("__ty_rt__{type_name}__{name}");
        let found = [chosen, in_runtime].into_iter().find_map(|symbol| Some((self.lookup(&symbol)?.clone(), symbol)));
        let Some((scheme, symbol)) = found else {
            return rule(
                "no such method",
                method.span,
                format!("`{}` has no method `{name}`", receiver.display(&self.solver)),
            );
        };
        let InferType::Fn(params, ret) = self.use_function(&symbol, &scheme, node) else {
            return rule("no such method", method.span, format!("`{name}` is not a method"));
        };
        // Runtime functions may take the task (declared as Str) before `self`, and
        // the place for the result after the arguments.
        let task_first = params.len() >= args.len() + 2 && params[0] == con("Str") && params[1] == receiver;
        let own = if task_first { 2 } else { 1 };
        let Some(receiver_param) = params.get(own - 1) else {
            return rule("no such method", method.span, format!("`{name}` does not take `self`"));
        };
        if self.solver.unify(receiver_param, &base_ty, Some(base.span)).is_err() {
            let (wanted, found) = (receiver_param.display(&self.solver), base_ty.display(&self.solver));
            return rule("no such method", method.span, format!("`{name}` is a method of `{wanted}`, not of `{found}`"));
        }
        let hidden = if self.registry.extern_fns.contains(&format!("__ty_rt__{type_name}__{name}")) {
            params.len().saturating_sub(own + args.len())
        } else {
            0
        };
        self.check_args(name, &params[own..params.len() - hidden], args, span)?;
        Ok(*ret)
    }

    pub fn lower_type(
        &mut self,
        ty: &Type,
        generic_vars: &HashMap<String, TypeVarId>,
    ) -> Result<InferType, TypeError> {
        let args = ty
            .node
            .generic_args
            .iter()
            .map(|arg| self.lower_type(arg, generic_vars))
            .collect::<Result<Vec<_>, _>>()?;
        if let ("Fn", Some((ret, params))) = (ty.node.name.as_str(), args.split_last()) {
            return Ok(InferType::Fn(params.to_vec(), Box::new(ret.clone())));
        }
        let wanted = self.registry.arity.get(&ty.node.name).filter(|_| !generic_vars.contains_key(&ty.node.name));
        if let Some(wanted) = wanted.filter(|wanted| **wanted != args.len()) {
            let s = if *wanted == 1 { "" } else { "s" };
            return rule(
                "wrong number of types",
                ty.span,
                format!("`{}` takes {wanted} type{s} in `<...>`, but got {}", plain_name(&ty.node.name), args.len()),
            );
        }
        if args.is_empty() {
            if let Some(id) = generic_vars.get(&ty.node.name) {
                Ok(InferType::Var(*id))
            } else {
                Ok(InferType::Con(ty.node.name.clone()))
            }
        } else {
            Ok(InferType::App(ty.node.name.clone(), args))
        }
    }

    pub fn generalize(&self, ty: &InferType, exclude: Option<&str>) -> Scheme {
        let ty = self.solver.apply(ty);
        let mut vars = self.free_type_vars(&ty);
        // Most functions have none, and looking through all names for each would take time.
        for scope in &self.scopes {
            if vars.is_empty() {
                break;
            }
            for (name, scheme) in scope {
                if exclude.is_some() && exclude == Some(name.as_str()) {
                    continue;
                }
                for bound in &scheme.vars {
                    vars.remove(bound);
                }
            }
        }
        Scheme {
            vars: vars.into_iter().collect(),
            ty,
        }
    }

    fn free_type_vars(&self, ty: &InferType) -> HashSet<TypeVarId> {
        match self.solver.apply(ty) {
            InferType::Var(var) => HashSet::from([var]),
            InferType::Con(_) => HashSet::new(),
            InferType::App(_, args) => {
                args.iter()
                    .map(|a| self.free_type_vars(a))
                    .fold(HashSet::new(), |mut acc, x| {
                        acc.extend(x);
                        acc
                    })
            }
            InferType::Fn(params, ret) => {
                let mut vars = params.iter().map(|p| self.free_type_vars(p)).fold(
                    HashSet::new(),
                    |mut acc, x| {
                        acc.extend(x);
                        acc
                    },
                );
                vars.extend(self.free_type_vars(&ret));
                vars
            }
        }
    }
}
