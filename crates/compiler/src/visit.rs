//! Goes through a tree and changes it in place. An implementation overrides what
//! it is interested in, and calls the function of the same name here to go deeper.

use crate::ast::*;

pub trait Visit {
    fn expr(&mut self, expr: &mut Expression) {
        expr_parts(self, expr);
    }
    fn stmt(&mut self, stmt: &mut Statement) {
        stmt_parts(self, stmt);
    }
    fn block(&mut self, block: &mut Block) {
        block_parts(self, block);
    }
    fn pattern(&mut self, pattern: &mut Pattern) {
        pattern_parts(self, pattern);
    }
    fn arm(&mut self, arm: &mut MatchArm) {
        arm_parts(self, arm);
    }
    /// A type as written, with all its arguments.
    fn ty(&mut self, _ty: &mut Type) {}
}

pub fn block_parts<V: Visit + ?Sized>(v: &mut V, block: &mut Block) {
    block.statements.iter_mut().for_each(|s| v.stmt(s));
    block.trailing_expression.iter_mut().for_each(|e| v.expr(e));
}

pub fn arm_parts<V: Visit + ?Sized>(v: &mut V, arm: &mut MatchArm) {
    v.pattern(&mut arm.node.pattern);
    arm.node.guard.iter_mut().for_each(|e| v.expr(e));
    v.expr(&mut arm.node.body);
}

pub fn pattern_parts<V: Visit + ?Sized>(v: &mut V, pattern: &mut Pattern) {
    match &mut pattern.node {
        PatternKind::Wildcard | PatternKind::Identifier(_) | PatternKind::Literal(_) => {}
        PatternKind::EnumVariant { payload, .. } => payload.iter_mut().for_each(|p| v.pattern(p)),
        PatternKind::Struct { fields, .. } => fields.iter_mut().for_each(|(_, p)| v.pattern(p)),
        PatternKind::Array(items) => items.iter_mut().for_each(|p| v.pattern(p)),
        PatternKind::Rest(inner) => v.pattern(inner),
        PatternKind::Or(a, b) => {
            v.pattern(a);
            v.pattern(b);
        }
        PatternKind::Guard { pattern, guard } => {
            v.pattern(pattern);
            v.expr(guard);
        }
    }
}

pub fn stmt_parts<V: Visit + ?Sized>(v: &mut V, stmt: &mut Statement) {
    match &mut stmt.node {
        StatementKind::LetBinding { pattern, type_annotation, initializer, else_block, .. } => {
            type_annotation.iter_mut().for_each(|t| v.ty(t));
            v.expr(initializer);
            else_block.iter_mut().for_each(|b| v.block(b));
            v.pattern(pattern);
        }
        StatementKind::Const { type_annotation, initializer, .. } => {
            type_annotation.iter_mut().for_each(|t| v.ty(t));
            v.expr(initializer);
        }
        StatementKind::Expression(expr) | StatementKind::Return(Some(expr)) => v.expr(expr),
        StatementKind::Conc { body } => v.block(body),
        StatementKind::Loop { kind, body } => {
            match &mut kind.node {
                LoopKindKind::Block(block) => v.block(block),
                LoopKindKind::For { pattern, iterator } => {
                    v.expr(iterator);
                    v.pattern(pattern);
                }
                LoopKindKind::While { condition } => v.expr(condition),
            }
            v.block(body);
        }
        StatementKind::If { condition, then_branch, else_branch } => {
            v.expr(condition);
            v.block(then_branch);
            match else_branch.as_mut().map(|e| &mut e.node) {
                Some(ElseBranchKind::Block(block)) => v.block(block),
                Some(ElseBranchKind::If(stmt)) => v.stmt(stmt),
                None => {}
            }
        }
        StatementKind::Match { expr, arms } => {
            v.expr(expr);
            arms.iter_mut().for_each(|a| v.arm(a));
        }
        StatementKind::Return(None)
        | StatementKind::UseDeclaration(_)
        | StatementKind::Break
        | StatementKind::Continue
        | StatementKind::Empty => {}
    }
}

pub fn expr_parts<V: Visit + ?Sized>(v: &mut V, expr: &mut Expression) {
    match &mut expr.node {
        ExpressionKind::Literal(Literal { kind: LiteralKind::Array(items), .. }) => {
            items.iter_mut().for_each(|e| v.expr(e))
        }
        ExpressionKind::Literal(_) | ExpressionKind::Identifier(_) | ExpressionKind::Placeholder(_) => {}
        ExpressionKind::Cast { expr, target_type } => {
            v.expr(expr);
            v.ty(target_type);
        }
        ExpressionKind::UnaryOp { expr, .. }
        | ExpressionKind::TryOperator { expr }
        | ExpressionKind::FieldAccess { base: expr, .. } => v.expr(expr),
        ExpressionKind::BinaryOp { left, right, .. }
        | ExpressionKind::Pipe { left, right }
        | ExpressionKind::IndexAccess { base: left, index: right } => {
            v.expr(left);
            v.expr(right);
        }
        ExpressionKind::Call { func, args } => {
            v.expr(func);
            args.iter_mut().for_each(|e| v.expr(e));
        }
        ExpressionKind::StructInit { fields, .. } => fields.iter_mut().for_each(|(_, e)| v.expr(e)),
        ExpressionKind::MergeExpression { base, fields } => {
            base.iter_mut().for_each(|e| v.expr(e));
            fields.iter_mut().for_each(|(_, e)| v.expr(e));
        }
        ExpressionKind::Block(block) => v.block(block),
        ExpressionKind::Match { expr, arms } => {
            v.expr(expr);
            arms.iter_mut().for_each(|a| v.arm(a));
        }
        ExpressionKind::IfLet { pattern, expr, then, else_branch } => {
            v.expr(expr);
            v.pattern(pattern);
            v.block(then);
            else_branch.iter_mut().for_each(|e| v.expr(e));
        }
        ExpressionKind::Closure { params, return_type, body } => {
            params.iter_mut().filter_map(|(_, ty)| ty.as_mut()).for_each(|t| v.ty(t));
            return_type.iter_mut().for_each(|t| v.ty(t));
            v.expr(body);
        }
    }
}

/// The types and the body of a function, and the types of other declarations.
pub fn decl_parts<V: Visit + ?Sized>(v: &mut V, decl: &mut Declaration) {
    match &mut decl.node {
        DeclarationKind::Function { params, return_type, body, generics, .. } => {
            generics.iter_mut().flat_map(|g| &mut g.node.bounds).for_each(|b| v.ty(&mut b.node.type_name));
            params.iter_mut().for_each(|p| v.ty(&mut p.type_annotation));
            return_type.iter_mut().for_each(|t| v.ty(t));
            v.block(body);
        }
        DeclarationKind::Struct { fields, .. } => fields.iter_mut().for_each(|(_, t)| v.ty(t)),
        DeclarationKind::Enum { variants, .. } => {
            for payload in variants.iter_mut().filter_map(|variant| variant.node.payload.as_mut()) {
                match &mut payload.node {
                    EnumVariantPayloadKind::Unit(ty) => v.ty(ty),
                    EnumVariantPayloadKind::Tuple(types) => types.iter_mut().for_each(|t| v.ty(t)),
                    EnumVariantPayloadKind::Struct(fields) => fields.iter_mut().for_each(|(_, t)| v.ty(t)),
                }
            }
        }
        DeclarationKind::Const { type_annotation, initializer, .. } => {
            type_annotation.iter_mut().for_each(|t| v.ty(t));
            v.expr(initializer);
        }
        DeclarationKind::Newtype { type_alias, .. } => v.ty(type_alias),
        DeclarationKind::Interface { methods, .. } => {
            for sig in methods {
                sig.node.params.iter_mut().for_each(|p| v.ty(&mut p.type_annotation));
                sig.node.return_type.iter_mut().for_each(|t| v.ty(t));
            }
        }
        DeclarationKind::Impl { trait_name, type_name, methods, .. } => {
            v.ty(trait_name);
            v.ty(type_name);
            methods.iter_mut().for_each(|m| decl_parts(v, m));
        }
        DeclarationKind::Extension { type_constraint, methods, .. } => {
            v.ty(type_constraint);
            methods.iter_mut().for_each(|m| decl_parts(v, m));
        }
        DeclarationKind::Use(_) | DeclarationKind::UnsafeOrExtern(_) => {}
    }
}
