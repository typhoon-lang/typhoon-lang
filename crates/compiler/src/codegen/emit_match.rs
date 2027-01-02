//! Match expression emission
//!
//! Handles codegen for `match` statements and expressions.

use crate::ast::*;
use crate::codegen::ir_builder::IrBuilder;

impl<'a> IrBuilder<'a> {
    // ── Match / if-let ────────────────────────────────────────────────────────

    /// `result_ty` is the type of the arms' values, or None if nobody uses them.
    pub fn emit_match(&mut self, expr: &Expression, arms: &[MatchArm], result_ty: Option<String>) -> String {
        let result = result_ty.filter(|ty| ty != "void").map(|ty| {
            let slot = self.tmp();
            self.emit_alloca(&slot, &ty);
            (slot, ty)
        });
        let (elements, arms) = self.element_arms(expr, arms);
        let (match_val, match_ty) = match elements {
            true => (String::new(), String::new()),
            false => (self.emit_borrowed(expr), self.expr_llvm_type(expr)),
        };
        let merge_lbl = self.label("match_merge");
        for (i, arm) in arms.into_iter().enumerate() {
            let following = self.label("match_next");
            self.in_scope(|s| {
                if !elements {
                    s.emit_pattern(&arm.node.pattern, &match_val, &match_ty, &following);
                } else if i == 0 {
                    s.emit_element_pattern(&arm.node.pattern, expr, &following);
                }
                if let Some(guard) = &arm.node.guard {
                    let holds = s.emit_expr(guard);
                    let guarded = s.label("match_guarded");
                    s.emit(format!("  br i1 {}, label %{}, label %{}", holds, guarded, following));
                    s.emit(format!("{}:", guarded));
                }
                let value = s.emit_expr(&arm.node.body);
                if s.terminated() {
                    return;
                }
                if let Some((slot, ty)) = &result {
                    let value_ty = s.expr_llvm_type(&arm.node.body);
                    let value = s.emit_widen(&value, &value_ty, ty);
                    s.emit(format!("  store {} {}, {}* {}", ty, value, ty, slot));
                }
                s.emit(format!("  br label %{}", merge_lbl));
            });
            self.emit(format!("{}:", following));
        }
        // The type checker made sure that some arm matches.
        self.emit("  unreachable".to_string());
        self.emit(format!("{}:", merge_lbl));
        match result {
            Some((slot, ty)) => {
                let tmp = self.tmp();
                self.emit(format!("  {} = load {}, {}* {}", tmp, ty, ty, slot));
                tmp
            }
            None => "0".to_string(),
        }
    }

    pub fn emit_if_let(
        &mut self,
        pattern: &Pattern,
        matched: &Expression,
        then: &Block,
        else_branch: Option<&Expression>,
    ) {
        let else_lbl = self.label("iflet_else");
        let merge_lbl = self.label("iflet_merge");
        let ret_ty = self.current_fn_ret_ty.clone();
        self.in_scope(|s| {
            if !s.emit_element_pattern(pattern, matched, &else_lbl) {
                let match_val = s.emit_borrowed(matched);
                let match_ty = s.expr_llvm_type(matched);
                s.emit_pattern(pattern, &match_val, &match_ty, &else_lbl);
            }
            if !s.emit_block_stmts(then, &ret_ty) {
                s.emit(format!("  br label %{}", merge_lbl));
            }
        });
        self.emit(format!("{}:", else_lbl));
        if let Some(else_expr) = else_branch {
            self.emit_expr(else_expr);
        }
        if !self.terminated() {
            self.emit(format!("  br label %{}", merge_lbl));
        }
        self.emit(format!("{}:", merge_lbl));
    }
}
