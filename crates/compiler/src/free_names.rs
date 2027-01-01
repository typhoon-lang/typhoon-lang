//! The names a block uses but does not define: what a `conc` block captures.

use crate::ast::*;
use std::collections::HashMap;

/// In order of first use. Includes functions and enum variants; callers keep
/// the names they know as variables.
pub fn free_names(block: &Block) -> Vec<String> {
    let mut names = FreeNames::default();
    names.block(block);
    names.free
}

pub fn free_names_in(exprs: &[Expression]) -> Vec<String> {
    let mut names = FreeNames::default();
    exprs.iter().for_each(|e| names.expr(e));
    names.free
}

/// Whether channel `name`, created just before `rest`, may still be used when
/// its block ends. Sending and receiving end before that, and a `conc` block
/// has its own share of the channel; any other use could store it somewhere.
/// `trailing`, the value of the block, is computed after the block has ended.
pub fn chan_escapes(name: &str, rest: &[Statement], trailing: Option<&Expression>) -> bool {
    let mut names = FreeNames { only_escapes: true, ..Default::default() };
    rest.iter().for_each(|s| names.stmt(s));
    names.only_escapes = false;
    trailing.into_iter().for_each(|e| names.expr(e));
    names.free.iter().any(|n| n == name)
}

#[derive(Default)]
struct FreeNames {
    only_escapes: bool,
    bound: Vec<String>,
    free: Vec<String>,
}

impl FreeNames {
    fn scoped(&mut self, f: impl FnOnce(&mut Self)) {
        let outer = self.bound.len();
        f(self);
        self.bound.truncate(outer);
    }

    fn bind(&mut self, pattern: &Pattern) {
        let mut binders = HashMap::new();
        pattern.collect_binders(&mut binders);
        self.bound.extend(binders.into_keys());
    }

    fn block(&mut self, block: &Block) {
        self.scoped(|s| {
            for stmt in &block.statements {
                s.stmt(stmt);
            }
            if let Some(expr) = &block.trailing_expression {
                s.expr(expr);
            }
        });
    }

    fn arms(&mut self, arms: &[MatchArm]) {
        for arm in arms {
            self.scoped(|s| {
                s.bind(&arm.node.pattern);
                if let Some(guard) = &arm.node.guard {
                    s.expr(guard);
                }
                s.expr(&arm.node.body);
            });
        }
    }

    fn stmt(&mut self, stmt: &Statement) {
        match &stmt.node {
            StatementKind::LetBinding { pattern, initializer, else_block, .. } => {
                self.expr(initializer);
                if let Some(block) = else_block {
                    self.block(block);
                }
                self.bind(pattern);
            }
            StatementKind::Const { name, initializer, .. } => {
                self.expr(initializer);
                self.bound.push(name.name.clone());
            }
            StatementKind::Expression(expr) | StatementKind::Return(Some(expr)) => self.expr(expr),
            StatementKind::Conc { .. } if self.only_escapes => {}
            StatementKind::Conc { body } => self.block(body),
            StatementKind::Loop { kind, body } => self.scoped(|s| {
                match &kind.node {
                    LoopKindKind::Block(_) => {}
                    LoopKindKind::For { pattern, iterator, .. } => {
                        s.expr(iterator);
                        s.bind(pattern);
                    }
                    LoopKindKind::While { condition, .. } => s.expr(condition),
                }
                s.block(body);
            }),
            StatementKind::If { condition, then_branch, else_branch } => {
                self.expr(condition);
                self.block(then_branch);
                match else_branch.as_ref().map(|e| &e.node) {
                    Some(ElseBranchKind::Block(block)) => self.block(block),
                    Some(ElseBranchKind::If(stmt)) => self.stmt(stmt),
                    None => {}
                }
            }
            StatementKind::Match { expr, arms } => {
                self.expr(expr);
                self.arms(arms);
            }
            StatementKind::Return(None)
            | StatementKind::UseDeclaration(_)
            | StatementKind::Break
            | StatementKind::Continue
            | StatementKind::Empty => {}
        }
    }

    fn expr(&mut self, expr: &Expression) {
        match &expr.node {
            ExpressionKind::Identifier(id) => {
                if !self.bound.contains(&id.name) && !self.free.contains(&id.name) {
                    self.free.push(id.name.clone());
                }
            }
            ExpressionKind::Literal(literal) => {
                if let LiteralKind::Array(items) = &literal.kind {
                    items.iter().for_each(|e| self.expr(e));
                }
            }
            ExpressionKind::Cast { expr, .. }
            | ExpressionKind::UnaryOp { expr, .. }
            | ExpressionKind::TryOperator { expr }
            | ExpressionKind::FieldAccess { base: expr, .. } => self.expr(expr),
            ExpressionKind::BinaryOp { left, right, .. }
            | ExpressionKind::Pipe { left, right }
            | ExpressionKind::IndexAccess { base: left, index: right } => {
                self.expr(left);
                self.expr(right);
            }
            ExpressionKind::Call { func, args } => {
                let chan_use = matches!(&func.node, ExpressionKind::FieldAccess { base, field }
                    if matches!(base.node, ExpressionKind::Identifier(_))
                        && matches!(field.name.as_str(), "send" | "recv" | "try_send" | "try_recv" | "close"));
                if !(chan_use && self.only_escapes) {
                    self.expr(func);
                }
                args.iter().for_each(|e| self.expr(e));
            }
            ExpressionKind::StructInit { fields, .. } => {
                fields.iter().for_each(|(_, e)| self.expr(e));
            }
            ExpressionKind::MergeExpression { base, fields } => {
                if let Some(base) = base {
                    self.expr(base);
                }
                fields.iter().for_each(|(_, e)| self.expr(e));
            }
            ExpressionKind::Block(block) => self.block(block),
            ExpressionKind::Match { expr, arms } => {
                self.expr(expr);
                self.arms(arms);
            }
            ExpressionKind::IfLet { pattern, expr, then, else_branch } => {
                self.expr(expr);
                self.scoped(|s| {
                    s.bind(pattern);
                    s.block(then);
                });
                if let Some(e) = else_branch {
                    self.expr(e);
                }
            }
            ExpressionKind::Placeholder(_) => {}
            ExpressionKind::Closure { params, body, .. } => self.scoped(|s| {
                s.bound.extend(params.iter().map(|(name, _)| name.name.clone()));
                s.expr(body);
            }),
        }
    }
}
