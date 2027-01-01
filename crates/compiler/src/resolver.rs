use crate::ast::*;
use crate::error::SimpleError;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeclId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(pub usize);

#[derive(Debug, Clone)]
pub enum DeclInfo {
    Function,
    Struct {
        fields: HashMap<String, TypeKind>,
    },
    Enum {
        variants: HashMap<String, EnumVariantInfo>,
    },
    Newtype {
        aliased_type: TypeKind,
    },
    Use,
    Unresolved,
}

#[derive(Debug, Clone)]
pub struct EnumVariantInfo {
    pub name: String,
    pub payload: Option<EnumVariantPayloadKind>,
}

#[derive(Debug)]
struct Scope {
    parent: Option<ScopeId>,
    symbols: HashMap<String, DeclId>,
}

pub struct Resolver {
    scopes: Vec<Scope>,
    decls: HashMap<DeclId, DeclInfo>,
    next_decl_id: usize,
    /// Of the declaration that is being resolved.
    type_params: HashSet<String>,
}

impl Resolver {
    pub fn new() -> Self {
        Resolver {
            scopes: Vec::new(),
            decls: HashMap::new(),
            next_decl_id: 0,
            type_params: HashSet::new(),
        }
    }

    pub fn resolve_module(
        &mut self,
        module: &Module,
        imports: &HashMap<String, DeclInfo>,
    ) -> Result<(), Vec<SimpleError>> {
        println!(
            "resolve_module '{}' imports: {:?}",
            module.name.as_deref().unwrap_or("?"),
            imports.keys().collect::<Vec<_>>()
        );
        let mut errors = Vec::new();
        let root = self.enter_scope(None);

        // Pre-declare imported symbols
        for (name, info) in imports {
            let decl_id = DeclId(self.next_decl_id);
            self.next_decl_id += 1;
            self.scopes[root.0].symbols.insert(name.clone(), decl_id);
            self.decls.insert(decl_id, info.clone());
        }

        for decl in &module.declarations {
            if let Err(err) = self.declare_from_decl(root, decl) {
                errors.push(err);
            }
        }
        // Last: a variant whose name something else has can only be used with its enum.
        for decl in &module.declarations {
            let DeclarationKind::Enum { variants, .. } = &decl.node else { continue };
            for variant in variants {
                if self.lookup(root, &variant.node.name.name).is_none() {
                    errors.extend(self.declare(root, variant.node.name.clone()).err());
                }
            }
        }
        for decl in &module.declarations {
            if let Err(err) = self.resolve_declaration(root, decl) {
                errors.push(err);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    fn enter_scope(&mut self, parent: Option<ScopeId>) -> ScopeId {
        let id = ScopeId(self.scopes.len());
        self.scopes.push(Scope {
            parent,
            symbols: HashMap::new(),
        });
        id
    }

    fn declare(&mut self, scope: ScopeId, identifier: Identifier) -> Result<DeclId, SimpleError> {
        let symbols = &mut self.scopes[scope.0].symbols;
        if symbols.contains_key(&identifier.name) {
            Err(SimpleError {
                code: "E0006".to_string(),
                message: format!("Duplicate declaration of '{}'", identifier.name),
                span: identifier.span,
            })
        } else {
            let decl_id = DeclId(self.next_decl_id);
            self.next_decl_id += 1;
            symbols.insert(identifier.name.clone(), decl_id);
            self.decls.insert(decl_id, DeclInfo::Unresolved);
            Ok(decl_id)
        }
    }

    fn resolve_declaration(&mut self, scope: ScopeId, declaration: &Declaration) -> Result<(), SimpleError> {
        self.type_params.clear();
        self.resolve_decl_types(scope, declaration)?;
        let DeclarationKind::Function { params, body, .. } = &declaration.node else { return Ok(()) };
        let fn_scope = self.enter_scope(Some(scope));
        for param in params {
            self.declare(fn_scope, param.name.clone())?;
        }
        let body_scope = self.enter_scope(Some(fn_scope));
        self.resolve_block(body_scope, body)
    }

    /// The type parameters, and every type outside a function body.
    fn resolve_decl_types(&mut self, scope: ScopeId, declaration: &Declaration) -> Result<(), SimpleError> {
        match &declaration.node {
            DeclarationKind::Function { generics, params, return_type, .. } => {
                self.add_type_params(scope, generics)?;
                params.iter().try_for_each(|p| self.resolve_type(scope, &p.type_annotation))?;
                return_type.iter().try_for_each(|ty| self.resolve_type(scope, ty))
            }
            DeclarationKind::Struct { generics, fields, .. } => {
                self.add_type_params(scope, generics)?;
                fields.iter().try_for_each(|(_, ty)| self.resolve_type(scope, ty))
            }
            DeclarationKind::Enum { generics, variants, .. } => {
                self.add_type_params(scope, generics)?;
                variants.iter().filter_map(|v| v.node.payload.as_ref()).try_for_each(|payload| match &payload.node {
                    EnumVariantPayloadKind::Tuple(types) => types.iter().try_for_each(|ty| self.resolve_type(scope, ty)),
                    EnumVariantPayloadKind::Struct(fields) => fields.iter().try_for_each(|(_, ty)| self.resolve_type(scope, ty)),
                    EnumVariantPayloadKind::Unit(ty) => self.resolve_type(scope, ty),
                })
            }
            DeclarationKind::Newtype { type_alias, .. } => self.resolve_type(scope, type_alias),
            DeclarationKind::Const { type_annotation, initializer, .. } => {
                type_annotation.iter().try_for_each(|ty| self.resolve_type(scope, ty))?;
                self.resolve_expression(scope, initializer)
            }
            DeclarationKind::Interface { generics, methods, .. } => {
                self.type_params.insert("Self".to_string());
                self.add_type_params(scope, generics)?;
                for sig in methods {
                    self.add_type_params(scope, &sig.node.generics)?;
                    sig.node.params.iter().try_for_each(|p| self.resolve_type(scope, &p.type_annotation))?;
                    sig.node.return_type.iter().try_for_each(|ty| self.resolve_type(scope, ty))?;
                }
                Ok(())
            }
            DeclarationKind::Impl { trait_name, type_name, generics, .. } => {
                self.add_type_params(scope, generics)?;
                self.resolve_type(scope, trait_name)?;
                self.resolve_type(scope, type_name)
            }
            DeclarationKind::Extension { .. } | DeclarationKind::Use(_) | DeclarationKind::UnsafeOrExtern(_) => Ok(()),
        }
    }

    fn add_type_params(&mut self, scope: ScopeId, generics: &[GenericParam]) -> Result<(), SimpleError> {
        self.type_params.extend(generics.iter().map(|g| g.node.name.name.clone()));
        let mut bounds = generics.iter().flat_map(|g| &g.node.bounds);
        bounds.try_for_each(|bound| self.resolve_type(scope, &bound.node.type_name))
    }

    fn internal_name(&self, name: &str) -> bool {
        // The last ones are written by the compiler, for `{value}`, `xs[i] += y` and `select`.
        ["break", "continue", "chan", "__ty_buf_push", "__ty_element", "__ty_select"].contains(&name)
    }

    fn resolve_type(&self, scope: ScopeId, ty: &crate::ast::Type) -> Result<(), SimpleError> {
        ty.node.generic_args.iter().try_for_each(|arg| self.resolve_type(scope, arg))?;
        if self.knows_type(scope, &ty.node.name) {
            return Ok(());
        }
        Err(SimpleError {
            code: "E0012".to_string(),
            message: format!("Unknown type '{}', expected a struct/enum/newtype or builtin", ty.node.name),
            span: ty.span,
        })
    }

    fn knows_type(&self, scope: ScopeId, name: &str) -> bool {
        const BUILT_IN: [&str; 23] = [
            "Int8", "Int16", "Int32", "Int64", "Float16", "Float32", "Float64", "Bool", "Str", "Char", "Byte",
            "Buf", "Map", "Set", "Node", "Ref", "Array", "Chan", "chan", "ref", "Fn", "Tuple", "Unit",
        ];
        BUILT_IN.contains(&name) || self.type_params.contains(name) || self.lookup(scope, name).is_some()
    }

    fn declare_from_decl(
        &mut self,
        scope: ScopeId,
        declaration: &Declaration,
    ) -> Result<DeclId, SimpleError> {
        match &declaration.node {
            // Several interfaces can give a type a method of this name, see `check_impls`.
            DeclarationKind::Function { name, .. } if name.name.starts_with("__ty_method__") => Ok(DeclId(0)),
            DeclarationKind::Const { name, .. } | DeclarationKind::Interface { name, .. } => self.declare(scope, name.clone()),
            DeclarationKind::Function { name, .. } => {
                let decl_id = self.declare(scope, name.clone())?;
                self.decls.insert(decl_id, DeclInfo::Function);
                Ok(decl_id)
            }
            DeclarationKind::UnsafeOrExtern(uoe) => {
                if let UnsafeOrExternKind::Extern { declarations, .. } = &uoe.node {
                    for Spanned { node, .. } in declarations {
                        if self.lookup(scope, &node.name.name).is_none() {
                            let decl_id = self.declare(scope, node.name.clone())?;
                            self.decls.insert(decl_id, DeclInfo::Function);
                        }
                    }
                }
                Ok(DeclId(0))
            }
            DeclarationKind::Struct { name, fields, .. } => {
                let decl_id = self.declare(scope, name.clone())?;
                let mut field_map = HashMap::new();
                for (field_name_id, field_type) in fields {
                    field_map.insert(field_name_id.name.clone(), field_type.node.clone());
                }
                self.decls
                    .insert(decl_id, DeclInfo::Struct { fields: field_map });
                Ok(decl_id)
            }
            DeclarationKind::Enum { name, variants, .. } => {
                let decl_id = self.declare(scope, name.clone())?;
                let mut variant_map = HashMap::new();
                for variant in variants {
                    let vname = variant.node.name.name.clone();
                    variant_map.insert(
                        vname.clone(),
                        EnumVariantInfo {
                            name: vname.clone(),
                            payload: variant.node.payload.clone().map(|p| p.node),
                        },
                    );
                }
                self.decls.insert(
                    decl_id,
                    DeclInfo::Enum {
                        variants: variant_map,
                    },
                );
                Ok(decl_id)
            }
            DeclarationKind::Newtype { name, type_alias } => {
                let decl_id = self.declare(scope, name.clone())?;
                self.decls.insert(
                    decl_id,
                    DeclInfo::Newtype {
                        aliased_type: type_alias.node.clone(),
                    },
                );
                Ok(decl_id)
            }
            DeclarationKind::Use(path) => {
                if let Some(segment) = path.node.segments.last() {
                    if self.lookup(scope, segment).is_none() {
                        let decl_id = self.declare(
                            scope,
                            Identifier {
                                name: segment.clone(),
                                span: path.span,
                            },
                        )?;
                        self.decls.insert(decl_id, DeclInfo::Use);
                    }
                }
                Ok(DeclId(0))
            }
            _ => Ok(DeclId(0)),
        }
    }

    fn resolve_block(&mut self, scope: ScopeId, block: &Block) -> Result<(), SimpleError> {
        for stmt in &block.statements {
            self.resolve_statement(scope, stmt)?;
        }
        if let Some(expr) = &block.trailing_expression {
            self.resolve_expression(scope, expr)?;
        }
        Ok(())
    }

    fn resolve_statement(&mut self, scope: ScopeId, stmt: &Statement) -> Result<(), SimpleError> {
        match &stmt.node {
            StatementKind::LetBinding {
                pattern,
                initializer,
                type_annotation,
                else_block,
                ..
            } => {
                if let Some(ty) = type_annotation {
                    self.resolve_type(scope, ty)?;
                }
                self.resolve_expression(scope, initializer)?;
                if let Some(else_blk) = else_block {
                    let else_scope = self.enter_scope(Some(scope));
                    self.resolve_block(else_scope, else_blk)?;
                }
                // `let user = { ...user, age: 31 }`: the name now stands for the new value.
                if let (Some(id), ExpressionKind::MergeExpression { base: Some(base), .. }) =
                    (pattern.get_identifier(), &initializer.node)
                {
                    if matches!(&base.node, ExpressionKind::Identifier(old) if old.name == id.name) {
                        self.scopes[scope.0].symbols.remove(&id.name);
                    }
                }
                self.declare_pattern(scope, pattern)?;
                Ok(())
            }
            StatementKind::Const { name, type_annotation, initializer } => {
                if let Some(ty) = type_annotation {
                    self.resolve_type(scope, ty)?;
                }
                self.resolve_expression(scope, initializer)?;
                self.declare(scope, name.clone())?;
                Ok(())
            }
            StatementKind::Expression(expr) => self.resolve_expression(scope, expr),
            StatementKind::Return(Some(expr)) => self.resolve_expression(scope, expr),
            StatementKind::Return(None) => Ok(()),
            StatementKind::Conc { body } => {
                let conc_scope = self.enter_scope(Some(scope));
                self.resolve_block(conc_scope, body)
            }
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.resolve_expression(scope, condition)?;
                let then_scope = self.enter_scope(Some(scope));
                self.resolve_block(then_scope, then_branch)?;
                if let Some(else_branch) = else_branch {
                    match &else_branch.node {
                        ElseBranchKind::Block(block) => {
                            let else_scope = self.enter_scope(Some(scope));
                            self.resolve_block(else_scope, block)?;
                        }
                        ElseBranchKind::If(if_stmt) => {
                            self.resolve_statement(scope, if_stmt)?;
                        }
                    }
                }
                Ok(())
            }
            StatementKind::Loop { kind, body } => match &kind.node {
                LoopKindKind::For {
                    pattern,
                    iterator,
                } => {
                    self.resolve_expression(scope, iterator)?;
                    let loop_scope = self.enter_scope(Some(scope));
                    self.declare_pattern(loop_scope, pattern)?;
                    let body_scope = self.enter_scope(Some(loop_scope));
                    self.resolve_block(body_scope, body)
                }
                LoopKindKind::While { condition } => {
                    self.resolve_expression(scope, condition)?;
                    let loop_scope = self.enter_scope(Some(scope));
                    self.resolve_block(loop_scope, body)
                }
                LoopKindKind::Block(block) => {
                    let loop_scope = self.enter_scope(Some(scope));
                    self.resolve_block(loop_scope, block)
                }
            },
            _ => Ok(()),
        }
    }

    fn resolve_expression(&mut self, scope: ScopeId, expr: &Expression) -> Result<(), SimpleError> {
        match &expr.node {
            ExpressionKind::Identifier(id) => {
                // Allow built-in identifiers and enum variant constructors.
                if let Some((owner, _)) = id.name.split_once("::") {
                    return match self.knows_type(scope, owner) {
                        true => Ok(()),
                        false => Err(SimpleError {
                            code: "E0012".to_string(),
                            message: format!("Unknown type '{owner}' in '{}'", id.name),
                            span: id.span,
                        }),
                    };
                }
                match self.internal_name(&id.name) {
                    true => Ok(()),
                    false => {
                        if self.lookup(scope, &id.name).is_some() {
                            Ok(())
                        } else if self.visible_enum_variant(scope, &id.name) {
                            Ok(())
                        } else {
                            Err(SimpleError {
                                code: "E0425".to_string(),
                                message: format!("Unresolved identifier '{}'", id.name),
                                span: id.span,
                            })
                        }
                    }
                }
            }
            ExpressionKind::Block(block) => {
                let block_scope = self.enter_scope(Some(scope));
                self.resolve_block(block_scope, block)
            }
            ExpressionKind::MergeExpression { base, fields } => {
                if let Some(base_expr) = base {
                    self.resolve_expression(scope, base_expr)?;
                }
                for (_, expr) in fields {
                    self.resolve_expression(scope, expr)?;
                }
                Ok(())
            }
            ExpressionKind::Call { func, args } => {
                self.resolve_expression(scope, func)?;
                for arg in args {
                    self.resolve_expression(scope, arg)?;
                }
                Ok(())
            }
            ExpressionKind::BinaryOp { left, right, .. } => {
                self.resolve_expression(scope, left)?;
                self.resolve_expression(scope, right)
            }
            ExpressionKind::UnaryOp { expr, .. } | ExpressionKind::TryOperator { expr } => self.resolve_expression(scope, expr),
            ExpressionKind::StructInit { fields, .. } => {
                fields.iter().try_for_each(|(_, e)| self.resolve_expression(scope, e))
            }
            ExpressionKind::Closure { params, return_type, body } => {
                let inner = self.enter_scope(Some(scope));
                for (name, ty) in params {
                    ty.iter().try_for_each(|ty| self.resolve_type(scope, ty))?;
                    self.declare(inner, name.clone())?;
                }
                return_type.iter().try_for_each(|ty| self.resolve_type(scope, ty))?;
                self.resolve_expression(inner, body)
            }
            ExpressionKind::FieldAccess { base, field: _ } => {
                self.resolve_expression(scope, base)?;
                Ok(())
            }
            ExpressionKind::Literal(lit) => match &lit.kind {
                LiteralKind::Array(elems) => {
                    for elem in elems {
                        self.resolve_expression(scope, elem)?;
                    }
                    Ok(())
                }
                _ => Ok(()),
            },
            _ => Ok(()),
        }
    }

    fn lookup(&self, mut scope: ScopeId, name: &str) -> Option<DeclId> {
        loop {
            if let Some(decl_id) = self.scopes[scope.0].symbols.get(name) {
                return Some(*decl_id);
            }
            if let Some(parent) = self.scopes[scope.0].parent {
                scope = parent;
            } else {
                break;
            }
        }
        None
    }

    fn visible_enum_variant(&self, mut scope: ScopeId, name: &str) -> bool {
        loop {
            for decl_id in self.scopes[scope.0].symbols.values() {
                if let Some(DeclInfo::Enum { variants }) = self.decls.get(decl_id) {
                    if variants.contains_key(name) {
                        return true;
                    }
                }
            }
            if let Some(parent) = self.scopes[scope.0].parent {
                scope = parent;
            } else {
                break;
            }
        }
        false
    }

    fn declare_pattern(&mut self, scope: ScopeId, pattern: &Pattern) -> Result<(), SimpleError> {
        match &pattern.node {
            PatternKind::Wildcard => Ok(()),
            PatternKind::Identifier(id) => self.declare(scope, id.clone()).map(|_| ()),
            PatternKind::Rest(p) => self.declare_pattern(scope, p),
            PatternKind::Array(elems) => {
                for p in elems {
                    self.declare_pattern(scope, p)?;
                }
                Ok(())
            }
            PatternKind::Literal(_) => Ok(()),
            PatternKind::Struct { fields, .. } => {
                for (_id, p) in fields {
                    self.declare_pattern(scope, p)?;
                }
                Ok(())
            }
            PatternKind::Or(_a, _b) => Ok(()),
            PatternKind::Guard { pattern: p, .. } => self.declare_pattern(scope, p),
            PatternKind::EnumVariant {
                payload: Some(p), ..
            } => self.declare_pattern(scope, p),
            PatternKind::EnumVariant { payload: None, .. } => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Lexer;
    use crate::parser::Parser;

    fn resolve(source: &str) -> Resolver {
        let module = Parser::new(Lexer::new(source.trim().to_string()).tokenize())
            .parse_module()
            .unwrap();
        let mut resolver = Resolver::new();
        resolver.resolve_module(&module, &HashMap::new()).unwrap();
        resolver
    }

    #[test]
    fn resolves_parameters_and_let_bindings() {
        let resolver = resolve(
            "fn compute(count: Int32) -> Int32 { let accumulator: Int32 = 0; return accumulator; }",
        );
        // compute, count, and accumulator.
        assert_eq!(resolver.decls.len(), 3);
    }

    #[test]
    fn errors_on_unknown_identifier() {
        let tokens =
            Lexer::new("namespace main\nfn main() -> Int32 { return missing; }".to_string())
                .tokenize();
        let module = Parser::new(tokens).parse_module().unwrap();
        let mut resolver = Resolver::new();
        let err = resolver
            .resolve_module(&module, &HashMap::new())
            .unwrap_err();
        assert!(err
            .iter()
            .any(|msg| msg.message.contains("Unresolved identifier 'missing'")));
    }

    #[test]
    fn rejects_duplicate_declarations() {
        // Use normalize_source so parse_module gets the required `fn main`.
        // The duplicate Foo structs should still cause a resolver error.
        let tokens = Lexer::new(
            "namespace main\nstruct Foo {} struct Foo {}\nfn main() -> Int32 { return 0; }"
                .to_string(),
        )
        .tokenize();
        let module = Parser::new(tokens).parse_module().unwrap();
        let mut resolver = Resolver::new();
        let err = resolver
            .resolve_module(&module, &HashMap::new())
            .unwrap_err();
        assert!(err.iter().any(|msg| msg.message.contains("Duplicate declaration")));
    }

    #[test]
    fn resolves_generic_type_params_in_function_signatures() {
        let resolver = resolve("fn id<T>(x: T) -> T { return x; }");
        assert!(resolver.decls.len() >= 2);
    }
}
