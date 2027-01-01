//! Writes the declarations that only need to be looked up in terms of structs and
//! enums with one value: newtypes, constants, `Enum::Variant`, and variants with
//! several values or with named fields. Runs once all names are resolved.

use crate::ast::*;
use crate::error::SimpleError;
use crate::type_inference::shown;
use crate::visit::*;
use std::collections::{HashMap, HashSet};

/// What a variant holds besides a single value.
enum Holds {
    Several,
    /// The struct with its fields.
    Fields(String),
}

struct Lower {
    newtypes: HashSet<String>,
    variants: HashSet<String>,
    holds: HashMap<String, Holds>,
    consts: HashMap<String, (Option<Type>, Expression)>,
    /// The constants that are being written out.
    open: Vec<String>,
    next_id: u32,
    error: Option<SimpleError>,
}

pub fn lower(module: &mut Module) -> Result<(), SimpleError> {
    let mut pass = Lower {
        newtypes: HashSet::new(),
        variants: HashSet::new(),
        holds: HashMap::new(),
        consts: HashMap::new(),
        open: vec![],
        next_id: first_free_id(module),
        error: None,
    };
    let mut hidden = vec![];
    for decl in &mut module.declarations {
        let span = decl.span;
        match &mut decl.node {
            DeclarationKind::Newtype { name, type_alias } => {
                pass.newtypes.insert(name.name.clone());
                let field = Identifier { name: "0".to_string(), span: name.span };
                decl.node = DeclarationKind::Struct {
                    name: name.clone(),
                    generics: vec![],
                    fields: vec![(field, type_alias.clone())],
                };
            }
            DeclarationKind::Const { name, type_annotation, initializer } => {
                pass.consts.insert(name.name.clone(), (type_annotation.clone(), initializer.clone()));
            }
            DeclarationKind::Enum { generics, variants, .. } => {
                for variant in variants {
                    let name = variant.node.name.clone();
                    pass.variants.insert(name.name.clone());
                    let Some(payload) = &mut variant.node.payload else { continue };
                    let ty = |name: &str, generic_args| {
                        Spanned::new_dummy(TypeKind { name: name.to_string(), generic_args }, span)
                    };
                    let (holds, held) = match &payload.node {
                        EnumVariantPayloadKind::Tuple(types) if types.len() > 1 => {
                            (Holds::Several, ty("Tuple", types.clone()))
                        }
                        EnumVariantPayloadKind::Struct(fields) => {
                            let name = Identifier { name: format!("{}.__fields", name.name), span: name.span };
                            let args = generics.iter().map(|g| ty(&g.node.name.name, vec![])).collect();
                            let held = ty(&name.name, args);
                            let holds = Holds::Fields(name.name.clone());
                            hidden.push(Spanned::new_dummy(
                                DeclarationKind::Struct { name, generics: generics.clone(), fields: fields.clone() },
                                span,
                            ));
                            (holds, held)
                        }
                        _ => continue,
                    };
                    payload.node = EnumVariantPayloadKind::Tuple(vec![held]);
                    pass.holds.insert(name.name, holds);
                }
            }
            _ => {}
        }
    }
    module.declarations.extend(hidden);
    for decl in &mut module.declarations {
        decl_parts(&mut pass, decl);
    }
    let consts: Vec<_> = pass.consts.iter().map(|(name, (_, value))| (name.clone(), value.span)).collect();
    for (name, span) in consts {
        pass.constant(&name, span); // also if nobody uses it
    }
    number_methods(module);
    pass.error.map_or(Ok(()), Err)
}

/// A type can have several methods of one name, from several interfaces or from `From<A>`
/// and `From<B>`. Each is a function of its own.
fn number_methods(module: &mut Module) {
    let mut seen: HashMap<String, usize> = HashMap::new();
    for decl in &mut module.declarations {
        let DeclarationKind::Function { name, .. } = &mut decl.node else { continue };
        if name.name.starts_with("__ty_method__") {
            let count = seen.entry(name.name.clone()).or_default();
            *count += 1;
            if *count > 1 {
                name.name = format!("{}$_{count}", name.name);
            }
        }
    }
}

/// Above every id in `module`.
pub fn first_free_id(module: &mut Module) -> u32 {
    struct Highest(u32);
    impl Highest {
        fn see(&mut self, id: NodeId) {
            self.0 = self.0.max(id.0);
        }
    }
    impl Visit for Highest {
        fn expr(&mut self, e: &mut Expression) {
            self.see(e.id);
            expr_parts(self, e);
        }
        fn stmt(&mut self, s: &mut Statement) {
            self.see(s.id);
            stmt_parts(self, s);
        }
        fn block(&mut self, b: &mut Block) {
            self.see(b.block_id);
            block_parts(self, b);
        }
        fn pattern(&mut self, p: &mut Pattern) {
            self.see(p.id);
            pattern_parts(self, p);
        }
    }
    let mut highest = Highest(0);
    module.declarations.iter_mut().for_each(|decl| decl_parts(&mut highest, decl));
    highest.0 + 1
}

/// Gives every node a new id: the types of two copies may differ.
pub struct Renumber<'a>(pub &'a mut u32);

impl Renumber<'_> {
    fn next(&mut self) -> NodeId {
        *self.0 += 1;
        NodeId(*self.0 - 1)
    }
}

impl Visit for Renumber<'_> {
    fn expr(&mut self, e: &mut Expression) {
        e.id = self.next();
        expr_parts(self, e);
    }
    fn stmt(&mut self, s: &mut Statement) {
        s.id = self.next();
        stmt_parts(self, s);
    }
    fn block(&mut self, b: &mut Block) {
        b.block_id = self.next();
        block_parts(self, b);
    }
    fn pattern(&mut self, p: &mut Pattern) {
        p.id = self.next();
        pattern_parts(self, p);
    }
}

impl Lower {
    fn fail(&mut self, span: crate::span::Span, message: String) {
        self.error.get_or_insert(SimpleError { code: "E1000".to_string(), message, span });
    }

    fn id(&mut self) -> NodeId {
        Renumber(&mut self.next_id).next()
    }

    /// `Shape::Circle` is a variant, and `Buf::new` a function of a type.
    fn path(&self, name: &mut String) {
        if let Some((owner, item)) = name.split_once("::") {
            let variant = crate::driver::variant_symbol(owner, item);
            *name = match self.variants.contains(&variant) {
                true => variant,
                false => format!("__ty_method__{owner}__{item}"),
            };
        }
    }

    /// The value of constant `name`, if there is one.
    fn constant(&mut self, name: &str, span: crate::span::Span) -> Option<Expression> {
        let (ty, mut value) = self.consts.get(name)?.clone();
        if self.open.iter().any(|open| open == name) {
            self.fail(span, format!("The constant `{}` needs its own value", shown(name)));
            return Some(value);
        }
        if let Some(at) = self.not_constant(&value) {
            let message = format!("The constant `{}` must be made of plain values: no calls, blocks or variables", shown(name));
            self.fail(at, message);
            return Some(value);
        }
        self.open.push(name.to_string());
        Renumber(&mut self.next_id).expr(&mut value);
        self.expr(&mut value);
        self.open.pop();
        let Some(ty) = ty else { return Some(value) };
        let local = Identifier { name: "__ty_const".to_string(), span };
        let pattern = Spanned::new(PatternKind::Identifier(local.clone()), span, self.id());
        let binding = StatementKind::LetBinding {
            mutable: false,
            pattern,
            type_annotation: Some(ty),
            initializer: value,
            else_block: None,
        };
        let statements = vec![Spanned::new(binding, span, self.id())];
        let trailing = Spanned::new(ExpressionKind::Identifier(local), span, self.id());
        let block = Block { statements, trailing_expression: Some(Box::new(trailing)), span, block_id: self.id() };
        Some(Spanned::new(ExpressionKind::Block(block), span, self.id()))
    }

    /// Where a value is not one that can be written anywhere.
    fn not_constant(&self, value: &Expression) -> Option<crate::span::Span> {
        let all = |mut values: &mut dyn Iterator<Item = &Expression>| (&mut values).find_map(|e| self.not_constant(e));
        match &value.node {
            ExpressionKind::Literal(Literal { kind: LiteralKind::Array(items), .. }) => all(&mut items.iter()),
            ExpressionKind::Literal(_) => None,
            ExpressionKind::Identifier(id) => {
                let mut name = id.name.clone();
                self.path(&mut name);
                (!self.consts.contains_key(&name) && !self.variants.contains(&name)).then_some(id.span)
            }
            ExpressionKind::Cast { expr, .. } | ExpressionKind::UnaryOp { expr, .. } if !expr.node.is_chan_call() => {
                self.not_constant(expr)
            }
            ExpressionKind::FieldAccess { base: expr, .. } => self.not_constant(expr),
            ExpressionKind::BinaryOp { left, right, .. } => all(&mut [&**left, &**right].into_iter()),
            ExpressionKind::StructInit { fields, .. } => all(&mut fields.iter().map(|(_, e)| e)),
            ExpressionKind::Call { func, args } => match &func.node {
                ExpressionKind::Identifier(id) if self.newtypes.contains(&id.name) => all(&mut args.iter()),
                _ => self.not_constant(func).or_else(|| all(&mut args.iter())),
            },
            _ => Some(value.span),
        }
    }

    /// `values` as the one value that variant `name` holds.
    fn hold(&mut self, name: &str, mut values: Vec<Expression>, span: crate::span::Span) -> Vec<Expression> {
        if matches!(self.holds.get(name), Some(Holds::Several)) && values.len() > 1 {
            let fields = values.drain(..).enumerate();
            let fields = fields.map(|(i, e)| (Identifier { name: i.to_string(), span: e.span }, e)).collect();
            let name = Identifier { name: "Tuple".to_string(), span };
            values.push(Spanned::new(ExpressionKind::StructInit { name, fields }, span, self.id()));
        }
        values
    }
}

impl Visit for Lower {
    fn expr(&mut self, expr: &mut Expression) {
        expr_parts(self, expr);
        let span = expr.span;
        match &mut expr.node {
            ExpressionKind::Identifier(id) => {
                self.path(&mut id.name);
                let (name, at) = (id.name.clone(), id.span);
                if let Some(value) = self.constant(&name, at) {
                    *expr = value;
                }
            }
            ExpressionKind::Call { func, args } => {
                let ExpressionKind::Identifier(id) = &func.node else { return };
                let id = id.clone();
                if self.newtypes.contains(&id.name) {
                    if args.len() != 1 {
                        return self.fail(span, format!("`{}` holds one value, but got {}", shown(&id.name), args.len()));
                    }
                    let field = Identifier { name: "0".to_string(), span };
                    let fields = vec![(field, args.remove(0))];
                    expr.node = ExpressionKind::StructInit { name: id, fields };
                } else {
                    let values = std::mem::take(args);
                    *args = self.hold(&id.name, values, span);
                }
            }
            // `Command::Move { x: 1, y: 2 }`
            ExpressionKind::StructInit { name, fields } => {
                self.path(&mut name.name);
                let variant = name.clone();
                let Some(Holds::Fields(held)) = self.holds.get(&variant.name) else { return };
                let name = Identifier { name: held.clone(), span: variant.span };
                let fields = std::mem::take(fields);
                let value = Spanned::new(ExpressionKind::StructInit { name, fields }, span, self.id());
                let func = Spanned::new(ExpressionKind::Identifier(variant.clone()), variant.span, self.id());
                expr.node = ExpressionKind::Call { func: Box::new(func), args: vec![value] };
            }
            _ => {}
        }
    }

    fn pattern(&mut self, pattern: &mut Pattern) {
        pattern_parts(self, pattern);
        let span = pattern.span;
        match &mut pattern.node {
            PatternKind::EnumVariant { variant_name, payload, .. } => {
                self.path(&mut variant_name.name);
                let name = variant_name.clone();
                if self.newtypes.contains(&name.name) {
                    let Some(inner) = payload.take() else {
                        return self.fail(span, format!("`{0}` holds a value: write `{0}(name)`", shown(&name.name)));
                    };
                    let fields = vec![(Identifier { name: "0".to_string(), span }, *inner)];
                    pattern.node = PatternKind::Struct { struct_name: name, fields, ignore_rest: false };
                } else if let Some(mut value) = self.constant(&name.name, name.span) {
                    // An annotated constant is a block, see `constant`.
                    while let ExpressionKind::Block(Block { statements, .. }) = &value.node {
                        let StatementKind::LetBinding { initializer, .. } = &statements[0].node else { unreachable!() };
                        value = initializer.clone();
                    }
                    match value.node {
                        ExpressionKind::Literal(literal) if !matches!(literal.kind, LiteralKind::Array(_)) => {
                            pattern.node = PatternKind::Literal(literal)
                        }
                        ExpressionKind::UnaryOp { op: Operator::Sub, expr } => match expr.node {
                            ExpressionKind::Literal(Literal { kind: LiteralKind::Int(n, suffix), span }) => {
                                pattern.node = PatternKind::Literal(Literal { kind: LiteralKind::Int(-n, suffix), span })
                            }
                            _ => self.fail(span, format!("`{}` is not a literal: compare with `==`", shown(&name.name))),
                        },
                        _ => self.fail(span, format!("`{}` is not a literal: compare with `==`", shown(&name.name))),
                    }
                }
            }
            PatternKind::Struct { struct_name, fields, ignore_rest } => {
                self.path(&mut struct_name.name);
                let variant = struct_name.clone();
                if let Some(Holds::Fields(held)) = self.holds.get(&variant.name) {
                    let struct_name = Identifier { name: held.clone(), span: variant.span };
                    let (fields, ignore_rest) = (std::mem::take(fields), *ignore_rest);
                    let inner = PatternKind::Struct { struct_name, fields, ignore_rest };
                    let payload = Some(Box::new(Spanned::new(inner, span, self.id())));
                    let enum_name = Identifier { name: String::new(), span };
                    pattern.node = PatternKind::EnumVariant { enum_name, variant_name: variant, payload };
                }
            }
            _ => {}
        }
    }
}
