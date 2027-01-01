//! Writes the program without type parameters, interfaces, closures, tuples and `?`.
//! Each use of something generic gets its own version, for its types. A function type,
//! and an interface that is used as a type, become an enum of all values they have in
//! this program, and a function that looks which one it is. What is left is checked once
//! more, and is all that liveness.rs and code generation have to know.

use crate::ast::*;
use crate::error::CompileError;
use crate::lower::{first_free_id, Renumber};
use crate::span::Span;
use crate::type_inference::*;
use crate::visit::*;
use std::collections::{BTreeMap, HashMap, HashSet};

/// The name of a version of something generic: `Pair$2$Int32$Str` is `Pair<Int32, Str>`.
/// No name in a program has a `$`, so `shown` can turn it back.
pub fn symbol(name: &str, args: &[InferType]) -> String {
    fn part(ty: &InferType) -> String {
        match ty {
            // Nothing says what it is, so nothing depends on it.
            InferType::Var(_) => "Bool".to_string(),
            InferType::Con(name) => name.clone(),
            InferType::App(name, args) => symbol(name, args),
            InferType::Fn(params, ret) => fn_symbol(params, ret),
        }
    }
    let parts: Vec<String> = args.iter().map(part).collect();
    format!("{name}${}${}", args.len(), parts.join("$"))
}

fn fn_symbol(params: &[InferType], ret: &InferType) -> String {
    let all: Vec<_> = params.iter().chain([ret]).cloned().collect();
    symbol("Fn", &all)
}

/// The method with `own` where the interface says `Self`.
pub fn with_self(sig: &FunctionSignature, own: &TypeKind) -> FunctionSignatureKind {
    let mut sig = sig.node.clone();
    let names = HashMap::from([("Self".to_string(), own.clone())]);
    sig.params.iter_mut().for_each(|p| replace(&mut p.type_annotation, &names));
    sig.return_type.iter_mut().for_each(|ty| replace(ty, &names));
    sig
}

fn replace(ty: &mut Type, names: &HashMap<String, TypeKind>) {
    ty.node.generic_args.iter_mut().for_each(|arg| replace(arg, names));
    if let Some(other) = names.get(&ty.node.name) {
        ty.node = other.clone();
    }
}

/// The type as it would be written.
fn written(ty: &InferType, span: Span) -> Type {
    let list = |types: &[InferType]| types.iter().map(|ty| written(ty, span)).collect::<Vec<_>>();
    let (name, generic_args) = match ty {
        InferType::Var(_) => ("Bool", vec![]),
        InferType::Con(name) => (name.as_str(), vec![]),
        InferType::App(name, args) => (name.as_str(), list(args)),
        InferType::Fn(params, ret) => ("Fn", list(params).into_iter().chain([written(ret, span)]).collect()),
    };
    Spanned::new_dummy(TypeKind { name: name.to_string(), generic_args }, span)
}

/// Puts types in the place of type parameters.
struct Fill<'a>(&'a HashMap<String, TypeKind>);

impl Visit for Fill<'_> {
    fn ty(&mut self, ty: &mut Type) {
        replace(ty, self.0);
    }
    /// `T::from(x)`
    fn expr(&mut self, expr: &mut Expression) {
        if let ExpressionKind::Identifier(id) = &mut expr.node {
            let owner = id.name.strip_prefix("__ty_method__").and_then(|rest| rest.split_once("__"));
            if let Some((ty, item)) = owner.and_then(|(owner, item)| Some((self.0.get(owner)?, item))) {
                id.name = format!("__ty_method__{}__{item}", ty.name);
            }
        }
        expr_parts(self, expr);
    }
}

/// One of the values of a function type or interface.
struct Arm {
    variant: String,
    /// What it holds, in an array: such a value can hold others of its own type.
    holds: Option<Type>,
}

#[derive(Default)]
struct Values {
    arms: Vec<Arm>,
    /// For functions: the types of the parameters and of the result.
    params: Vec<Type>,
    ret: Option<Type>,
    /// What to call for each arm. For functions it is one, with the names of its captures.
    calls: Vec<(String, Vec<String>)>,
    /// For interfaces: what to call for each method and arm.
    methods: BTreeMap<String, Vec<String>>,
}

struct Expand<'m> {
    checker: TypeChecker,
    generic: HashMap<String, &'m Declaration>,
    interfaces: HashMap<String, &'m Declaration>,
    /// Functions to check, and for which types they are.
    todo: Vec<(Declaration, Option<String>)>,
    made: HashSet<String>,
    done: Vec<Declaration>,
    functions: BTreeMap<String, Values>,
    dynamic: BTreeMap<String, Values>,
    next_id: u32,
    closures: usize,
    error: Option<TypeError>,
}

pub fn expand(module: &mut Module) -> Result<Module, CompileError> {
    let next_id = first_free_id(module);
    let mut all = Expand {
        checker: TypeChecker::new(),
        generic: HashMap::new(),
        interfaces: HashMap::new(),
        todo: vec![],
        made: HashSet::new(),
        done: vec![],
        functions: BTreeMap::new(),
        dynamic: BTreeMap::new(),
        next_id,
        closures: 0,
        error: None,
    };
    let mut version = None;
    match all.run(module, &mut version) {
        Ok(()) => Ok(Module { name: module.name.clone(), declarations: all.done, span: module.span }),
        Err(error) => {
            let error = CompileError::from_type_error(error, &all.checker.solver);
            Err(match version {
                Some(version) => error.with_help(&format!("this is in the version for {version}")),
                None => error,
            })
        }
    }
}

impl<'m> Expand<'m> {
    fn run(&mut self, module: &'m Module, version: &mut Option<String>) -> Result<(), TypeError> {
        self.checker.declare_module(module)?;
        let mut rest = vec![];
        for decl in &module.declarations {
            match &decl.node {
                DeclarationKind::Function { name, generics, .. } => match generics.is_empty() {
                    true => self.todo.push((decl.clone(), None)),
                    false => {
                        self.generic.insert(name.name.clone(), decl);
                    }
                },
                // Code generation knows these two as they are.
                DeclarationKind::Struct { name, generics, .. } | DeclarationKind::Enum { name, generics, .. }
                    if !generics.is_empty() && !matches!(name.name.as_str(), "Option" | "Result") =>
                {
                    self.generic.insert(name.name.clone(), decl);
                }
                DeclarationKind::Interface { name, .. } => {
                    self.interfaces.insert(name.name.clone(), decl);
                }
                DeclarationKind::Impl { .. } | DeclarationKind::Const { .. } => {}
                _ => rest.push(decl),
            }
        }
        self.check_impls(module)?;
        for decl in rest {
            let mut decl = decl.clone();
            if !matches!(&decl.node, DeclarationKind::Enum { generics, .. } if !generics.is_empty()) {
                decl_parts(self, &mut decl);
            }
            self.done.push(decl);
        }
        self.todo.reverse();
        while let Some((mut decl, for_types)) = self.todo.pop() {
            *version = for_types;
            let DeclarationKind::Function { name, .. } = &decl.node else { unreachable!() };
            self.checker.types.clear();
            self.checker.facts = Facts::default();
            self.checker.check_function(&name.clone(), &decl)?;
            self.checker.finalize_types();
            decl_parts(self, &mut decl);
            self.error.take().map_or(Ok(()), Err)?;
            self.done.push(decl);
        }
        *version = None;
        self.write_values();
        self.error.take().map_or(Ok(()), Err)
    }

    fn fail(&mut self, title: &'static str, span: Span, message: String) {
        self.error.get_or_insert(TypeError::Rule { title, message, span });
    }

    fn apply(&self, ty: &InferType) -> InferType {
        self.checker.solver.apply(ty)
    }

    // ── interfaces ───────────────────────────────────────────────────────────

    /// Each `impl` has the methods of its interface.
    fn check_impls(&mut self, module: &Module) -> Result<(), TypeError> {
        let broken = |title, span, message| Err(TypeError::Rule { title, message, span });
        let functions: HashMap<&str, &Declaration> = module.declarations.iter()
            .filter_map(|decl| match &decl.node {
                DeclarationKind::Function { name, .. } => Some((name.name.as_str(), decl)),
                _ => None,
            })
            .collect();
        let named = |symbol: &str| {
            let others = (2..).map_while(|i| functions.get(format!("{symbol}$_{i}").as_str()));
            functions.get(symbol).into_iter().chain(others).copied().collect::<Vec<_>>()
        };
        for (symbol, first) in &functions {
            let all = if symbol.starts_with("__ty_method__") { named(symbol) } else { continue };
            let receiver = |decl: &Declaration| match &decl.node {
                DeclarationKind::Function { params, .. } => params.first().map(|p| text(&p.type_annotation)),
                _ => None,
            };
            for (i, other) in all.iter().enumerate().skip(1) {
                if all[..i].iter().any(|one| receiver(one) == receiver(other)) {
                    return broken("method written twice", first.span, format!("`{}` is already a method of this type", plain_name(symbol)));
                }
            }
        }
        for decl in &module.declarations {
            let DeclarationKind::Impl { trait_name, type_name, .. } = &decl.node else { continue };
            let Some(interface) = self.interfaces.get(&trait_name.node.name) else {
                return broken("not an interface", trait_name.span, format!("`{}` is not an interface", plain_name(&trait_name.node.name)));
            };
            let DeclarationKind::Interface { generics, methods, .. } = &interface.node else { unreachable!() };
            let (shown_interface, own) = (plain_name(&trait_name.node.name), plain_name(&type_name.node.name));
            if generics.len() != trait_name.node.generic_args.len() {
                return broken("wrong number of types", trait_name.span, format!("`{shown_interface}` takes {} types in `<...>`", generics.len()));
            }
            let names: HashMap<_, _> = generics.iter().map(|g| g.node.name.name.clone())
                .zip(trait_name.node.generic_args.iter().map(|ty| ty.node.clone()))
                .collect();
            for sig in methods {
                let mut wanted = with_self(sig, &type_name.node);
                wanted.params.iter_mut().for_each(|p| replace(&mut p.type_annotation, &names));
                wanted.return_type.iter_mut().for_each(|ty| replace(ty, &names));
                let of_params = |params: &[Parameter], ret: &Option<Type>| {
                    let params: Vec<String> = params.iter().map(|p| text(&p.type_annotation)).collect();
                    (params, ret.as_ref().map_or("Unit".to_string(), text))
                };
                let wanted_types = of_params(&wanted.params, &wanted.return_type);
                let found = named(&format!("__ty_method__{}__{}", type_name.node.name, wanted.name.name));
                let fits = |decl: &&Declaration| match &decl.node {
                    // Its own type parameters may have other names.
                    DeclarationKind::Function { params, return_type, .. } => {
                        params.len() == wanted.params.len()
                            && (!wanted.generics.is_empty() || of_params(params, return_type) == wanted_types)
                    }
                    _ => false,
                };
                if found.iter().any(fits) {
                    continue;
                }
                let params = wanted.params.iter().map(|p| match p.name.name.as_str() {
                    "self" => "self".to_string(),
                    name => format!("{name}: {}", text(&p.type_annotation)),
                });
                let params = params.collect::<Vec<_>>().join(", ");
                let what = format!("fn {}({params}) -> {}", wanted.name.name, wanted_types.1);
                return broken("method missing", type_name.span, format!("`{shown_interface}` for `{own}` needs `{what}`"));
            }
        }
        Ok(())
    }

    /// `interface` is the type of a value.
    fn use_interface(&mut self, interface: &str, span: Span) {
        if self.dynamic.contains_key(interface) {
            return;
        }
        self.dynamic.insert(interface.to_string(), Values::default());
        let DeclarationKind::Interface { methods, .. } = &self.interfaces[interface].node else { unreachable!() };
        for sig in methods {
            let has_self = |ty: &Type| {
                fn inside(ty: &Type) -> bool {
                    ty.node.name == "Self" || ty.node.generic_args.iter().any(inside)
                }
                inside(ty)
            };
            let params = &sig.node.params;
            let first = params.first().is_some_and(|p| p.name.name == "self");
            let other = params.iter().skip(1).map(|p| &p.type_annotation).chain(&sig.node.return_type).any(has_self);
            if !first || other || !sig.node.generics.is_empty() {
                let (interface, method) = (plain_name(interface), &sig.node.name.name);
                let why = if !first { "has no `self`" } else if other { "needs another value of the same type" } else { "has its own type parameters" };
                return self.fail(
                    "interface used as a type",
                    span,
                    format!("`{interface}` cannot be the type of a value, because `{method}` {why}: write `<T: {interface}>`"),
                );
            }
        }
    }

    /// The variant of `interface` for values of type `ty`.
    fn variant_for(&mut self, interface: &str, ty: &InferType, span: Span) -> String {
        let ty = self.apply(ty);
        let variant = symbol(&format!("{interface}.__Is"), std::slice::from_ref(&ty));
        self.use_interface(interface, span);
        let Some(values) = self.dynamic.get(interface) else { return variant };
        if values.arms.iter().any(|arm| arm.variant == variant) || self.error.is_some() {
            return variant;
        }
        let holds = Some(self.concrete(&ty, span));
        let DeclarationKind::Interface { methods, .. } = &self.interfaces[interface].node else { unreachable!() };
        let calls: Vec<_> = methods.iter().map(|sig| {
            let name = sig.node.name.name.clone();
            let (function, args) = self.checker.method_of(&ty, &name).expect("it has the interface");
            (name, self.version(&function, &args, span))
        }).collect();
        let values = self.dynamic.get_mut(interface).expect("found above");
        values.arms.push(Arm { variant: variant.clone(), holds });
        for (name, function) in calls {
            values.methods.entry(name).or_default().push(function);
        }
        variant
    }

    // ── versions ─────────────────────────────────────────────────────────────

    /// The name of function `name` for these types.
    fn version(&mut self, name: &str, args: &[InferType], span: Span) -> String {
        let Some(decl) = self.generic.get(name).copied() else { return name.to_string() };
        let args: Vec<_> = args.iter().map(|arg| self.apply(arg)).collect();
        let new_name = symbol(name, &args);
        if self.error.is_some() || !self.made.insert(new_name.clone()) {
            return new_name;
        }
        let mut decl = decl.clone();
        let DeclarationKind::Function { name: own, generics, .. } = &mut decl.node else { unreachable!() };
        own.name = new_name.clone();
        let generics = std::mem::take(generics);
        if let Err(error) = self.check_bounds(name, &generics, &args, span) {
            self.error.get_or_insert(error);
            return new_name;
        }
        if new_name.len() > 2000 {
            self.fail("types without end", span, format!("`{}` needs itself for more and more types", plain_name(name)));
            return new_name;
        }
        let names: HashMap<_, _> = generics.iter().map(|g| g.node.name.name.clone())
            .zip(args.iter().map(|arg| written(arg, span).node))
            .collect();
        decl_parts(&mut Fill(&names), &mut decl);
        decl_parts(&mut Renumber(&mut self.next_id), &mut decl);
        let for_types = generics.iter().zip(&args).map(|(g, arg)| {
            format!("`{}` = `{}`", g.node.name.name, arg.display(&self.checker.solver))
        });
        let for_types = for_types.collect::<Vec<_>>().join(", ");
        self.todo.push((decl, Some(for_types)));
        new_name
    }

    fn check_bounds(&mut self, name: &str, generics: &[GenericParam], args: &[InferType], span: Span) -> Result<(), TypeError> {
        let mut vars = HashMap::new();
        for (generic, arg) in generics.iter().zip(args) {
            let InferType::Var(var) = self.checker.solver.fresh_var() else { unreachable!() };
            self.checker.solver.unify(&InferType::Var(var), arg, Some(span))?;
            vars.insert(generic.node.name.name.clone(), var);
        }
        let Some((param, interface)) = self.checker.missing_bound(generics, &vars, 0)? else { return Ok(()) };
        let ty = InferType::Var(vars[&param]).display(&self.checker.solver);
        Err(TypeError::Rule {
            title: "interface not implemented",
            message: format!("`{0}` needs `{param}: {interface}`, and `{ty}` is not one: write `impl {interface} for {ty} {{ ... }}`", plain_name(name)),
            span,
        })
    }

    /// The type without type parameters, as the later passes know it.
    fn concrete(&mut self, ty: &InferType, span: Span) -> Type {
        let ty = self.apply(ty);
        let plain = |name: String| Spanned::new_dummy(TypeKind { name, generic_args: vec![] }, span);
        match &ty {
            InferType::Con(name) if self.interfaces.contains_key(name) => {
                self.use_interface(name, span);
                plain(name.clone())
            }
            InferType::App(name, args) if name == "Tuple" || self.generic.contains_key(name) => {
                plain(self.type_version(name, args, span))
            }
            InferType::App(name, _) if self.interfaces.contains_key(name) => {
                let interface = plain_name(name);
                self.fail("interface used as a type", span, format!("`{interface}<...>` cannot be the type of a value: write `<T: {interface}<...>>`"));
                plain(name.clone())
            }
            InferType::Fn(params, ret) => {
                let name = fn_symbol(params, ret);
                if self.made.insert(name.clone()) {
                    self.functions.insert(name.clone(), Values::default());
                    let params = params.iter().map(|ty| self.concrete(ty, span)).collect();
                    let ret = self.concrete(ret, span);
                    let values = self.functions.get_mut(&name).expect("just inserted");
                    (values.params, values.ret) = (params, Some(ret));
                }
                plain(name)
            }
            InferType::App(name, args) => {
                let generic_args = args.iter().map(|arg| self.concrete(arg, span)).collect();
                Spanned::new_dummy(TypeKind { name: name.clone(), generic_args }, span)
            }
            _ => written(&ty, span),
        }
    }

    fn type_version(&mut self, name: &str, args: &[InferType], span: Span) -> String {
        let new_name = symbol(name, args);
        if self.error.is_some() || !self.made.insert(new_name.clone()) {
            return new_name;
        }
        if new_name.len() > 2000 {
            self.fail("types without end", span, format!("`{}` holds itself for more and more types", plain_name(name)));
            return new_name;
        }
        if name == "Tuple" {
            let fields = args.iter().enumerate().map(|(i, ty)| (Identifier { name: i.to_string(), span }, self.concrete(ty, span))).collect();
            let name = Identifier { name: new_name.clone(), span };
            self.done.push(Spanned::new_dummy(DeclarationKind::Struct { name, generics: vec![], fields }, span));
            return new_name;
        }
        let mut decl = self.generic[name].clone();
        let (DeclarationKind::Struct { name: own, generics, .. } | DeclarationKind::Enum { name: own, generics, .. }) = &mut decl.node else {
            unreachable!()
        };
        own.name = new_name.clone();
        let generics = std::mem::take(generics);
        if let Err(error) = self.check_bounds(name, &generics, args, span) {
            self.error.get_or_insert(error);
            return new_name;
        }
        if let DeclarationKind::Enum { variants, .. } = &mut decl.node {
            variants.iter_mut().for_each(|v| v.node.name.name = symbol(&v.node.name.name, args));
        }
        let names = generics.iter().map(|g| g.node.name.name.clone()).zip(args.iter().map(|arg| written(arg, span).node)).collect();
        decl_parts(&mut Fill(&names), &mut decl);
        decl_parts(self, &mut decl);
        self.done.push(decl);
        new_name
    }

    // ── new nodes ────────────────────────────────────────────────────────────

    fn node<T>(&mut self, node: T, span: Span) -> Spanned<T> {
        self.next_id += 1;
        Spanned::new(node, span, NodeId(self.next_id - 1))
    }

    fn name(&mut self, name: &str, span: Span) -> Expression {
        self.node(ExpressionKind::Identifier(Identifier { name: name.to_string(), span }), span)
    }

    fn call(&mut self, name: &str, args: Vec<Expression>, span: Span) -> Expression {
        let func = Box::new(self.name(name, span));
        self.node(ExpressionKind::Call { func, args }, span)
    }

    fn block(&mut self, statements: Vec<Statement>, value: Option<Expression>, span: Span) -> Block {
        self.next_id += 1;
        Block { statements, trailing_expression: value.map(Box::new), span, block_id: NodeId(self.next_id - 1) }
    }

    fn return_(&mut self, value: Expression, span: Span) -> Statement {
        self.node(StatementKind::Return(Some(value)), span)
    }

    fn variant(&mut self, name: &str, inner: Option<PatternKind>, span: Span) -> Pattern {
        let payload = inner.map(|inner| Box::new(self.node(inner, span)));
        let enum_name = Identifier { name: String::new(), span };
        let variant_name = Identifier { name: name.to_string(), span };
        self.node(PatternKind::EnumVariant { enum_name, variant_name, payload }, span)
    }

    fn arm(&mut self, pattern: Pattern, body: Expression) -> MatchArm {
        let span = body.span;
        self.node(MatchArmKind { pattern, guard: None, body }, span)
    }

    fn array(&mut self, item: Expression) -> Expression {
        let span = item.span;
        self.node(ExpressionKind::Literal(Literal { kind: LiteralKind::Array(vec![item]), span }), span)
    }

    // ── functions as values ──────────────────────────────────────────────────

    /// A value of function type `ty` that calls `target` with what it captured first.
    fn function_value(&mut self, ty: &InferType, target: &str, captures: Vec<(String, InferType)>, span: Span) -> ExpressionKind {
        let of = self.concrete(ty, span).node.name;
        let values = &self.functions[&of];
        if let Some(i) = values.calls.iter().position(|(known, _)| known == target) {
            let name = Identifier { name: values.arms[i].variant.clone(), span };
            return ExpressionKind::Identifier(name);
        }
        let number = values.arms.len();
        let variant = format!("{of}.__A{number}");
        let ident = |name: &str| Identifier { name: name.to_string(), span };
        let names: Vec<String> = captures.iter().map(|(name, _)| name.clone()).collect();
        let (holds, kind) = if captures.is_empty() {
            (None, ExpressionKind::Identifier(ident(&variant)))
        } else {
            let held = format!("{of}.__captures{number}");
            let fields = captures.iter().map(|(name, ty)| (ident(name), self.concrete(ty, span))).collect();
            let decl = DeclarationKind::Struct { name: ident(&held), generics: vec![], fields };
            self.done.push(Spanned::new_dummy(decl, span));
            let fields = names.iter().map(|name| (ident(name), self.name(name, span))).collect();
            let value = self.node(ExpressionKind::StructInit { name: ident(&held), fields }, span);
            let value = self.array(value);
            let call = self.call(&variant, vec![value], span);
            (Some(Spanned::new_dummy(TypeKind { name: held, generic_args: vec![] }, span)), call.node)
        };
        let values = self.functions.get_mut(&of).expect("found above");
        values.arms.push(Arm { variant, holds });
        values.calls.push((target.to_string(), names));
        kind
    }

    /// Makes a function of a closure, whose parts are done already.
    fn closure(&mut self, expr: &mut Expression, ty: &InferType) {
        let span = expr.span;
        let InferType::Fn(types, ret) = self.apply(ty) else { unreachable!() };
        let kind = std::mem::replace(&mut expr.node, ExpressionKind::Placeholder(String::new()));
        let ExpressionKind::Closure { params, body, .. } = kind else { unreachable!() };
        let captures = self.checker.facts.captures.remove(&expr.id).unwrap_or_default();
        // liveness.rs looks at the number of captures.
        let target = format!("closure$_{}$_{}", self.closures, captures.len());
        self.closures += 1;

        let mut all = vec![];
        for (name, ty) in &captures {
            let name = Identifier { name: name.clone(), span };
            all.push(Parameter { name, type_annotation: self.concrete(ty, span), span });
        }
        for ((name, _), ty) in params.into_iter().zip(&types) {
            all.push(Parameter { name, type_annotation: self.concrete(ty, span), span });
        }
        let nothing = *ret == InferType::Con("Unit".into());
        let mut body = match body.node {
            ExpressionKind::Block(block) => block,
            _ => self.block(vec![], Some(*body), span),
        };
        if let Some(value) = body.trailing_expression.take() {
            let last = if nothing { self.node(StatementKind::Expression(*value), span) } else { self.return_(*value, span) };
            body.statements.push(last);
        }
        let name = Identifier { name: target.clone(), span };
        let return_type = Some(self.concrete(&ret, span));
        self.done.push(Spanned::new_dummy(DeclarationKind::Function { name, generics: vec![], params: all, return_type, body }, span));
        expr.node = self.function_value(ty, &target, captures, span);
    }

    /// `value?` as the match that it stands for.
    fn try_(&mut self, expr: &mut Expression) {
        let span = expr.span;
        let kind = std::mem::replace(&mut expr.node, ExpressionKind::Placeholder(String::new()));
        let ExpressionKind::TryOperator { expr: inner } = kind else { unreachable!() };
        let Some(how) = self.checker.facts.tries.remove(&expr.id) else { return };
        let bound = |name: &str| PatternKind::Identifier(Identifier { name: name.to_string(), span });
        let good = self.variant(if how.option { "Some" } else { "Ok" }, Some(bound("__ty_ok")), span);
        let value = self.name("__ty_ok", span);
        let good = self.arm(good, value);
        let (bad, leave) = if how.option {
            (self.variant("None", None, span), self.name("None", span))
        } else {
            let mut error = self.name("__ty_err", span);
            if let Some((convert, args)) = how.convert {
                let convert = self.version(&convert, &args, span);
                error = self.call(&convert, vec![error], span);
            }
            if let Some((interface, ty)) = how.interface {
                error = self.as_interface(&interface, &ty, error);
            }
            (self.variant("Err", Some(bound("__ty_err")), span), self.call("Err", vec![error], span))
        };
        let leave = self.return_(leave, span);
        let never = self.node(ExpressionKind::Placeholder("__ty_unreachable".to_string()), span);
        let block = self.block(vec![leave], Some(never), span);
        let block = self.node(ExpressionKind::Block(block), span);
        let bad = self.arm(bad, block);
        expr.node = ExpressionKind::Match { expr: inner, arms: vec![good, bad] };
    }

    fn as_interface(&mut self, interface: &str, ty: &InferType, value: Expression) -> Expression {
        let span = value.span;
        let variant = self.variant_for(interface, ty, span);
        let value = self.array(value);
        self.call(&variant, vec![value], span)
    }

    // ── the enums of all values ──────────────────────────────────────────────

    fn write_values(&mut self) {
        let span = Span::default();
        for (interface, values) in std::mem::take(&mut self.dynamic) {
            let DeclarationKind::Interface { methods, .. } = &self.interfaces[&interface].node else { unreachable!() };
            let own = TypeKind { name: interface.clone(), generic_args: vec![] };
            for sig in methods {
                let sig = with_self(sig, &own);
                let name = format!("__ty_method__{interface}__{}", sig.name.name);
                let (mut params, mut ret) = (sig.params, sig.return_type);
                params.iter_mut().for_each(|p| self.ty(&mut p.type_annotation));
                ret.iter_mut().for_each(|ty| self.ty(ty));
                let calls = values.methods.get(&sig.name.name).cloned().unwrap_or_default();
                let calls = calls.into_iter().map(|function| (function, None)).collect();
                self.write_choice(name, params, ret, &values.arms, calls);
            }
            self.write_enum(interface, values.arms, span);
        }
        while let Some((name, values)) = self.functions.pop_first() {
            let own = Spanned::new_dummy(TypeKind { name: name.clone(), generic_args: vec![] }, span);
            let types = std::iter::once(own).chain(values.params);
            let params = types.enumerate().map(|(i, type_annotation)| {
                Parameter { name: Identifier { name: format!("__ty_{i}"), span }, type_annotation, span }
            });
            let calls = values.calls.into_iter().map(|(function, captures)| (function, Some(captures))).collect();
            self.write_choice(format!("{name}.__call"), params.collect(), values.ret, &values.arms, calls);
            self.write_enum(name, values.arms, span);
        }
    }

    fn write_enum(&mut self, name: String, arms: Vec<Arm>, span: Span) {
        let ident = |name: String| Identifier { name, span };
        let variants = arms.into_iter().map(|arm| {
            let payload = arm.holds.map(|ty| {
                let array = TypeKind { name: "Array".to_string(), generic_args: vec![ty] };
                Spanned::new_dummy(EnumVariantPayloadKind::Tuple(vec![Spanned::new_dummy(array, span)]), span)
            });
            Spanned::new_dummy(EnumVariantKind { name: ident(arm.variant), payload }, span)
        });
        let variants = variants.collect();
        self.done.push(Spanned::new_dummy(DeclarationKind::Enum { name: ident(name), generics: vec![], variants }, span));
    }

    /// A function that calls the function for the variant that its first parameter is. With
    /// names of captures, those are the first arguments; without, what the variant holds is.
    fn write_choice(&mut self, name: String, params: Vec<Parameter>, ret: Option<Type>, arms: &[Arm], calls: Vec<(String, Option<Vec<String>>)>) {
        let span = Span::default();
        let ident = |name: &str| Identifier { name: name.to_string(), span };
        let mut choices = vec![];
        for (arm, (function, captures)) in arms.iter().zip(calls) {
            let mut args = vec![];
            let inner = match (&arm.holds, captures) {
                (None, _) => None,
                (Some(_), None) => {
                    args.push(self.name("__ty_held", span));
                    Some(PatternKind::Identifier(ident("__ty_held")))
                }
                (Some(held), Some(names)) => {
                    let mut fields = vec![];
                    for (i, name) in names.iter().enumerate() {
                        let local = format!("__ty_held{i}");
                        args.push(self.name(&local, span));
                        fields.push((ident(name), self.node(PatternKind::Identifier(ident(&local)), span)));
                    }
                    Some(PatternKind::Struct { struct_name: ident(&held.node.name), fields, ignore_rest: false })
                }
            };
            for param in &params[1..] {
                args.push(self.name(&param.name.name, span));
            }
            let inner = match inner {
                Some(inner) => Some(PatternKind::Array(vec![self.node(inner, span)])),
                None => None,
            };
            let pattern = self.variant(&arm.variant, inner, span);
            let call = self.call(&function, args, span);
            choices.push(self.arm(pattern, call));
        }
        let pattern = self.node(PatternKind::Wildcard, span);
        let never = self.node(ExpressionKind::Placeholder("__ty_unreachable".to_string()), span);
        choices.push(self.arm(pattern, never));
        let value = Box::new(self.name(&params[0].name.name, span));
        let choice = self.node(ExpressionKind::Match { expr: value, arms: choices }, span);
        let nothing = ret.as_ref().is_none_or(|ty| ty.node.name == "Unit");
        let statement = if nothing { self.node(StatementKind::Expression(choice), span) } else { self.return_(choice, span) };
        let body = self.block(vec![statement], None, span);
        self.done.push(Spanned::new_dummy(
            DeclarationKind::Function { name: ident(&name), generics: vec![], params, return_type: ret, body },
            span,
        ));
    }

    /// The version of a struct, enum or variant that belongs to type `ty`.
    fn rename_for(&mut self, name: &mut Identifier, ty: &InferType, variant: bool) {
        let InferType::App(owner, args) = self.apply(ty) else { return };
        if owner != "Tuple" && !self.generic.contains_key(&owner) {
            return;
        }
        let version = self.type_version(&owner, &args, name.span);
        name.name = if variant { symbol(&name.name, &args) } else { version };
    }
}

/// A type as text, to compare it with others.
fn text(ty: &Type) -> String {
    let args: Vec<String> = ty.node.generic_args.iter().map(text).collect();
    match args.is_empty() {
        true => plain_name(&ty.node.name).to_string(),
        false => format!("{}<{}>", plain_name(&ty.node.name), args.join(", ")),
    }
}

impl Visit for Expand<'_> {
    fn ty(&mut self, ty: &mut Type) {
        match self.checker.lower_type(ty, &HashMap::new()) {
            Ok(lowered) => *ty = self.concrete(&lowered, ty.span),
            Err(error) => {
                self.error.get_or_insert(error);
            }
        }
    }

    fn pattern(&mut self, pattern: &mut Pattern) {
        pattern_parts(self, pattern);
        let Some(ty) = self.checker.types.get(&pattern.id).cloned() else { return };
        match &mut pattern.node {
            PatternKind::EnumVariant { variant_name, .. } => self.rename_for(variant_name, &ty, true),
            PatternKind::Struct { struct_name, .. } => self.rename_for(struct_name, &ty, false),
            _ => {}
        }
    }

    fn expr(&mut self, expr: &mut Expression) {
        let (id, span) = (expr.id, expr.span);
        let ty = self.checker.types.get(&id).cloned().unwrap_or(InferType::Con("Unit".into()));
        match &mut expr.node {
            ExpressionKind::Call { func, args } => {
                args.iter_mut().for_each(|arg| self.expr(arg));
                if self.checker.facts.value_calls.contains(&id) {
                    let of = self.checker.types.get(&func.id).cloned().unwrap_or(InferType::Con("Unit".into()));
                    self.expr(func);
                    let name = format!("{}.__call", self.concrete(&of, span).node.name);
                    let (func, args) = ((**func).clone(), std::mem::take(args));
                    *expr = self.call(&name, std::iter::once(func).chain(args).collect(), span);
                } else if let Some((name, types)) = self.checker.facts.functions.remove(&id) {
                    let ExpressionKind::FieldAccess { base, .. } = &mut func.node else { unreachable!() };
                    self.expr(base);
                    let (base, args) = ((**base).clone(), std::mem::take(args));
                    let name = self.version(&name, &types, span);
                    *expr = self.call(&name, std::iter::once(base).chain(args).collect(), span);
                } else if let ExpressionKind::Identifier(name) = &mut func.node {
                    match self.checker.facts.functions.remove(&func.id) {
                        Some((function, types)) => name.name = self.version(&function, &types, span),
                        None if self.checker.registry.enum_variants.contains_key(&name.name) => self.rename_for(name, &ty, true),
                        None => {}
                    }
                } else {
                    expr_parts(self, func);
                }
                expr.id = id;
            }
            ExpressionKind::Identifier(name) => {
                let is_variant = self.checker.registry.enum_variants.contains_key(&name.name);
                if self.checker.facts.function_values.contains(&id) {
                    let InferType::Fn(_, ret) = self.apply(&ty) else { unreachable!() };
                    let target = match self.checker.facts.functions.remove(&id) {
                        Some((function, types)) => self.version(&function, &types, span),
                        None => {
                            if is_variant {
                                self.rename_for(name, &ret, true);
                            }
                            name.name.clone()
                        }
                    };
                    expr.node = self.function_value(&ty, &target, vec![], span);
                } else if is_variant {
                    self.rename_for(name, &ty, true);
                }
            }
            ExpressionKind::StructInit { name, fields } => {
                fields.iter_mut().for_each(|(_, value)| self.expr(value));
                self.rename_for(name, &ty, false);
            }
            ExpressionKind::TryOperator { expr: inner } => {
                self.expr(inner);
                self.try_(expr);
            }
            ExpressionKind::Closure { body, .. } => {
                self.expr(body);
                self.closure(expr, &ty);
            }
            _ => expr_parts(self, expr),
        }
        if let Some((interface, ty)) = self.checker.facts.into_interface.remove(&id) {
            let value = std::mem::replace(expr, Spanned::new_dummy(ExpressionKind::Placeholder(String::new()), span));
            *expr = self.as_interface(&interface, &ty, value);
        }
    }
}
