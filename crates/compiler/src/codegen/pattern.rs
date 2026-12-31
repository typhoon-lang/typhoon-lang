//! Pattern matching helpers for codegen

use crate::ast::*;
use crate::type_inference::InferType;
use crate::codegen::ir_builder::IrBuilder;

impl<'a> IrBuilder<'a> {
    /// Tests `val` against `pattern` and stores the variables of the pattern.
    /// Goes on with the next instruction if it matches, and to `fail` if not.
    pub fn emit_pattern(&mut self, pattern: &Pattern, val: &str, ty: &str, fail: &str) {
        match &pattern.node {
            PatternKind::Identifier(id) => {
                self.mutable_vars.remove(&id.name);
                let slot = self.tmp();
                self.emit_alloca(&slot, ty);
                let val = self.share_if_array(val.to_string(), ty);
                self.emit(format!("  store {} {}, {}* {}", ty, val, ty, slot));
                self.locals.insert(id.name.clone(), slot);
                self.locals_type.insert(id.name.clone(), ty.to_string());
            }
            PatternKind::Literal(literal) => {
                let same = self.emit_literal_test(literal, val, ty);
                self.emit_continue_if(&same, fail);
            }
            PatternKind::EnumVariant { variant_name, payload, .. } => {
                let layout = &self.reg.enum_layouts[ty];
                let (tag_ty, variant) = (layout.tag_ty.clone(), layout.variants[&variant_name.name].clone());
                let tag = self.tmp();
                self.emit(format!("  {} = extractvalue {} {}, 0", tag, ty, val));
                let same = self.tmp();
                self.emit(format!("  {} = icmp eq {} {}, {}", same, tag_ty, tag, variant.tag_value));
                self.emit_continue_if(&same, fail);
                if let (Some(inner), Some(idx), Some(inner_ty)) =
                    (payload, variant.payload_index, variant.payload_ty)
                {
                    let held = self.tmp();
                    self.emit(format!("  {} = extractvalue {} {}, {}", held, ty, val, idx));
                    self.emit_pattern(inner, &held, &inner_ty, fail);
                }
            }
            PatternKind::Or(left, right) => {
                let matched = self.label("pat_matched");
                let other = self.label("pat_other");
                self.emit_pattern(left, val, ty, &other);
                self.emit(format!("  br label %{}", matched));
                let (left_slots, left_types) = (self.locals.clone(), self.locals_type.clone());
                self.emit(format!("{}:", other));
                self.emit_pattern(right, val, ty, fail);
                // Both sides bind the same names: keep them in the slots of the left.
                let mut names = std::collections::HashMap::new();
                right.collect_binders(&mut names);
                for name in names.keys() {
                    let (from, to, ty) = (&self.locals[name], &left_slots[name], &left_types[name]);
                    let (from, to, ty) = (from.clone(), to.clone(), ty.clone());
                    let tmp = self.tmp();
                    self.emit(format!("  {} = load {}, {}* {}", tmp, ty, ty, from));
                    self.emit(format!("  store {} {}, {}* {}", ty, tmp, ty, to));
                }
                self.locals = left_slots;
                self.locals_type = left_types;
                self.emit(format!("  br label %{}", matched));
                self.emit(format!("{}:", matched));
            }
            // The type checker rejects the kinds that are not supported.
            _ => {}
        }
    }

    fn emit_continue_if(&mut self, condition: &str, fail: &str) {
        let next = self.label("pat_ok");
        self.emit(format!("  br i1 {}, label %{}, label %{}", condition, next, fail));
        self.emit(format!("{}:", next));
    }

    fn emit_literal_test(&mut self, literal: &Literal, val: &str, ty: &str) -> String {
        let wanted = match &literal.kind {
            LiteralKind::Int(v, _) => v.to_string(),
            LiteralKind::Bool(v) => i32::from(*v).to_string(),
            LiteralKind::Float(v, _) => self.emit_float(*v, ty),
            LiteralKind::Str(v) => self.emit_string(v),
            LiteralKind::Array(_) => unreachable!("not a pattern"),
        };
        self.emit_equal(ty, val, &wanted)
    }

    // ── Type queries ─────────────────────────────────────────────────────────

    pub fn option_type_for_index(&mut self, expr: &Expression) -> Option<(String, String)> {
        let ty = self.inferred_expr_type(expr)?.clone();
        if let InferType::App(ref name, ref args) = ty {
            if name == "Option" && args.len() == 1 {
                let elem = self.reg.lower_infer_type(&args[0]);
                let opt = self.reg.lower_infer_type(&ty);
                return Some((opt, elem));
            }
        }
        None
    }
}