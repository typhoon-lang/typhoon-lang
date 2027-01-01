//! Which code never reaches its end.

use crate::ast::*;

/// Whether the code after `block` can never run, because every way through the
/// block returns, breaks, continues or loops forever.
pub fn block_diverges(block: &Block) -> bool {
    block.statements.iter().any(stmt_diverges)
        || block.trailing_expression.as_deref().is_some_and(expr_diverges)
}

pub fn arms_diverge(arms: &[MatchArm]) -> bool {
    !arms.is_empty() && arms.iter().all(|arm| expr_diverges(&arm.node.body))
}

pub fn expr_diverges(expr: &Expression) -> bool {
    match &expr.node {
        ExpressionKind::Block(block) => block_diverges(block),
        ExpressionKind::Match { arms, .. } => arms_diverge(arms),
        ExpressionKind::IfLet { then, else_branch, .. } => {
            block_diverges(then) && else_branch.as_deref().is_some_and(expr_diverges)
        }
        // The compiler writes it where nothing ever gets.
        ExpressionKind::Placeholder(_) => true,
        _ => false,
    }
}

pub fn stmt_diverges(stmt: &Statement) -> bool {
    match &stmt.node {
        StatementKind::Return(_) | StatementKind::Break | StatementKind::Continue => true,
        StatementKind::Expression(expr) => expr_diverges(expr),
        StatementKind::Match { arms, .. } => arms_diverge(arms),
        StatementKind::If { then_branch, else_branch: Some(other), .. } => {
            block_diverges(then_branch)
                && match &other.node {
                    ElseBranchKind::Block(block) => block_diverges(block),
                    ElseBranchKind::If(stmt) => stmt_diverges(stmt),
                }
        }
        StatementKind::Loop { kind, body } => {
            let endless = match &kind.node {
                LoopKindKind::Block(_) => true,
                LoopKindKind::While { condition, .. } => matches!(
                    &condition.node,
                    ExpressionKind::Literal(Literal { kind: LiteralKind::Bool(true), .. })
                ),
                LoopKindKind::For { .. } => false,
            };
            endless && !block_breaks(body)
        }
        _ => false,
    }
}

/// Whether `block` has a `break` for the loop around it.
fn block_breaks(block: &Block) -> bool {
    block.statements.iter().any(stmt_breaks)
        || block.trailing_expression.as_deref().is_some_and(expr_breaks)
}

fn expr_breaks(expr: &Expression) -> bool {
    let arms_break = |arms: &[MatchArm]| {
        arms.iter().any(|arm| arm.node.guard.as_ref().is_some_and(expr_breaks) || expr_breaks(&arm.node.body))
    };
    match &expr.node {
        ExpressionKind::Block(block) => block_breaks(block),
        ExpressionKind::Match { expr, arms } => expr_breaks(expr) || arms_break(arms),
        ExpressionKind::IfLet { expr, then, else_branch, .. } => {
            expr_breaks(expr) || block_breaks(then) || else_branch.as_deref().is_some_and(expr_breaks)
        }
        ExpressionKind::Literal(Literal { kind: LiteralKind::Array(items), .. }) => items.iter().any(expr_breaks),
        ExpressionKind::Literal(_) | ExpressionKind::Identifier(_) | ExpressionKind::Placeholder(_) | ExpressionKind::Closure { .. } => false,
        ExpressionKind::Cast { expr, .. }
        | ExpressionKind::UnaryOp { expr, .. }
        | ExpressionKind::TryOperator { expr }
        | ExpressionKind::FieldAccess { base: expr, .. } => expr_breaks(expr),
        ExpressionKind::BinaryOp { left, right, .. }
        | ExpressionKind::Pipe { left, right }
        | ExpressionKind::IndexAccess { base: left, index: right } => expr_breaks(left) || expr_breaks(right),
        ExpressionKind::Call { func, args } => expr_breaks(func) || args.iter().any(expr_breaks),
        ExpressionKind::StructInit { fields, .. } => fields.iter().any(|(_, e)| expr_breaks(e)),
        ExpressionKind::MergeExpression { base, fields } => {
            base.as_deref().is_some_and(expr_breaks) || fields.iter().any(|(_, e)| expr_breaks(e))
        }
    }
}

fn stmt_breaks(stmt: &Statement) -> bool {
    match &stmt.node {
        StatementKind::Break => true,
        StatementKind::Expression(expr) => expr_breaks(expr),
        StatementKind::LetBinding { initializer, else_block, .. } => {
            expr_breaks(initializer) || else_block.as_ref().is_some_and(block_breaks)
        }
        StatementKind::Return(Some(expr)) | StatementKind::Const { initializer: expr, .. } => expr_breaks(expr),
        StatementKind::Match { expr, arms } => {
            expr_breaks(expr)
                || arms.iter().any(|arm| arm.node.guard.as_ref().is_some_and(expr_breaks) || expr_breaks(&arm.node.body))
        }
        StatementKind::If { condition, then_branch, else_branch } => {
            expr_breaks(condition)
                || block_breaks(then_branch)
                || else_branch.as_ref().is_some_and(|other| match &other.node {
                    ElseBranchKind::Block(block) => block_breaks(block),
                    ElseBranchKind::If(stmt) => stmt_breaks(stmt),
                })
        }
        // What a `for` goes through is evaluated before its loop.
        StatementKind::Loop { kind, .. } => {
            matches!(&kind.node, LoopKindKind::For { iterator, .. } if expr_breaks(iterator))
        }
        _ => false,
    }
}
