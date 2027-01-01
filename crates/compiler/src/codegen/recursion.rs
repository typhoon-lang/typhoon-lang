//! Recursion that does not grow. A function that calls itself at its end goes back to
//! its start, as a loop does. Another function that can reach itself frees what it
//! allocated when it returns. Both use the "loop rounds" of ty_mem.c.

use super::emit::NO_ALLOC;
use super::ir_builder::{Again, IrBuilder};
use super::typeregistry::IrFunction;
use crate::ast::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

fn is_call_of(expr: &Expression, name: &str) -> bool {
    matches!(&expr.node, ExpressionKind::Call { func, .. }
        if matches!(&func.node, ExpressionKind::Identifier(id) if id.name == name))
}

fn as_return(expr: Expression) -> Statement {
    let span = expr.span;
    Statement::new_dummy(StatementKind::Return(Some(expr)), span)
}

/// The body of a function, with `return` before each call of itself after which
/// nothing happens.
pub fn return_last_calls(body: &Block, name: &str) -> Block {
    let mut body = body.clone();
    match body.trailing_expression.take() {
        Some(expr) if is_call_of(&expr, name) => body.statements.push(as_return(*expr)),
        Some(mut expr) => {
            return_last_calls_in(&mut expr, name);
            body.trailing_expression = Some(expr);
        }
        None => match body.statements.pop() {
            Some(Statement { node: StatementKind::Expression(expr), .. }) if is_call_of(&expr, name) => {
                body.statements.push(as_return(expr));
            }
            Some(mut last) => {
                match &mut last.node {
                    StatementKind::Expression(expr) => return_last_calls_in(expr, name),
                    StatementKind::If { .. } => return_last_calls_in_if(&mut last, name),
                    StatementKind::Match { arms, .. } => {
                        arms.iter_mut().for_each(|arm| return_last_calls_in(&mut arm.node.body, name));
                    }
                    _ => {}
                }
                body.statements.push(last);
            }
            None => {}
        },
    }
    body
}

fn return_last_calls_in_if(stmt: &mut Statement, name: &str) {
    let StatementKind::If { then_branch, else_branch, .. } = &mut stmt.node else { return };
    *then_branch = return_last_calls(then_branch, name);
    match else_branch.as_mut().map(|e| &mut e.node) {
        Some(ElseBranchKind::Block(block)) => *block = return_last_calls(block, name),
        Some(ElseBranchKind::If(stmt)) => return_last_calls_in_if(stmt, name),
        None => {}
    }
}

fn return_last_calls_in(expr: &mut Expression, name: &str) {
    if is_call_of(expr, name) {
        let (span, block_id) = (expr.span, NodeId(0));
        let statements = vec![as_return(expr.clone())];
        expr.node = ExpressionKind::Block(Block { statements, trailing_expression: None, span, block_id });
        return;
    }
    match &mut expr.node {
        ExpressionKind::Block(block) => *block = return_last_calls(block, name),
        ExpressionKind::Match { arms, .. } => {
            arms.iter_mut().for_each(|arm| return_last_calls_in(&mut arm.node.body, name));
        }
        ExpressionKind::IfLet { then, else_branch, .. } => {
            *then = return_last_calls(then, name);
            if let Some(other) = else_branch {
                return_last_calls_in(other, name);
            }
        }
        _ => {}
    }
}

impl<'a> IrBuilder<'a> {
    fn owned_param(&self, name: &str, i: usize) -> bool {
        self.ownership.owned_params.get(name).and_then(|owned| owned.get(i)).copied().unwrap_or(true)
    }

    /// The body of function `name`, whose parameters have their addresses.
    pub fn emit_body_again(&mut self, name: &str, params: &[Parameter], body: &Block, ret_ty: &str) {
        let (lines, allocas) = (self.lines.len(), self.entry_allocas.len());
        let mut names: Vec<String> = params.iter().map(|p| p.name.name.clone()).collect();
        let slots: Vec<_> = names.iter().map(|n| (self.locals[n].clone(), self.locals_type[n].clone())).collect();
        // The caller still has what it lent us, also once the parameters are others.
        for (i, (slot, ty)) in slots.iter().enumerate() {
            if !self.owned_param(name, i) {
                continue;
            }
            let (lent, copy, val) = (format!("%lent{}", i), self.tmp(), self.tmp());
            self.emit_alloca(&copy, ty);
            self.emit(format!("  {} = load {}, {}* {}", val, ty, ty, slot));
            self.emit(format!("  store {} {}, {}* {}", ty, val, ty, copy));
            self.locals.insert(lent.clone(), copy);
            self.locals_type.insert(lent.clone(), ty.clone());
            names.push(lent);
        }
        let mut rounds = self.rounds_enter(names, None);
        let start = self.label("again");
        self.emit(format!("  br label %{}", start));
        self.emit(format!("{}:", start));
        self.rounds_free(&mut rounds);
        let (lines, allocas) = (lines..self.lines.len(), allocas..self.entry_allocas.len());
        self.emit("  call void @ty_safepoint()".to_string());

        self.again = Some(Again { start, params: slots, used: false });
        if ret_ty == "void" {
            self.emit_body(&return_last_calls(body, name), ret_ty);
        } else {
            self.emit_body(body, ret_ty);
        }
        if self.again.take().is_some_and(|again| again.used) {
            self.rounds_leave(rounds);
        } else {
            self.lines.drain(lines);
            self.entry_allocas.drain(allocas);
        }
    }

    /// The value of a `return`, whose branches may end in calls of the function itself.
    pub fn return_last_calls_of_value<'e>(&self, expr: &'e Expression) -> Cow<'e, Expression> {
        let branches = matches!(expr.node, ExpressionKind::Match { .. } | ExpressionKind::Block(_));
        match &self.current_fn_name {
            Some(name) if branches && self.again.is_some() => {
                let mut expr = expr.clone();
                return_last_calls_in(&mut expr, name);
                Cow::Owned(expr)
            }
            _ => Cow::Borrowed(expr),
        }
    }

    /// `return f(args)` in `f`: sets the parameters and goes back to the start.
    pub fn emit_again(&mut self, expr: &Expression) -> bool {
        let ExpressionKind::Call { func, args } = &expr.node else { return false };
        let ExpressionKind::Identifier(id) = &func.node else { return false };
        if self.current_fn_name.as_ref() != Some(&id.name) {
            return false;
        }
        let Some(again) = &mut self.again else { return false };
        if again.params.len() != args.len() {
            return false;
        }
        again.used = true;
        let (start, params) = (again.start.clone(), again.params.clone());
        let mut values = vec![];
        for (i, (arg, (_, ty))) in args.iter().zip(&params).enumerate() {
            let value = self.emit_borrowed_before(arg, &args[i + 1..]);
            let value_ty = self.expr_llvm_type(arg);
            values.push(self.emit_widen(&value, &value_ty, ty));
        }
        self.emit_chan_drops(0);
        for (value, (slot, ty)) in values.iter().zip(&params) {
            self.emit(format!("  store {} {}, {}* {}", ty, value, ty, slot));
        }
        self.emit(format!("  br label %{}", start));
        true
    }

    /// Renames each function that can reach itself and allocates to `body.f`. The new
    /// `f` calls it, or `region.f` if it is time to free what the call allocates.
    pub fn free_on_return(&mut self, functions: &mut Vec<IrFunction>) {
        let calls: HashMap<String, HashSet<String>> = functions.iter().chain(&self.conc_functions)
            .map(|f| (f.name.clone(), called_in(&f.body))).collect();
        let mut allocate: HashSet<&str> = HashSet::new();
        loop {
            let more: Vec<&str> = calls.iter()
                .filter(|(f, callees)| !allocate.contains(f.as_str()) && callees.iter().any(|callee| match calls.get(callee) {
                    Some(_) => allocate.contains(callee.as_str()),
                    None => !NO_ALLOC.iter().any(|name| format!("@{}(", callee).starts_with(name)),
                }))
                .map(|(f, _)| f.as_str()).collect();
            if more.is_empty() {
                break;
            }
            allocate.extend(more);
        }
        let reaches_itself = |f: &str| {
            let (mut seen, mut next) = (HashSet::new(), vec![f]);
            while let Some(g) = next.pop() {
                for callee in calls.get(g).into_iter().flatten() {
                    if callee == f {
                        return true;
                    }
                    if seen.insert(callee) {
                        next.push(callee);
                    }
                }
            }
            false
        };
        for i in 0..functions.len() {
            let f = &functions[i];
            let complete = |ty: &str| ty == "void" || self.copy_fn_is_complete(ty);
            if !allocate.contains(f.name.as_str())
                || !complete(&f.ret_type)
                || !f.params.iter().skip(1).all(|(_, ty)| complete(ty))
                || !reaches_itself(&f.name)
            {
                continue;
            }
            let mut body = f.clone();
            body.name = format!("body.{}", body.name);
            body.annotations.clear();
            let region = IrFunction { name: format!("region.{}", f.name), body: self.keep_only_result(&body), ..body.clone() };
            functions[i].body = choose(&region, &body);
            functions.extend([region, body]);
        }
    }

    fn keep_only_result(&mut self, body: &IrFunction) -> String {
        let ret = &body.ret_type;
        let mut entry = vec!["entry:".to_string(), "  %call = alloca [7 x i64]".to_string()]; // TyCall
        let mut keep = vec![];
        let mut follow = |s: &mut Self, entry: &mut Vec<String>, name: &str, ty: &str| {
            entry.push(format!("  %{}.slot = alloca {}", name, ty));
            if let Some(copy) = s.copy_fn(ty) {
                keep.push(format!("  %{name}.raw = bitcast {ty}* %{name}.slot to i8*"));
                keep.push(format!("  call void @{copy}(i8* %task, i8* %{name}.raw)"));
            }
        };
        if ret != "void" {
            follow(self, &mut entry, "result", ret);
        }
        // The function may have changed what it was lent.
        for (i, (param, ty)) in body.params.iter().skip(1).enumerate() {
            if self.owned_param(body.name.trim_start_matches("body."), i) {
                follow(self, &mut entry, param, ty);
                entry.push(format!("  store {ty} %{param}, {ty}* %{param}.slot"));
            }
        }
        let call = call_with_params(body);
        let (call, load) = match ret.as_str() {
            "void" => (format!("  {call}"), "  ret void".to_string()),
            _ => (
                format!("  %value = {call}\n  store {ret} %value, {ret}* %result.slot"),
                format!("  %kept = load {ret}, {ret}* %result.slot\n  ret {ret} %kept"),
            ),
        };
        format!(
            "{}\n  %place = bitcast [7 x i64]* %call to i8*\n  call void @ty_call_enter(i8* %task, i8* %place)\n{call}\n  \
             %full = call i32 @ty_call_full(i8* %task, i8* %place)\n  %is_full = icmp ne i32 %full, 0\n  \
             br i1 %is_full, label %free, label %done\nfree:\n  call void @ty_rounds_free_begin(i8* %task, i8* %place)\n{}\n  \
             call void @ty_call_free_end(i8* %task, i8* %place)\n  br label %done\ndone:\n{load}",
            entry.join("\n"), keep.join("\n")
        )
    }
}

/// A call of `f` from a function with the same parameters.
fn call_with_params(f: &IrFunction) -> String {
    let args: Vec<_> = f.params.iter().map(|(name, ty)| format!("{} %{}", ty, name)).collect();
    format!("call {} @{}({})", f.ret_type, f.name, args.join(", "))
}

/// `tail` leaves no frame behind, so this takes no stack.
fn choose(region: &IrFunction, plain: &IrFunction) -> String {
    let end = |f: &IrFunction, value: &str| match f.ret_type.as_str() {
        "void" => format!("  tail {}\n  ret void", call_with_params(f)),
        ret => format!("  {value} = tail {}\n  ret {ret} {value}", call_with_params(f)),
    };
    format!(
        "entry:\n  %wanted = call i32 @ty_call_wanted(i8* %task)\n  %is_wanted = icmp ne i32 %wanted, 0\n  \
         br i1 %is_wanted, label %region, label %plain\nregion:\n{}\nplain:\n{}",
        end(region, "%a"), end(plain, "%b")
    )
}

/// The names of the functions that are called in this code.
fn called_in(body: &str) -> HashSet<String> {
    body.lines()
        .filter_map(|line| line.split_once("call ")?.1.split_once('@')?.1.split_once('('))
        .map(|(name, _)| name.trim().to_string())
        .collect()
}
