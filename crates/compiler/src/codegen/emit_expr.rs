//! Expression emission
//!
//! Handles emission of all expression kinds: literals, identifiers, calls,
//! binary ops, field access, index access, casts, match, if-let, etc.

use crate::ast::*;
use crate::codegen::copy::copy_arg;
use crate::codegen::effects::LOOP;
use crate::codegen::ir_builder::IrBuilder;
use crate::codegen::typeregistry::{held, IrFunction, TypeRegistry, CHAN_TY};
use crate::codegen::{
    array_elem_type_from_str, is_no_task_intrinsic, link_symbol_name, parse_enum_from_mangled,
    runtime_intrinsic_name,
};
use crate::flow::arms_diverge;
use crate::free_names::free_names_in;
use crate::type_inference::InferType;

/// Whether evaluating `expr` could assign to a variable of this function.
fn may_assign(expr: &Expression) -> bool {
    match &expr.node {
        ExpressionKind::Identifier(_) => false,
        ExpressionKind::Literal(literal) => match &literal.kind {
            LiteralKind::Array(items) => items.iter().any(may_assign),
            _ => false,
        },
        ExpressionKind::BinaryOp { op, left, right } => {
            *op == Operator::Assign || may_assign(left) || may_assign(right)
        }
        ExpressionKind::UnaryOp { expr, .. } | ExpressionKind::Cast { expr, .. } => {
            may_assign(expr)
        }
        ExpressionKind::FieldAccess { base, .. } => may_assign(base),
        ExpressionKind::IndexAccess { base, index } => may_assign(base) || may_assign(index),
        ExpressionKind::Call { func, args } => may_assign(func) || args.iter().any(may_assign),
        ExpressionKind::StructInit { fields, .. } => fields.iter().any(|(_, e)| may_assign(e)),
        _ => true,
    }
}

fn same_place(a: &Expression, b: &Expression) -> bool {
    match (&a.node, &b.node) {
        (ExpressionKind::Identifier(a), ExpressionKind::Identifier(b)) => a.name == b.name,
        (ExpressionKind::FieldAccess { base: a, field: f }, ExpressionKind::FieldAccess { base: b, field: g }) => {
            f.name == g.name && same_place(a, b)
        }
        _ => false,
    }
}

/// What is added to an array: another one, or a value and its type.
enum Added {
    Array(String),
    Element((String, String)),
}

/// An array literal with more values than this is filled by several functions.
/// Unoptimized code gives every temporary its own stack slot, so one function
/// would need more stack than a task has.
const LITERAL_CHUNK: usize = 256;

/// How many values are written out in `expr`.
fn literal_size(expr: &Expression) -> usize {
    match &expr.node {
        ExpressionKind::Literal(Literal { kind: LiteralKind::Array(items), .. }) => {
            1 + items.iter().map(literal_size).sum::<usize>()
        }
        ExpressionKind::StructInit { fields, .. } => {
            1 + fields.iter().map(|(_, e)| literal_size(e)).sum::<usize>()
        }
        ExpressionKind::Call { args, .. } => 1 + args.iter().map(literal_size).sum::<usize>(),
        _ => 1,
    }
}

impl<'a> IrBuilder<'a> {
    // ── Expression emission ───────────────────────────────────────────────────

    pub fn emit_expr(&mut self, expr: &Expression) -> String {
        match &expr.node {
            ExpressionKind::Literal(Literal {
                kind: LiteralKind::Int(v, _),
                ..
            }) => v.to_string(),
            ExpressionKind::Literal(Literal {
                kind: LiteralKind::Bool(v),
                ..
            }) => if *v { "1" } else { "0" }.to_string(),
            ExpressionKind::Literal(Literal {
                kind: LiteralKind::Float(v, _),
                ..
            }) => {
                let ty = self.expr_llvm_type(expr);
                self.emit_float(*v, &ty)
            }
            ExpressionKind::Literal(Literal {
                kind: LiteralKind::Str(v),
                ..
            }) => self.emit_string(v),
            ExpressionKind::Literal(Literal {
                kind: LiteralKind::Array(elems),
                ..
            }) => {
                let elem_ty = self.array_literal_elem_ty(expr);
                let out = self.tmp();
                let elem_size = self.reg.llvm_const_sizeof(&elem_ty);
                let align = self.reg.llvm_const_alignof(&elem_ty);
                let copy = self.copy_fn(&elem_ty);
                let tv = self.emit_task_load();
                // Filled in place: a task's stack is too small for a large literal.
                self.emit(format!("  {} = call %struct.TyArray* @ty_array_from_fixed(i8* {}, i8* null, i64 {}, i64 {}, i64 {}, {})", out, tv, elems.len(), elem_size, align, copy_arg(copy.as_deref())));
                let field = self.tmp();
                self.emit(format!("  {} = bitcast %struct.TyArray* {} to {}**", field, out, elem_ty));
                let data = self.tmp();
                self.emit(format!("  {} = load {}*, {}** {}", data, elem_ty, elem_ty, field));
                if elems.iter().map(literal_size).sum::<usize>() > LITERAL_CHUNK
                    && !elems.iter().any(may_assign)
                {
                    self.emit_literal_chunks(elems, &elem_ty, &data);
                } else {
                    self.emit_literal_elems(elems, &elem_ty, &data);
                }
                out
            }
            ExpressionKind::Identifier(id) => {
                if let Some(slot) = self.locals.get(&id.name).cloned() {
                    let ty = self
                        .locals_type
                        .get(&id.name)
                        .cloned()
                        .unwrap_or_else(|| "i32".to_string());
                    let tmp = self.tmp();
                    self.emit(format!("  {} = load {}, {}* {}", tmp, ty, ty, slot));
                    return self.share_arrays(tmp, &ty);
                }
                if self.enum_variants.contains_key(&id.name) {
                    return self.emit_adt_constructor(&id.name, expr, &[]);
                }
                "0".to_string()
            }
            ExpressionKind::Block(block) => {
                let ret_ty = self.current_fn_ret_ty.clone();
                self.in_scope(|s| {
                    if s.emit_block_stmts(block, &ret_ty) {
                        return "undef".to_string();
                    }
                    block
                        .trailing_expression
                        .as_ref()
                        .map(|e| s.emit_expr(e))
                        .unwrap_or_else(|| "0".to_string())
                })
            }
            ExpressionKind::StructInit { name, fields } => {
                if fields.is_empty() && self.reg.opaque_structs.contains(&name.name) {
                    let struct_ty = format!("%struct.{}*", name.name);
                    if let Some(factory) = self.reg.default_factories.get(&struct_ty).cloned() {
                        let tmp = self.tmp();
                        let args = self
                            .reg
                            .func_sigs
                            .get(&factory)
                            .filter(|(_, params)| params.is_empty())
                            .map_or("i8* %task", |_| "");
                        self.emit(format!(
                            "  {} = call {} @{}({})",
                            tmp, struct_ty, factory, args
                        ));
                        return tmp;
                    }
                    return "null".to_string();
                }
                let struct_ty = format!("%struct.{}", name.name);
                let mut cur = "undef".to_string();
                for (field_name, field_expr) in fields {
                    let (idx, fty) = self.reg.struct_field_info(&name.name, &field_name.name);
                    let val = self.emit_as(field_expr, &fty);
                    let next = self.tmp();
                    self.emit(format!(
                        "  {} = insertvalue {} {}, {} {}, {}",
                        next, struct_ty, cur, fty, val, idx
                    ));
                    cur = next;
                }
                cur
            }
            ExpressionKind::MergeExpression { base, fields } => {
                let (mut cur, base_ty) = match base {
                    Some(b) => (self.emit_expr(b), self.expr_llvm_type(b)),
                    None => ("undef".to_string(), "%struct.?".to_string()),
                };
                let struct_name = base_ty.trim_start_matches("%struct.").to_string();
                for (field_name, field_expr) in fields {
                    let (idx, fty) = self.reg.struct_field_info(&struct_name, &field_name.name);
                    let val = self.emit_as(field_expr, &fty);
                    let next = self.tmp();
                    self.emit(format!(
                        "  {} = insertvalue {} {}, {} {}, {}",
                        next, base_ty, cur, fty, val, idx
                    ));
                    cur = next;
                }
                cur
            }
            ExpressionKind::FieldAccess { base, field } => {
                if self.is_place(expr) {
                    let (val, ty) = self.load_place(expr);
                    return self.share_arrays(val, &ty);
                }
                let base_val = self.emit_expr(base);
                let base_ty = self.expr_llvm_type(base);
                let struct_name = base_ty.trim_start_matches("%struct.").to_string();
                let (idx, field_ty) = self.reg.struct_field_info(&struct_name, &field.name);
                let tmp = self.tmp();
                self.emit(format!(
                    "  {} = extractvalue {} {}, {}",
                    tmp, base_ty, base_val, idx
                ));
                self.share_arrays(tmp, &field_ty)
            }
            ExpressionKind::IndexAccess { base, index } => self.emit_index(expr, base, index),
            ExpressionKind::Call { func, args } => self.emit_call(expr, func, args),
            ExpressionKind::TryOperator { expr } => self.emit_expr(expr),
            ExpressionKind::Match { expr: matched, arms } => {
                let ty = Some(self.expr_llvm_type(expr)).filter(|_| !arms_diverge(arms));
                self.emit_match(matched, arms, ty)
            }
            ExpressionKind::BinaryOp { op, left, right } => self.emit_binop(op, left, right),
            ExpressionKind::UnaryOp { op, expr: inner } => {
                let v = self.emit_expr(inner);
                let ty = self.expr_llvm_type(inner);
                let tmp = self.tmp();
                match op {
                    Operator::Not => {
                        if ty == "i1" {
                            self.emit(format!("  {} = xor i1 {}, 1", tmp, v));
                        } else {
                            // Fallback: treat as int-like; compare to 0.
                            self.emit(format!("  {} = icmp eq {} {}, 0", tmp, ty, v));
                        }
                    }
                    Operator::Sub => {
                        if matches!(ty.as_str(), "half" | "float" | "double") {
                            self.emit(format!("  {} = fneg {} {}", tmp, ty, v));
                        } else {
                            self.emit(format!("  {} = sub {} 0, {}", tmp, ty, v));
                        }
                    }
                    _ => return "0".to_string(),
                }
                tmp
            }
            ExpressionKind::IfLet {
                pattern,
                expr: matched,
                then,
                else_branch,
            } => {
                self.emit_if_let(pattern, matched, then, else_branch.as_deref());
                "0".to_string()
            }
            ExpressionKind::Cast {
                expr: inner,
                target_type,
            } => self.emit_cast(inner, target_type),
            // See expand.rs: no value gets here.
            ExpressionKind::Placeholder(_) => {
                if !self.terminated() {
                    self.emit("  unreachable".to_string());
                }
                "0".to_string()
            }
            _ => "0".to_string(),
        }
    }

    // ── Cast (as) ─────────────────────────────────────────────────────────────

    fn emit_cast(&mut self, inner: &Expression, target_type: &Type) -> String {
        if let (ExpressionKind::Call { args, .. }, true) = (&inner.node, inner.node.is_chan_call()) {
            if let Some(elem) = Self::chan_elem_type_from_annotation(target_type) {
                let elem_ty = held(self.lower_type(elem));
                return self.emit_chan_new(&elem_ty, args);
            }
        }
        let src_val = self.emit_expr(inner);
        let src_ty = self.expr_llvm_type(inner);
        let dst_ty = self.reg.lower_type(target_type, &self.reg.opaque_structs);

        // Recover the ACTUAL emitted type from the last emitted instruction.
        let actual_src_ty = match &inner.node {
            ExpressionKind::Call { .. } => self
                .lines
                .iter()
                .rev()
                .find_map(|l| {
                    let t = l.trim_start();
                    if t.starts_with(&format!("{} = ", src_val)) {
                        let after_eq = t.strip_prefix(&format!("{} = ", src_val)).unwrap_or("");
                        if let Some(rest) = after_eq.strip_prefix("call ") {
                            return rest.split_whitespace().next().map(|s| s.to_string());
                        }
                        if let Some(rest) = after_eq.strip_prefix("load ") {
                            return rest.split(',').next().map(|s| s.trim().to_string());
                        }
                        // Any other instruction starts with an opcode, not a type.
                        return Some(src_ty.clone());
                    }
                    None
                })
                .unwrap_or_else(|| src_ty.clone()),
            _ => src_ty.clone(),
        };

        if actual_src_ty == dst_ty {
            return src_val;
        }
        if dst_ty == "i64" && actual_src_ty != "i1" && src_val.parse::<i64>().is_ok() {
            return self.emit_widen(&src_val, &actual_src_ty, &dst_ty);
        }

        let int_bits = |t: &str| -> Option<u32> {
            match t {
                "i1" => Some(1),
                "i8" => Some(8),
                "i16" => Some(16),
                "i32" => Some(32),
                "i64" => Some(64),
                _ => None,
            }
        };
        let float_bits = |t: &str| -> Option<u32> {
            match t {
                "half" => Some(16),
                "float" => Some(32),
                "double" => Some(64),
                _ => None,
            }
        };

        let tmp = self.tmp();
        let instr = match (
            int_bits(&actual_src_ty),
            int_bits(&dst_ty),
            float_bits(&actual_src_ty),
            float_bits(&dst_ty),
        ) {
            (Some(s), Some(d), _, _) if s < d => {
                format!(
                    "  {} = sext {} {} to {}",
                    tmp, actual_src_ty, src_val, dst_ty
                )
            }
            (Some(s), Some(d), _, _) if s > d => {
                format!(
                    "  {} = trunc {} {} to {}",
                    tmp, actual_src_ty, src_val, dst_ty
                )
            }
            (_, _, Some(s), Some(d)) if s < d => {
                format!(
                    "  {} = fpext {} {} to {}",
                    tmp, actual_src_ty, src_val, dst_ty
                )
            }
            (_, _, Some(s), Some(d)) if s > d => {
                format!(
                    "  {} = fptrunc {} {} to {}",
                    tmp, actual_src_ty, src_val, dst_ty
                )
            }
            (Some(_), _, _, Some(_)) => {
                format!(
                    "  {} = sitofp {} {} to {}",
                    tmp, actual_src_ty, src_val, dst_ty
                )
            }
            (_, Some(_), Some(_), _) => {
                format!(
                    "  {} = fptosi {} {} to {}",
                    tmp, actual_src_ty, src_val, dst_ty
                )
            }
            _ if actual_src_ty.ends_with('*') && dst_ty.ends_with('*') => {
                format!(
                    "  {} = bitcast {} {} to {}",
                    tmp, actual_src_ty, src_val, dst_ty
                )
            }
            (Some(_), _, _, _) if dst_ty.ends_with('*') => {
                format!(
                    "  {} = inttoptr {} {} to {}",
                    tmp, actual_src_ty, src_val, dst_ty
                )
            }
            (_, Some(_), _, _) if actual_src_ty.ends_with('*') => {
                format!(
                    "  {} = ptrtoint {} {} to {}",
                    tmp, actual_src_ty, src_val, dst_ty
                )
            }
            _ => {
                format!(
                    "  {} = bitcast {} {} to {}",
                    tmp, actual_src_ty, src_val, dst_ty
                )
            }
        };
        self.emit(instr);
        tmp
    }

    // ── Binary operations ─────────────────────────────────────────────────────

    fn emit_binop(&mut self, op: &Operator, left: &Expression, right: &Expression) -> String {
        if let Some(result) = self.emit_array_op(op, left, right) {
            return result;
        }
        if *op == Operator::Assign {
            let (slot, lval_ty) = self.resolve_lvalue(left);
            let rhs_val = self.emit_expr(right);
            let rhs_ty = self.expr_llvm_type(right);
            let rhs_val = self.emit_widen(&rhs_val, &rhs_ty, &lval_ty);
            self.emit(format!(
                "  store {} {}, {}* {}",
                lval_ty, rhs_val, lval_ty, slot
            ));
            return rhs_val;
        }

        if *op == Operator::Pipe {
            return self.emit_pipe(left, right);
        }

        if matches!(op, Operator::And | Operator::Or) {
            return self.emit_logical(*op == Operator::And, left, right);
        }

        let (left_ty, right_ty) = (self.expr_llvm_type(left), self.expr_llvm_type(right));
        let ty = Self::wider_llvm_type(left_ty, right_ty);
        let lhs = self.emit_as(left, &ty);
        let rhs = self.emit_as(right, &ty);
        if *op == Operator::Eq {
            return self.emit_equal(&ty, &lhs, &rhs);
        }
        let dst = self.tmp();
        if *op == Operator::Add && ty == "%struct.Str*" {
            let task = self.emit_task_load();
            self.emit(format!("  {dst} = call {ty} @ty_str_join(i8* {task}, {ty} {lhs}, {ty} {rhs})"));
            return dst;
        }
        if *op == Operator::Ne && ty == "%struct.Str*" {
            let equal = self.emit_equal(&ty, &lhs, &rhs);
            self.emit(format!("  {} = xor i1 {}, 1", dst, equal));
            return dst;
        }
        let instr = self.arith_instr(op, &ty, &lhs, &rhs, &dst);
        self.emit(instr);
        dst
    }

    /// `&&` and `||` look at the right side only if the left does not decide.
    fn emit_logical(&mut self, and: bool, left: &Expression, right: &Expression) -> String {
        let slot = self.tmp();
        self.emit_alloca(&slot, "i1");
        let lhs = self.emit_expr(left);
        self.emit(format!("  store i1 {}, i1* {}", lhs, slot));
        let (rhs_lbl, end_lbl) = (self.label("logic_rhs"), self.label("logic_end"));
        let (on_true, on_false) = if and { (&rhs_lbl, &end_lbl) } else { (&end_lbl, &rhs_lbl) };
        self.emit(format!("  br i1 {}, label %{}, label %{}", lhs, on_true, on_false));
        self.emit(format!("{}:", rhs_lbl));
        let rhs = self.emit_expr(right);
        self.emit(format!("  store i1 {}, i1* {}", rhs, slot));
        self.emit(format!("  br label %{}", end_lbl));
        self.emit(format!("{}:", end_lbl));
        let result = self.tmp();
        self.emit(format!("  {} = load i1, i1* {}", result, slot));
        result
    }

    pub fn emit_equal(&mut self, ty: &str, a: &str, b: &str) -> String {
        let result = self.tmp();
        if ty == "%struct.Str*" {
            let same = self.tmp();
            self.emit(format!("  {} = call i32 @ty_str_eq({} {}, {} {})", same, ty, a, ty, b));
            self.emit(format!("  {} = icmp ne i32 {}, 0", result, same));
        } else {
            let instr = self.arith_instr(&Operator::Eq, ty, a, b, &result);
            self.emit(instr);
        }
        result
    }

    /// LLVM reads a decimal constant only if it is exact, so write its bits.
    pub fn emit_float(&mut self, v: f64, ty: &str) -> String {
        let bits = |v: f64| format!("0x{:016X}", v.to_bits());
        match ty {
            "float" => bits(v as f32 as f64),
            "half" => {
                let tmp = self.tmp();
                self.emit(format!("  {} = fptrunc double {} to half", tmp, bits(v)));
                tmp
            }
            _ => bits(v),
        }
    }

    fn arith_instr(&self, op: &Operator, ty: &str, lhs: &str, rhs: &str, dst: &str) -> String {
        let is_float = matches!(ty, "float" | "double" | "half");
        let is_bool = ty == "i1";
        if is_float {
            match op {
                Operator::Add => {
                    format!("  {} = fadd {} {}, {}", dst, ty, lhs, rhs)
                }
                Operator::Sub => {
                    format!("  {} = fsub {} {}, {}", dst, ty, lhs, rhs)
                }
                Operator::Mul => {
                    format!("  {} = fmul {} {}, {}", dst, ty, lhs, rhs)
                }
                Operator::Div => {
                    format!("  {} = fdiv {} {}, {}", dst, ty, lhs, rhs)
                }
                Operator::Mod => format!("  {} = frem {} {}, {}", dst, ty, lhs, rhs),
                Operator::Eq => format!("  {} = fcmp oeq {} {}, {}", dst, ty, lhs, rhs),
                Operator::Ne => format!("  {} = fcmp une {} {}, {}", dst, ty, lhs, rhs),
                Operator::Lt => format!("  {} = fcmp olt {} {}, {}", dst, ty, lhs, rhs),
                Operator::Gt => format!("  {} = fcmp ogt {} {}, {}", dst, ty, lhs, rhs),
                Operator::Le => format!("  {} = fcmp ole {} {}, {}", dst, ty, lhs, rhs),
                Operator::Ge => format!("  {} = fcmp oge {} {}, {}", dst, ty, lhs, rhs),
                _ => format!("  {} = fadd {} {}, {}", dst, ty, lhs, rhs),
            }
        } else if is_bool {
            match op {
                Operator::And | Operator::BitAnd => format!("  {} = and i1 {}, {}", dst, lhs, rhs),
                Operator::Or | Operator::BitOr => format!("  {} = or i1 {}, {}", dst, lhs, rhs),
                Operator::Eq => format!("  {} = icmp eq i1 {}, {}", dst, lhs, rhs),
                Operator::Ne => format!("  {} = icmp ne i1 {}, {}", dst, lhs, rhs),
                _ => format!("  {} = or i1 {}, {}", dst, lhs, rhs),
            }
        } else {
            match op {
                Operator::Add => {
                    format!("  {} = add {} {}, {}", dst, ty, lhs, rhs)
                }
                Operator::Sub => {
                    format!("  {} = sub {} {}, {}", dst, ty, lhs, rhs)
                }
                Operator::Mul => {
                    format!("  {} = mul {} {}, {}", dst, ty, lhs, rhs)
                }
                Operator::Div => {
                    format!("  {} = sdiv {} {}, {}", dst, ty, lhs, rhs)
                }
                Operator::Mod => format!("  {} = srem {} {}, {}", dst, ty, lhs, rhs),
                Operator::Eq => format!("  {} = icmp eq {} {}, {}", dst, ty, lhs, rhs),
                Operator::Ne => format!("  {} = icmp ne {} {}, {}", dst, ty, lhs, rhs),
                Operator::Lt => format!("  {} = icmp slt {} {}, {}", dst, ty, lhs, rhs),
                Operator::Gt => format!("  {} = icmp sgt {} {}, {}", dst, ty, lhs, rhs),
                Operator::Le => format!("  {} = icmp sle {} {}, {}", dst, ty, lhs, rhs),
                Operator::Ge => format!("  {} = icmp sge {} {}, {}", dst, ty, lhs, rhs),
                Operator::And => format!("  {} = and {} {}, {}", dst, ty, lhs, rhs),
                Operator::Or => format!("  {} = or {} {}, {}", dst, ty, lhs, rhs),
                Operator::BitAnd => format!("  {} = and {} {}, {}", dst, ty, lhs, rhs),
                Operator::BitOr => format!("  {} = or {} {}, {}", dst, ty, lhs, rhs),
                Operator::BitXor => format!("  {} = xor {} {}, {}", dst, ty, lhs, rhs),
                Operator::Shl => format!("  {} = shl {} {}, {}", dst, ty, lhs, rhs),
                Operator::Shr => format!("  {} = ashr {} {}, {}", dst, ty, lhs, rhs),
                _ => format!("  {} = add {} {}, {}", dst, ty, lhs, rhs),
            }
        }
    }

    /// Resolve an lvalue expression to its (alloca_slot, element_type).
    fn resolve_lvalue(&mut self, expr: &Expression) -> (String, String) {
        match &expr.node {
            ExpressionKind::Identifier(id) => {
                let slot = self.locals.get(&id.name).cloned().unwrap_or_else(|| {
                    self.emit(format!("  ; undefined lvalue: {}", id.name));
                    "null ; UNDEFINED".to_string()
                });
                let ty = self
                    .locals_type
                    .get(&id.name)
                    .cloned()
                    .unwrap_or_else(|| "i32".to_string());
                (slot, ty)
            }
            ExpressionKind::IndexAccess { base, index } => {
                let (base_ptr, array_ty) = match &base.node {
                    ExpressionKind::Identifier(id) => (
                        self.locals
                            .get(&id.name)
                            .cloned()
                            .unwrap_or(id.name.clone()),
                        self.locals_type
                            .get(&id.name)
                            .cloned()
                            .unwrap_or_else(|| "[0 x i32]".to_string()),
                    ),
                    _ => (self.emit_expr(base), "[0 x i32]".to_string()),
                };
                let elem_ty = array_elem_type_from_str(&array_ty);
                let idx_val = self.emit_expr(index);
                let gep = self.tmp();
                self.emit(format!(
                    "  {} = getelementptr inbounds {}, {}* {}, i32 0, i32 {}",
                    gep, array_ty, array_ty, base_ptr, idx_val
                ));
                (gep, elem_ty)
            }
            ExpressionKind::FieldAccess { base, field } => {
                let (base_ptr, base_ty) = self.resolve_lvalue(base);
                let struct_name = base_ty.trim_start_matches("%struct.").to_string();
                let (idx, fty) = self.reg.struct_field_info(&struct_name, &field.name);
                let gep = self.tmp();
                self.emit(format!(
                    "  {} = getelementptr inbounds {}, {}* {}, i32 0, i32 {}",
                    gep, base_ty, base_ty, base_ptr, idx
                ));
                (gep, fty)
            }
            _ => ("0".to_string(), "i32".to_string()),
        }
    }

    fn emit_pipe(&mut self, left: &Expression, right: &Expression) -> String {
        let ExpressionKind::Call { func, args } = &right.node else {
            self.emit_expr(left);
            self.emit_expr(right);
            return "0".to_string();
        };
        let ExpressionKind::Identifier(id) = &func.node else {
            self.emit_expr(left);
            self.emit_expr(right);
            return "0".to_string();
        };

        let lhs = self.emit_expr(left);
        let lhs_ty = self.expr_llvm_type(left);
        let (ret_ty, param_types) = self
            .reg
            .func_sigs
            .get(&id.name)
            .cloned()
            .unwrap_or_else(|| ("i32".to_string(), vec![]));

        let no_task = is_no_task_intrinsic(&id.name) || self.reg.extern_fns.contains(&id.name);
        let mut arg_pairs = Vec::new();
        if !no_task {
            let tv = self.emit_task_load();
            arg_pairs.push(format!("i8* {}", tv));
        }

        let first_user_ty = if no_task {
            param_types.get(0)
        } else {
            param_types.get(1)
        }
        .cloned()
        .unwrap_or(lhs_ty);
        arg_pairs.push(format!("{} {}", first_user_ty, lhs));

        let offset = if no_task { 1 } else { 2 };
        for (i, a) in args.iter().enumerate() {
            let v = self.emit_expr(a);
            let actual_ty = self.expr_llvm_type(a);
            let t = param_types
                .get(i + offset)
                .cloned()
                .unwrap_or_else(|| "i32".to_string());
            let v = self.emit_widen(&v, &actual_ty, &t);
            arg_pairs.push(format!("{} {}", t, v));
        }
        let tmp = self.tmp();
        self.emit(format!(
            "  {} = call {} @{}({})",
            tmp,
            ret_ty,
            id.name,
            arg_pairs.join(", ")
        ));
        tmp
    }

    // ── Index access ──────────────────────────────────────────────────────────

    fn emit_index(&mut self, expr: &Expression, base: &Expression, index: &Expression) -> String {
        let base_val = self.emit_borrowed_before(base, std::slice::from_ref(index));
        let base_ty = self.expr_llvm_type(base);
        let idx_val = self.emit_as(index, "i32");

        let Some((opt_ty, elem_ty)) = self.option_type_for_index(expr) else {
            return "0".to_string();
        };

        if base_ty == "%struct.TyArray*" {
            let idx64 = self.tmp();
            self.emit(format!("  {} = sext i32 {} to i64", idx64, idx_val));
            let raw_ptr = self.tmp();
            self.emit(format!(
                "  {} = call i8* @array.get_ptr(%struct.TyArray* {}, i64 {})",
                raw_ptr, base_val, idx64
            ));
            return self.emit_some_none_from_i8_ptr(&opt_ty, &elem_ty, &raw_ptr);
        }

        // Fixed array
        let (base_ptr, array_ty) = match &base.node {
            ExpressionKind::Identifier(id) => (
                self.locals
                    .get(&id.name)
                    .cloned()
                    .unwrap_or(id.name.clone()),
                self.locals_type
                    .get(&id.name)
                    .cloned()
                    .unwrap_or_else(|| "[0 x i32]".to_string()),
            ),
            _ => (base_val, base_ty),
        };
        if !array_ty.starts_with('[') {
            return "0".to_string();
        }

        let len = self.reg.fixed_array_len(&array_ty).unwrap_or(0);
        let in_bounds = self.tmp();
        self.emit(format!(
            "  {} = icmp ult i32 {}, {}",
            in_bounds, idx_val, len
        ));
        let some_lbl = self.label("idx_some");
        let none_lbl = self.label("idx_none");
        let merge_lbl = self.label("idx_merge");
        self.emit(format!(
            "  br i1 {}, label %{}, label %{}",
            in_bounds, some_lbl, none_lbl
        ));

        self.emit(format!("{}:", some_lbl));
        let gep = self.tmp();
        self.emit(format!(
            "  {} = getelementptr inbounds {}, {}* {}, i32 0, i32 {}",
            gep, array_ty, array_ty, base_ptr, idx_val
        ));
        let loaded = self.tmp();
        self.emit(format!(
            "  {} = load {}, {}* {}",
            loaded, elem_ty, elem_ty, gep
        ));
        let some_val = self.emit_enum_value(&opt_ty, "Some", Some((&elem_ty, &loaded)));
        self.emit(format!("  br label %{}", merge_lbl));

        self.emit(format!("{}:", none_lbl));
        let none_val = self.emit_enum_value(&opt_ty, "None", None);
        self.emit(format!("  br label %{}", merge_lbl));

        self.emit(format!("{}:", merge_lbl));
        let phi = self.tmp();
        self.emit(format!(
            "  {} = phi {} [ {}, %{} ], [ {}, %{} ]",
            phi, opt_ty, some_val, some_lbl, none_val, none_lbl
        ));
        phi
    }

    pub fn is_array_element(&mut self, expr: &Expression) -> bool {
        matches!(&expr.node, ExpressionKind::IndexAccess { base, .. } if self.expr_llvm_type(base) == "%struct.TyArray*")
    }

    /// The array, the index and the type of the element of `array[index]`.
    pub fn emit_index_parts(&mut self, expr: &Expression) -> Option<(String, String, String)> {
        let ExpressionKind::IndexAccess { base, index } = &expr.node else { return None };
        if !self.is_array_element(expr) {
            return None;
        }
        let (_, elem_ty) = self.option_type_for_index(expr)?;
        let array = self.emit_borrowed_before(base, std::slice::from_ref(index));
        let (index, wide) = (self.emit_as(index, "i32"), self.tmp());
        self.emit(format!("  {wide} = sext i32 {index} to i64"));
        Some((array, wide, elem_ty))
    }

    /// `base[index]` without an Option: the program ends if there is no such element.
    fn emit_element(&mut self, call: &Expression, base: &Expression, index: &Expression) -> String {
        let array = self.emit_borrowed(base);
        let index = self.emit_as(index, "i64");
        let ty = self.expr_llvm_type(call);
        let (raw, typed, value) = (self.tmp(), self.tmp(), self.tmp());
        self.emit(format!("  {raw} = call i8* @array.at(%struct.TyArray* {array}, i64 {index})"));
        self.emit(format!("  {typed} = bitcast i8* {raw} to {ty}*"));
        self.emit(format!("  {value} = load {ty}, {ty}* {typed}"));
        value
    }

    /// Adds `value` to a Buf as `"{value}"` shows it.
    fn emit_push_text(&mut self, buf: &Expression, value: &Expression) -> String {
        let buf = self.emit_borrowed(buf);
        let val = self.emit_borrowed(value);
        let ty = self.expr_llvm_type(value);
        let (func, arg) = match ty.as_str() {
            "%struct.Str*" => ("ty_buf_push_str", format!("{ty} {val}")),
            "i1" => {
                let wide = self.tmp();
                self.emit(format!("  {wide} = zext i1 {val} to i32"));
                ("ty_buf_push_bool", format!("i32 {wide}"))
            }
            "double" => ("ty_buf_push_float", format!("double {val}, i32 1")),
            "half" | "float" => {
                let wide = self.tmp();
                self.emit(format!("  {wide} = fpext {ty} {val} to double"));
                ("ty_buf_push_float", format!("double {wide}, i32 0"))
            }
            "i64" => ("ty_buf_push_int", format!("i64 {val}")),
            _ => {
                let byte = matches!(self.inferred_expr_type(value), Some(InferType::Con(name)) if name == "Byte");
                let wide = self.tmp();
                self.emit(format!("  {wide} = {} {ty} {val} to i64", if byte { "zext" } else { "sext" }));
                ("ty_buf_push_int", format!("i64 {wide}"))
            }
        };
        let task = self.emit_task_load();
        self.emit(format!("  call void @{func}(i8* {task}, %struct.Buf* {buf}, {arg})"));
        "0".to_string()
    }

    // ── Call emission ─────────────────────────────────────────────────────────

    fn emit_call(
        &mut self,
        call_expr: &Expression,
        func: &Expression,
        args: &[Expression],
    ) -> String {
        if let ExpressionKind::FieldAccess { base, field } = &func.node {
            return self.emit_method_call(call_expr, base, field, args);
        }
        if let ExpressionKind::Identifier(id) = &func.node {
            return self.emit_free_call(call_expr, id, args);
        }
        "0".to_string()
    }

    fn emit_method_call(
        &mut self,
        call_expr: &Expression,
        base: &Expression,
        field: &Identifier,
        args: &[Expression],
    ) -> String {
        let base_val = self.emit_borrowed_before(base, args);
        let base_ty = self.expr_llvm_type(base);

        if base_ty == CHAN_TY {
            match field.name.as_str() {
                "send" => {
                    let status = self.emit_chan_call("ty_chan_send", base, &base_val, args);
                    let taken = self.tmp();
                    self.emit(format!("  {} = icmp eq i32 {}, 1", taken, status));
                    return taken;
                }
                "close" => {
                    self.emit(format!("  call void @ty_chan_close({} {})", CHAN_TY, base_val));
                    return "0".to_string();
                }
                "try_send" => return self.emit_chan_try_send(base, &base_val, args),
                "recv" => return self.emit_chan_recv("ty_chan_recv", base, &base_val),
                "try_recv" => return self.emit_chan_recv("ty_chan_try_recv", base, &base_val),
                _ => {}
            }
        }

        if base_ty == "%struct.Str*" {
            match field.name.as_str() {
                "length" => return self.emit_str_length(&base_val),
                "at" => return self.emit_str_at(&base_val, args),
                _ => {}
            }
        }

        if base_ty == "%struct.TyArray*" {
            match (field.name.as_str(), args) {
                ("len", []) => return self.emit_array_len(&base_val),
                _ => {}
            }
        }

        if let Some(method_sym) = self.method_symbol(base, &base_ty, &field.name) {
            return self.emit_user_method_call(call_expr, &method_sym, &base_val, &base_ty, args);
        }

        "0".to_string()
    }

    fn emit_str_length(&mut self, str_val: &str) -> String {
        let len_field = self.tmp();
        self.emit(format!(
            "  {} = getelementptr inbounds %struct.Str, %struct.Str* {}, i32 0, i32 1",
            len_field, str_val
        ));
        let result = self.tmp();
        self.emit(format!("  {} = load i32, i32* {}", result, len_field));
        self.emit_widen(&result, "i32", "i64")
    }

    fn emit_str_at(&mut self, str_val: &str, args: &[Expression]) -> String {
        let idx_val = args
            .first()
            .map(|a| self.emit_as(a, "i64"))
            .unwrap_or_else(|| "0".to_string());

        // Out of range reads 0, like Buf.at. Unsigned, so negatives fail too.
        let len = self.emit_str_length(str_val);
        let in_range = self.tmp();
        self.emit(format!("  {} = icmp ult i64 {}, {}", in_range, idx_val, len));
        let ptr_field = self.tmp();
        self.emit(format!(
            "  {} = getelementptr inbounds %struct.Str, %struct.Str* {}, i32 0, i32 0",
            ptr_field, str_val
        ));
        let ptr = self.tmp();
        self.emit(format!("  {} = load i8*, i8** {}", ptr, ptr_field));
        let byte_ptr = self.tmp();
        self.emit(format!(
            "  {} = getelementptr i8, i8* {}, i64 {}",
            byte_ptr, ptr, idx_val
        ));
        // Branch-free: out of range, load from the Str header and discard it.
        let header = self.tmp();
        self.emit(format!("  {} = bitcast %struct.Str* {} to i8*", header, str_val));
        let safe_ptr = self.tmp();
        self.emit(format!(
            "  {} = select i1 {}, i8* {}, i8* {}",
            safe_ptr, in_range, byte_ptr, header
        ));
        let byte = self.tmp();
        self.emit(format!("  {} = load i8, i8* {}", byte, safe_ptr));
        let result = self.tmp();
        self.emit(format!(
            "  {} = select i1 {}, i8 {}, i8 0",
            result, in_range, byte
        ));
        result
    }

    fn chan_elem_llvm_type(&mut self, chan: &Expression) -> String {
        let elem = self
            .actual_inferred_type(chan)
            .and_then(|ty| Self::chan_elem_infer_type(&ty).cloned());
        elem.map_or("i32".to_string(), |elem| held(self.reg.lower_infer_type(&elem)))
    }

    /// Calls `send` or `try_send`, or its `_copy` form when the element points
    /// into task memory. Returns the status, if there is one.
    fn emit_chan_call(
        &mut self,
        send: &str,
        chan: &Expression,
        chan_val: &str,
        args: &[Expression],
    ) -> String {
        let val_ty = self.chan_elem_llvm_type(chan);
        let val = self.emit_as(&args[0], &val_ty);
        let slot = self.tmp();
        self.emit_alloca(&slot, &val_ty);
        self.emit(format!("  store {} {}, {}* {}", val_ty, val, val_ty, slot));
        let raw = self.tmp();
        self.emit(format!("  {} = bitcast {}* {} to i8*", raw, val_ty, slot));
        let task = self.emit_task_load();
        let args = format!("i8* {}, {} {}, i8* {}", task, CHAN_TY, chan_val, raw);
        let call = match self.copy_fn(&val_ty) {
            Some(copy) => format!("call i32 @{}_copy({}, {})", send, args, copy_arg(Some(&copy))),
            None => format!("call i32 @{}({})", send, args),
        };
        let status = self.tmp();
        self.emit(format!("  {} = {}", status, call));
        status
    }

    /// `Some` if the channel took the value, `None` if it is full or closed.
    fn emit_chan_try_send(&mut self, chan: &Expression, chan_val: &str, args: &[Expression]) -> String {
        let status = self.emit_chan_call("ty_chan_try_send", chan, chan_val, args);
        let option = InferType::App(
            self.enum_name_for_variant("Some"),
            vec![InferType::Con("Unit".to_string())],
        );
        let opt_ty = self.reg.lower_infer_type(&option);
        let some_val = self.emit_enum_value(&opt_ty, "Some", None);
        let none_val = self.emit_enum_value(&opt_ty, "None", None);
        let sent = self.tmp();
        self.emit(format!("  {} = icmp eq i32 {}, 1", sent, status));
        let answer = self.tmp();
        self.emit(format!(
            "  {} = select i1 {}, {} {}, {} {}",
            answer, sent, opt_ty, some_val, opt_ty, none_val
        ));
        answer
    }

    fn emit_chan_new(&mut self, elem_ty: &str, args: &[Expression]) -> String {
        // Buffered unless it says otherwise, so that a producer can finish before anyone receives.
        let cap = args.first().map_or("4096".to_string(), |cap| self.emit_as(cap, "i64"));
        let slot_size = self.chan_slot_size(elem_ty);
        let task = self.emit_task_load();
        let tmp = self.tmp();
        self.emit(format!(
            "  {} = call {} @ty_chan_new_in(i8* {}, i64 {}, i64 {})",
            tmp, CHAN_TY, task, slot_size, cap
        ));
        tmp
    }

    /// Calls `recv`, or its `_copy` form when the element must be copied out.
    fn emit_chan_recv_call(
        &mut self,
        recv: &str,
        elem_ty: &str,
        status: &str,
        task: &str,
        chan: &str,
        out: &str,
    ) {
        let args = format!("i8* {}, {} {}, i8* {}", task, CHAN_TY, chan, out);
        let call = match self.copy_fn(elem_ty) {
            Some(copy) => format!(
                "  {} = call i32 @{}_copy({}, {})",
                status,
                recv,
                args,
                copy_arg(Some(&copy))
            ),
            None => format!("  {} = call i32 @{}({})", status, recv, args),
        };
        self.emit(call);
    }

    /// The types of what `recv` returns: Option<T>, and T itself.
    fn chan_option_type(&mut self, chan: &Expression) -> (String, String) {
        let elem = self
            .actual_inferred_type(chan)
            .and_then(|ty| Self::chan_elem_infer_type(&ty).cloned())
            .unwrap_or_else(|| InferType::Con("Int32".to_string()));
        let elem_ty = held(self.reg.lower_infer_type(&elem));
        let option = InferType::App(self.enum_name_for_variant("Some"), vec![elem]);
        (self.reg.lower_infer_type(&option), elem_ty)
    }

    /// What `select` matches on: a tuple of the number of the channel, and for each channel
    /// what `recv` returns, which is only looked at for that one.
    fn emit_select(&mut self, call: &Expression, wait: &Expression, chans: &[Expression]) -> String {
        let tuple = self.expr_llvm_type(call);
        let count = chans.len();
        let wait = self.emit_expr(wait);
        let list = self.tmp();
        self.emit_alloca(&list, &format!("[{count} x {CHAN_TY}]"));
        let mut all = vec![];
        for (i, chan) in chans.iter().enumerate() {
            let value = self.emit_expr(chan);
            let at = self.tmp();
            self.emit(format!("  {at} = getelementptr [{count} x {CHAN_TY}], [{count} x {CHAN_TY}]* {list}, i32 0, i32 {i}"));
            self.emit(format!("  store {CHAN_TY} {value}, {CHAN_TY}* {at}"));
            let (opt_ty, elem_ty) = self.chan_option_type(chan);
            let slot = self.tmp();
            self.emit_alloca(&slot, &elem_ty);
            all.push((value, opt_ty, elem_ty, slot));
        }
        let result = self.tmp();
        self.emit_alloca(&result, &tuple);
        let (again, done) = (self.label("select"), self.label("select_done"));
        self.emit(format!("  br label %{again}"));
        self.emit(format!("{again}:"));
        let (first, wait32, chosen, task) = (self.tmp(), self.tmp(), self.tmp(), self.emit_task_load());
        self.emit(format!("  {first} = getelementptr [{count} x {CHAN_TY}], [{count} x {CHAN_TY}]* {list}, i32 0, i32 0"));
        self.emit(format!("  {wait32} = zext i1 {wait} to i32"));
        self.emit(format!("  {chosen} = call i32 @ty_chan_select(i8* {task}, {CHAN_TY}* {first}, i32 {count}, i32 {wait32})"));
        let mut value = "undef".to_string();
        let set = |s: &mut Self, value: &str, ty: &str, part: &str, at: usize| {
            let next = s.tmp();
            s.emit(format!("  {next} = insertvalue {tuple} {value}, {ty} {part}, {at}"));
            next
        };
        value = set(self, &value, "i32", &chosen, 0);
        for (i, (_, opt_ty, ..)) in all.iter().enumerate() {
            let none = self.emit_enum_value(opt_ty, "None", None);
            value = set(self, &value, opt_ty, &none, i + 1);
        }
        for (i, (chan, opt_ty, elem_ty, slot)) in all.iter().enumerate() {
            let (this, other, some, closed) =
                (self.label("select_this"), self.label("select_other"), self.label("select_some"), self.label("select_closed"));
            let is_this = self.tmp();
            self.emit(format!("  {is_this} = icmp eq i32 {chosen}, {i}"));
            self.emit(format!("  br i1 {is_this}, label %{this}, label %{other}"));
            self.emit(format!("{this}:"));
            let (raw, status) = (self.tmp(), self.tmp());
            self.emit(format!("  {raw} = bitcast {elem_ty}* {slot} to i8*"));
            self.emit_chan_recv_call("ty_chan_try_recv", elem_ty, &status, &task, chan, &raw);
            // Nothing there: another task was faster.
            self.emit(format!("  switch i32 {status}, label %{again} [ i32 1, label %{some} i32 -1, label %{closed} ]"));
            self.emit(format!("{some}:"));
            let held = self.tmp();
            self.emit(format!("  {held} = load {elem_ty}, {elem_ty}* {slot}"));
            let got = self.emit_enum_value(opt_ty, "Some", Some((elem_ty, &held)));
            let full = set(self, &value, opt_ty, &got, i + 1);
            self.emit(format!("  store {tuple} {full}, {tuple}* {result}"));
            self.emit(format!("  br label %{done}"));
            self.emit(format!("{closed}:"));
            self.emit(format!("  store {tuple} {value}, {tuple}* {result}"));
            self.emit(format!("  br label %{done}"));
            self.emit(format!("{other}:"));
        }
        self.emit(format!("  store {tuple} {value}, {tuple}* {result}"));
        self.emit(format!("  br label %{done}"));
        self.emit(format!("{done}:"));
        let out = self.tmp();
        self.emit(format!("  {out} = load {tuple}, {tuple}* {result}"));
        out
    }

    /// `recv` waits for a value, `try_recv` does not. Both give `None` once the
    /// channel is closed and drained.
    fn emit_chan_recv(&mut self, recv: &str, chan: &Expression, chan_val: &str) -> String {
        let (opt_ty, elem_ty) = self.chan_option_type(chan);
        // The runtime writes a bare element and returns 1 if it got one.
        let out_slot = self.tmp();
        self.emit_alloca(&out_slot, &elem_ty);
        let out_raw = self.tmp();
        self.emit(format!(
            "  {} = bitcast {}* {} to i8*",
            out_raw, elem_ty, out_slot
        ));
        let tv = self.emit_task_load();
        let status = self.tmp();
        self.emit_chan_recv_call(recv, &elem_ty, &status, &tv, chan_val, &out_raw);
        let some_lbl = self.label("recv_some");
        let none_lbl = self.label("recv_none");
        let merge_lbl = self.label("recv_merge");
        let got_value = self.tmp();
        self.emit(format!("  {} = icmp eq i32 {}, 1", got_value, status));
        self.emit(format!(
            "  br i1 {}, label %{}, label %{}",
            got_value, some_lbl, none_lbl
        ));

        self.emit(format!("{}:", some_lbl));
        let loaded = self.tmp();
        self.emit(format!(
            "  {} = load {}, {}* {}",
            loaded, elem_ty, elem_ty, out_slot
        ));
        let some_val = self.emit_enum_value(&opt_ty, "Some", Some((&elem_ty, &loaded)));
        self.emit(format!("  br label %{}", merge_lbl));

        self.emit(format!("{}:", none_lbl));
        let none_val = self.emit_enum_value(&opt_ty, "None", None);
        self.emit(format!("  br label %{}", merge_lbl));

        self.emit(format!("{}:", merge_lbl));
        let phi = self.tmp();
        self.emit(format!(
            "  {} = phi {} [ {}, %{} ], [ {}, %{} ]",
            phi, opt_ty, some_val, some_lbl, none_val, none_lbl
        ));
        phi
    }

    /// Stores the elements of an array literal at `data`.
    fn emit_literal_elems(&mut self, elems: &[Expression], elem_ty: &str, data: &str) {
        for (i, elem) in elems.iter().enumerate() {
            let val = self.emit_as(elem, elem_ty);
            let gep = self.tmp();
            self.emit(format!(
                "  {} = getelementptr inbounds {}, {}* {}, i64 {}",
                gep, elem_ty, elem_ty, data, i
            ));
            self.emit(format!("  store {} {}, {}* {}", elem_ty, val, elem_ty, gep));
        }
    }

    /// The same through helper functions of about LITERAL_CHUNK values each. They
    /// get the address of every local the elements use.
    fn emit_literal_chunks(&mut self, elems: &[Expression], elem_ty: &str, data: &str) {
        let used: Vec<(String, String, String)> = free_names_in(elems)
            .into_iter()
            .filter_map(|name| {
                let slot = self.locals.get(&name)?.clone();
                let ty = self.locals_type.get(&name).cloned().unwrap_or("i32".into());
                Some((name, slot, ty))
            })
            .collect();
        let mut params = vec![
            ("task".to_string(), "i8*".to_string()),
            ("data".to_string(), format!("{}*", elem_ty)),
        ];
        params.extend(used.iter().enumerate().map(|(i, (_, _, ty))| (format!("v{}", i), format!("{}*", ty))));

        let mut start = 0;
        while start < elems.len() {
            let mut end = start;
            let mut size = 0;
            while end < elems.len() && size < LITERAL_CHUNK {
                size += literal_size(&elems[end]);
                end += 1;
            }

            let name = format!("__ty_{}", self.label("literal"));
            let task = self.emit_task_load();
            let first = self.tmp();
            self.emit(format!(
                "  {} = getelementptr inbounds {}, {}* {}, i64 {}",
                first, elem_ty, elem_ty, data, start
            ));
            let mut args = format!("i8* {}, {}* {}", task, elem_ty, first);
            for (_, slot, ty) in &used {
                args.push_str(&format!(", {}* {}", ty, slot));
            }
            self.emit(format!("  call void @{}({})", name, args));

            let ctx = self.save_context();
            self.current_fn_ret_ty = "void".to_string();
            self.current_fn_name = Some(name.clone());
            self.mutable_vars = ctx.mutable_vars.clone();
            self.emit("entry:".to_string());
            for (i, (local, _, ty)) in used.iter().enumerate() {
                self.locals.insert(local.clone(), format!("%v{}", i));
                self.locals_type.insert(local.clone(), ty.clone());
            }
            self.emit_literal_elems(&elems[start..end], elem_ty, "%data");
            self.emit("  ret void".to_string());
            let body = self.finish_function_ir();
            self.restore_context(ctx);
            self.conc_functions.push(IrFunction {
                name,
                body,
                ret_type: "void".to_string(),
                params: params.clone(),
                annotations: vec![],
            });
            start = end;
        }
    }

    /// `val` as an element of the array, and its type.
    fn emit_array_elem(&mut self, array: &Expression, val: &Expression) -> (String, String) {
        let val_reg = self.emit_expr(val);
        let val_ty = self.expr_llvm_type(val);
        let elem_ty = self
            .array_elem_llvm_type(array)
            .unwrap_or_else(|| val_ty.clone());
        (self.emit_widen(&val_reg, &val_ty, &elem_ty), elem_ty)
    }

    fn emit_array_store(&mut self, raw: &str, (elem, ty): (String, String)) {
        let slot = self.tmp();
        self.emit(format!("  {slot} = bitcast i8* {raw} to {ty}*"));
        self.emit(format!("  store {ty} {elem}, {ty}* {slot}"));
    }

    /// Arrays are values: `xs + ys`, `xs + z` and `xs[i] = y`. A variable is
    /// changed in place unless its array is shared, when it gets a copy first.
    /// None if this is not an array operation.
    fn emit_array_op(
        &mut self,
        op: &Operator,
        left: &Expression,
        right: &Expression,
    ) -> Option<String> {
        const ARRAY: &str = "%struct.TyArray*";
        match (op, &left.node) {
            (Operator::Assign, ExpressionKind::IndexAccess { base, index }) => {
                if self.expr_llvm_type(base) != ARRAY {
                    return None;
                }
                let idx = self.emit_expr(index);
                let idx_ty = self.expr_llvm_type(index);
                let idx = self.emit_widen(&idx, &idx_ty, "i64");
                let elem = self.emit_array_elem(base, right);
                let (var, _) = self.resolve_lvalue(base);
                let (tv, raw) = (self.emit_task_load(), self.tmp());
                self.emit(format!("  {raw} = call i8* @array.slot(i8* {tv}, %struct.TyArray** {var}, i64 {idx})"));
                self.emit_array_store(&raw, elem);
                Some("0".to_string())
            }
            // `xs = xs + z` can reuse the memory of `xs`.
            (Operator::Assign, _) if self.is_place(left) => match &right.node {
                ExpressionKind::BinaryOp { op: Operator::Add, left: source, right: val }
                    if same_place(left, source)
                        && self.expr_llvm_type(left) == ARRAY
                        && !may_assign(val) =>
                {
                    // The added value first: it may read the array it is added to.
                    let added = self.emit_array_addend(source, val);
                    let (var, _) = self.resolve_lvalue(left);
                    if let Added::Array(_) = added {
                        let current = self.emit_borrowed(left);
                        let arr = self.emit_array_call("ty_array_own", &current);
                        self.emit(format!("  store {ARRAY} {arr}, {ARRAY}* {var}"));
                    }
                    Some(self.emit_array_grow(&var, added))
                }
                _ => None,
            },
            (Operator::Add, _) if self.expr_llvm_type(left) == ARRAY => {
                let source = self.emit_borrowed_before(left, std::slice::from_ref(right));
                let added = self.emit_array_addend(left, right);
                let copy = self.emit_array_copy(&source);
                Some(self.emit_array_grow(&copy, added))
            }
            (Operator::Spread, _) => {
                let source = self.emit_borrowed_before(left, std::slice::from_ref(right));
                let other = self.emit_borrowed(right);
                let copy = self.emit_array_copy(&source);
                Some(self.emit_array_grow(&copy, Added::Array(other)))
            }
            _ => None,
        }
    }

    /// Marks the arrays in a value that is about to get a second name. Those in other
    /// arrays and in enums cannot be changed there: see emit_part.
    pub fn share_arrays(&mut self, val: String, ty: &str) -> String {
        if ty == "%struct.TyArray*" {
            self.emit(format!(
                "  call void @array.share(%struct.TyArray* {})",
                val
            ));
            return val;
        }
        let fields = ty.strip_prefix("%struct.").and_then(|name| self.reg.struct_fields.get(name)).cloned();
        for (i, (_, field_ty)) in fields.unwrap_or_default().iter().enumerate() {
            if self.holds_array(field_ty) {
                let field = self.tmp();
                self.emit(format!("  {field} = extractvalue {ty} {val}, {i}"));
                self.share_arrays(field, field_ty);
            }
        }
        val
    }

    pub fn holds_array(&self, ty: &str) -> bool {
        let fields = ty.strip_prefix("%struct.").and_then(|name| self.reg.struct_fields.get(name));
        ty == "%struct.TyArray*" || fields.is_some_and(|fields| fields.iter().any(|(_, ty)| self.holds_array(ty)))
    }

    /// Whether `expr` is a variable, or a field in one: a place in this function's memory.
    fn is_place(&mut self, expr: &Expression) -> bool {
        match &expr.node {
            ExpressionKind::Identifier(id) => self.locals.contains_key(&id.name),
            ExpressionKind::FieldAccess { base, .. } => {
                self.is_place(base) && {
                    let ty = self.expr_llvm_type(base);
                    ty.strip_prefix("%struct.").is_some_and(|name| self.reg.struct_fields.contains_key(name))
                }
            }
            _ => false,
        }
    }

    /// Only the value that is asked for: clang really loads all that we write.
    fn load_place(&mut self, expr: &Expression) -> (String, String) {
        let (slot, ty) = self.resolve_lvalue(expr);
        let tmp = self.tmp();
        self.emit(format!("  {} = load {}, {}* {}", tmp, ty, ty, slot));
        (tmp, ty)
    }

    /// Like emit_expr, for a use that does not keep the value.
    pub fn emit_borrowed(&mut self, expr: &Expression) -> String {
        if self.is_place(expr) {
            return self.load_place(expr).0;
        }
        self.emit_expr(expr)
    }

    /// Borrows `expr`, unless evaluating `later` could change it first.
    pub fn emit_borrowed_before(&mut self, expr: &Expression, later: &[Expression]) -> String {
        if later.iter().any(may_assign) {
            self.emit_expr(expr)
        } else {
            self.emit_borrowed(expr)
        }
    }

    /// A variable with a copy of the array.
    fn emit_array_copy(&mut self, source: &str) -> String {
        let arr = self.emit_array_call("ty_array_copy", source);
        let var = self.tmp();
        self.emit_alloca(&var, "%struct.TyArray*");
        self.emit(format!("  store %struct.TyArray* {arr}, %struct.TyArray** {var}"));
        var
    }

    fn emit_array_call(&mut self, func: &str, arr: &str) -> String {
        let tv = self.emit_task_load();
        let out = self.tmp();
        self.emit(format!(
            "  {} = call %struct.TyArray* @{}(i8* {}, %struct.TyArray* {})",
            out, func, tv, arr
        ));
        out
    }

    /// The right side of `array + val`.
    fn emit_array_addend(&mut self, array: &Expression, val: &Expression) -> Added {
        let depth = |ty: Option<&InferType>| ty.map_or(0, InferType::array_depth);
        let val_depth = depth(self.inferred_expr_type(val));
        if val_depth > 0 && val_depth >= depth(self.inferred_expr_type(array)) {
            Added::Array(self.emit_borrowed(val))
        } else {
            Added::Element(self.emit_array_elem(array, val))
        }
    }

    /// Adds to the array in `var`, and returns the array.
    fn emit_array_grow(&mut self, var: &str, added: Added) -> String {
        let (tv, arr) = (self.emit_task_load(), self.tmp());
        let load = format!("  {arr} = load %struct.TyArray*, %struct.TyArray** {var}");
        match added {
            Added::Array(other) => {
                self.emit(load);
                self.emit(format!("  call void @ty_array_extend(i8* {tv}, %struct.TyArray* {arr}, %struct.TyArray* {other})"));
            }
            Added::Element(elem) => {
                let raw = self.tmp();
                self.emit(format!("  {raw} = call i8* @array.push(i8* {tv}, %struct.TyArray** {var})"));
                self.emit_array_store(&raw, elem);
                self.emit(load);
            }
        }
        arr
    }

    fn emit_array_len(&mut self, base_val: &str) -> String {
        let len_ptr = self.tmp();
        self.emit(format!(
            "  {} = getelementptr inbounds %struct.TyArray, %struct.TyArray* {}, i32 0, i32 1",
            len_ptr, base_val
        ));
        let len = self.tmp();
        self.emit(format!("  {} = load i64, i64* {}", len, len_ptr));
        let len32 = self.tmp();
        self.emit(format!("  {} = trunc i64 {} to i32", len32, len));
        len32
    }

    /// For a call that is worth the room to be written out: see effects.rs.
    fn loop_mark(&self) -> &'static str {
        if self.loop_labels.is_empty() { "" } else { LOOP }
    }

    fn emit_user_method_call(
        &mut self,
        call_expr: &Expression,
        method_sym: &str,
        base_val: &str,
        base_ty: &str,
        args: &[Expression],
    ) -> String {
        let runtime_name = link_symbol_name(method_sym);
        let (ret_ty, param_types) = self
            .reg
            .func_sigs
            .get(method_sym)
            .cloned()
            .unwrap_or_else(|| ("".to_string(), vec![]));
        let is_extern = self.reg.extern_fns.contains(method_sym);
        let self_ty = if is_extern {
            param_types.get(0)
        } else {
            param_types.get(1)
        }
        .cloned()
        .unwrap_or_else(|| base_ty.to_string());
        let mut arg_pairs = if is_extern {
            vec![format!("{} {}", self_ty, base_val)]
        } else {
            let tv = self.emit_task_load();
            vec![format!("i8* {}", tv), format!("{} {}", self_ty, base_val)]
        };
        let param_offset = if is_extern { 1 } else { 2 };
        for (i, a) in args.iter().enumerate() {
            let v = self.emit_borrowed_before(a, &args[i + 1..]);
            let actual_ty = self.expr_llvm_type(a);
            let t = param_types
                .get(i + param_offset)
                .cloned()
                .unwrap_or_else(|| actual_ty.clone());
            let v = self.emit_widen(&v, &actual_ty, &t);
            arg_pairs.push(format!("{} {}", t, v));
        }
        let tmp = self.tmp();
        if ret_ty == "void" {
            let has_out_param = param_types.len() > arg_pairs.len();
            let last_param = param_types.last().cloned().unwrap_or_default();
            if has_out_param {
                if let Some(desired_ty) = last_param
                    .strip_suffix('*')
                    .filter(|t| t.starts_with("%struct."))
                    .map(|t| t.to_string())
                {
                    let out_slot = self.tmp();
                    self.emit_alloca(&out_slot, &desired_ty);
                    arg_pairs.push(format!("{}* {}", desired_ty, out_slot));
                    self.emit(format!(
                        "  call void @{}({})",
                        runtime_name,
                        arg_pairs.join(", ")
                    ));
                    let loaded = self.tmp();
                    self.emit(format!(
                        "  {} = load {}, {}* {}",
                        loaded, desired_ty, desired_ty, out_slot
                    ));
                    return loaded;
                }
            }
            self.emit(format!(
                "  call void @{}({}){}",
                runtime_name,
                arg_pairs.join(", "),
                self.loop_mark()
            ));
            return "0".to_string();
        }
        let effective_ret = if ret_ty.is_empty() {
            self.inferred_expr_type(call_expr)
                .cloned()
                .map(|t| self.reg.lower_infer_type(&t))
                .filter(|t| !t.is_empty() && t != "void")
                .unwrap_or_else(|| "i32".to_string())
        } else {
            ret_ty.clone()
        };
        self.emit(format!(
            "  {} = call {} @{}({}){}",
            tmp,
            effective_ret,
            runtime_name,
            arg_pairs.join(", "),
            self.loop_mark()
        ));
        tmp
    }

    fn emit_free_call(
        &mut self,
        call_expr: &Expression,
        id: &Identifier,
        args: &[Expression],
    ) -> String {
        let is_variant = self
            .reg
            .enum_defs
            .values()
            .any(|def| def.variants.iter().any(|v| v.name == id.name));
        if matches!(id.name.as_str(), "Ok" | "Err" | "Some" | "None") || is_variant {
            return self.emit_adt_constructor(&id.name, call_expr, args);
        }
        match (id.name.as_str(), args) {
            ("__ty_buf_push", [buf, value]) => return self.emit_push_text(buf, value),
            ("__ty_select", [wait, chans @ ..]) => return self.emit_select(call_expr, wait, chans),
            ("__ty_element", [base, index]) => return self.emit_element(call_expr, base, index),
            _ => {}
        }
        if id.name == "chan" {
            let mut elem_llvm_ty = "i8".to_string();
            if let Some(infer) = self.inferred_expr_type(call_expr).cloned() {
                let inner = match infer {
                    InferType::App(n, mut a) if n == "Ref" && a.len() == 1 => a.remove(0),
                    other => other,
                };
                if let InferType::App(n, a) = inner {
                    if n == "Chan" && a.len() == 1 {
                        elem_llvm_ty = held(self.reg.lower_infer_type(&a[0]));
                    }
                }
            }
            return self.emit_chan_new(&elem_llvm_ty, args);
        }

        let runtime_name =
            runtime_intrinsic_name(&id.name).unwrap_or_else(|| link_symbol_name(&id.name));
        let out_result = self.reg.out_result_funcs.contains(&id.name);
        let (ret_ty, param_types) = [&id.name, &runtime_name]
            .iter()
            .find_map(|name| self.reg.func_sigs.get(*name).cloned())
            .unwrap_or_else(|| ("i32".to_string(), vec![]));

        let tail = if self.current_fn_name.as_deref() == Some(id.name.as_str()) {
            "tail "
        } else {
            ""
        };
        let no_task = is_no_task_intrinsic(&runtime_name)
            || self.reg.extern_fns.contains(&id.name)
            || self.reg.extern_fns.contains(&runtime_name);
        let mut arg_pairs = Vec::new();
        if !no_task {
            let tv = self.emit_task_load();
            arg_pairs.push(format!("i8* {}", tv));
        }
        let param_offset = if no_task { 0 } else { 1 };
        for (i, arg) in args.iter().enumerate() {
            // A function cannot change its parameters, so it only borrows them.
            let v = self.emit_borrowed_before(arg, &args[i + 1..]);
            let actual_ty = self.expr_llvm_type(arg);
            let t = param_types
                .get(i + param_offset)
                .cloned()
                .unwrap_or_else(|| actual_ty.clone());
            let v = self.emit_widen(&v, &actual_ty, &t);
            arg_pairs.push(format!("{} {}", t, v));
        }
        if out_result {
            let result_ptr_ty = param_types
                .last()
                .cloned()
                .unwrap_or_else(|| "i8*".to_string());
            let result_ty = result_ptr_ty.trim_end_matches('*').to_string();
            {
                let unmangled = result_ty.strip_prefix("%struct.").unwrap_or(&result_ty);
                if let Some((enum_name, payload_llvm_types)) = parse_enum_from_mangled(unmangled) {
                    let args: Vec<InferType> = payload_llvm_types
                        .iter()
                        .map(|t| InferType::Con(TypeRegistry::llvm_ty_to_infer_name(t)))
                        .collect();
                    let result_infer = InferType::App(enum_name, args);
                    self.reg.ensure_enum_layout_for_infer(&result_infer);
                }
            }
            let result_slot = self.tmp();
            self.emit_alloca(&result_slot, &result_ty);
            arg_pairs.push(format!("{} {}", result_ptr_ty, result_slot));
            self.emit(format!(
                "  {}call void @{}({})",
                tail,
                runtime_name,
                arg_pairs.join(", ")
            ));
            let loaded = self.tmp();
            self.emit(format!(
                "  {} = load {}, {}* {}",
                loaded, result_ty, result_ty, result_slot
            ));
            return loaded;
        }
        if ret_ty == "void" {
            self.emit(format!(
                "  {}call void @{}({}){}",
                tail,
                runtime_name,
                arg_pairs.join(", "),
                self.loop_mark()
            ));
            return "0".to_string();
        }
        let tmp = self.tmp();
        self.emit(format!(
            "  {} = {}call {} @{}({}){}",
            tmp,
            tail,
            ret_ty,
            runtime_name,
            arg_pairs.join(", "),
            self.loop_mark()
        ));
        tmp
    }

    // ── Enum value construction ────────────────────────────────────────────────

    fn emit_enum_value(
        &mut self,
        enum_ty: &str,
        ctor: &str,
        payload: Option<(&str, &str)>,
    ) -> String {
        let layout = self
            .reg
            .enum_layouts
            .get(enum_ty)
            .cloned()
            .unwrap_or_else(|| panic!("missing enum layout for {enum_ty}"));
        let v = layout
            .variants
            .get(ctor)
            .cloned()
            .unwrap_or_else(|| panic!("unknown enum ctor {ctor} for {enum_ty}"));

        let t0 = self.tmp();
        self.emit(format!(
            "  {} = insertvalue {} undef, {} {}, 0",
            t0, enum_ty, layout.tag_ty, v.tag_value
        ));
        let mut cur = t0;
        if let (Some((payload_ty, payload_val)), Some(idx)) = (payload, v.payload_index) {
            let t1 = self.tmp();
            self.emit(format!(
                "  {} = insertvalue {} {}, {} {}, {}",
                t1, enum_ty, cur, payload_ty, payload_val, idx
            ));
            cur = t1;
        }
        cur
    }

    /// Some(what `ptr_i8` points to), or None if it is null. Without a branch: all of an
    /// Option that is made before one is written to the stack.
    fn emit_some_none_from_i8_ptr(&mut self, opt_ty: &str, elem_ty: &str, ptr_i8: &str) -> String {
        let (found, typed, nothing, from, loaded) = (self.tmp(), self.tmp(), self.tmp(), self.tmp(), self.tmp());
        self.emit_alloca(&nothing, elem_ty); // read for a None, where nobody looks at it
        self.emit(format!("  {found} = icmp ne i8* {ptr_i8}, null"));
        self.emit(format!("  {typed} = bitcast i8* {ptr_i8} to {elem_ty}*"));
        self.emit(format!("  {from} = select i1 {found}, {elem_ty}* {typed}, {elem_ty}* {nothing}"));
        self.emit(format!("  {loaded} = load {elem_ty}, {elem_ty}* {from}"));
        let some = self.emit_enum_value(opt_ty, "Some", Some((elem_ty, &loaded)));
        let layout = &self.reg.enum_layouts[opt_ty];
        let (ty, yes, no) = (layout.tag_ty.clone(), layout.variants["Some"].tag_value, layout.variants["None"].tag_value);
        let (tag, option) = (self.tmp(), self.tmp());
        self.emit(format!("  {tag} = select i1 {found}, {ty} {yes}, {ty} {no}"));
        self.emit(format!("  {option} = insertvalue {opt_ty} {some}, {ty} {tag}, 0"));
        option
    }

    fn emit_adt_constructor(
        &mut self,
        ctor: &str,
        call_expr: &Expression,
        args: &[Expression],
    ) -> String {
        let Some(types_ptr) = self.types else {
            return "0".to_string();
        };
        let types = unsafe { &*types_ptr };
        let Some(infer) = types.get(&call_expr.id).cloned() else {
            return "0".to_string();
        };

        self.reg.ensure_enum_layout_for_infer(&infer);
        let ty = self.reg.lower_infer_type(&infer);

        let layout = self
            .reg
            .enum_layouts
            .get(&ty)
            .cloned()
            .unwrap_or_else(|| panic!("missing enum layout for {ty}"));
        let v = layout
            .variants
            .get(ctor)
            .cloned()
            .unwrap_or_else(|| panic!("unknown enum ctor {ctor} for {ty}"));

        let t0 = self.tmp();
        self.emit(format!(
            "  {} = insertvalue {} undef, {} {}, 0",
            t0, ty, layout.tag_ty, v.tag_value
        ));
        let mut cur = t0;
        if let (Some(idx), Some(payload_ty)) = (v.payload_index, v.payload_ty) {
            let payload = args
                .first()
                .map(|e| self.emit_as(e, &payload_ty))
                .unwrap_or_else(|| "0".to_string());
            let t1 = self.tmp();
            self.emit(format!(
                "  {} = insertvalue {} {}, {} {}, {}",
                t1, ty, cur, payload_ty, payload, idx
            ));
            cur = t1;
        }
        cur
    }
}
