//! Pattern matching helpers for codegen

use crate::ast::*;
use crate::type_inference::InferType;
use crate::codegen::ir_builder::IrBuilder;

fn some_of(pattern: &Pattern) -> Option<&Pattern> {
    match &pattern.node {
        PatternKind::EnumVariant { variant_name, payload, .. } if variant_name.name == "Some" => payload.as_deref(),
        _ => None,
    }
}

impl<'a> IrBuilder<'a> {
    /// Tests `val` against `pattern` and stores the variables of the pattern.
    /// Goes on with the next instruction if it matches, and to `fail` if not.
    pub fn emit_pattern(&mut self, pattern: &Pattern, val: &str, ty: &str, fail: &str) {
        self.emit_part(pattern, val, ty, fail, true);
    }

    /// `shared`: also marks the arrays in `val`. Those in an enum or another array need it
    /// not: nothing changes them there. Names after `let mut` can change them, so those always do.
    pub fn emit_part(&mut self, pattern: &Pattern, val: &str, ty: &str, fail: &str, shared: bool) {
        let (val, ty) = if ty == "void" { ("0", "i8") } else { (val, ty) };
        match &pattern.node {
            PatternKind::Identifier(id) => {
                self.mutable_vars.remove(&id.name);
                let slot = self.tmp();
                self.emit_alloca(&slot, ty);
                if shared || self.binds_mutable {
                    self.share_arrays(val.to_string(), ty);
                }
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
                    self.emit_part(inner, &held, &inner_ty, fail, false);
                }
            }
            PatternKind::Or(left, right) => {
                let matched = self.label("pat_matched");
                let other = self.label("pat_other");
                self.emit_part(left, val, ty, &other, shared);
                self.emit(format!("  br label %{}", matched));
                let (left_slots, left_types) = (self.locals.clone(), self.locals_type.clone());
                self.emit(format!("{}:", other));
                self.emit_part(right, val, ty, fail, shared);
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
            PatternKind::Struct { struct_name, fields, .. } => {
                for (name, inner) in fields {
                    let (idx, inner_ty) = self.struct_field_info(&struct_name.name, &name.name);
                    let held = self.tmp();
                    self.emit(format!("  {held} = extractvalue {ty} {val}, {idx}"));
                    self.emit_part(inner, &held, &inner_ty, fail, shared);
                }
            }
            PatternKind::Array(items) => self.emit_array_pattern(pattern, items, val, ty, fail),
            // `Rest` is part of an array pattern, and a guard of its arm.
            PatternKind::Wildcard | PatternKind::Rest(_) | PatternKind::Guard { .. } => {}
        }
    }

    /// `Some(pattern)` against `array[i]`, without an Option in between. False if it is not that.
    pub fn emit_element_pattern(&mut self, pattern: &Pattern, value: &Expression, fail: &str) -> bool {
        let Some(inner) = some_of(pattern) else { return false };
        let Some((array, index, ty)) = self.emit_index_parts(value) else { return false };
        let (len_ptr, len, fits, found) = (self.tmp(), self.tmp(), self.tmp(), self.tmp());
        self.emit(format!("  {len_ptr} = getelementptr inbounds %struct.TyArray, %struct.TyArray* {array}, i32 0, i32 1"));
        self.emit(format!("  {len} = load i64, i64* {len_ptr}"));
        let (data_ptr, data) = (self.tmp(), self.tmp());
        self.emit(format!("  {data_ptr} = bitcast %struct.TyArray* {array} to {ty}**"));
        self.emit(format!("  {data} = load {ty}*, {ty}** {data_ptr}"));
        self.emit(format!("  {found} = getelementptr {ty}, {ty}* {data}, i64 {index}"));
        self.emit(format!("  {fits} = icmp ult i64 {index}, {len}"));
        let held = self.tmp();
        if matches!(inner.node, PatternKind::Identifier(_)) && !self.holds_array(&ty) {
            // All before the branch, or it would go through the stack once more.
            let (nothing, from) = (self.tmp(), self.tmp());
            self.emit_alloca(&nothing, &ty);
            self.emit(format!("  {from} = select i1 {fits}, {ty}* {found}, {ty}* {nothing}"));
            self.emit(format!("  {held} = load {ty}, {ty}* {from}"));
            self.emit_part(inner, &held, &ty, fail, false);
            self.emit_continue_if(&fits, fail);
        } else {
            self.emit_continue_if(&fits, fail);
            self.emit(format!("  {held} = load {ty}, {ty}* {found}"));
            self.emit_part(inner, &held, &ty, fail, false);
        }
        true
    }

    /// Whether these are `Some(name)` and "nothing else" for an element of an array, and the
    /// arms in that order.
    pub fn element_arms<'e>(&mut self, value: &Expression, arms: &'e [MatchArm]) -> (bool, Vec<&'e MatchArm>) {
        let plain = |arm: &MatchArm| arm.node.guard.is_none()
            && some_of(&arm.node.pattern).is_some_and(|inner| matches!(inner.node, PatternKind::Identifier(_) | PatternKind::Wildcard));
        let none = |arm: &MatchArm| arm.node.guard.is_none() && match &arm.node.pattern.node {
            PatternKind::EnumVariant { variant_name, .. } => variant_name.name == "None",
            _ => false,
        };
        let order = match arms {
            [some, other] if plain(some) && none(other) => vec![some, other],
            [other, some] if plain(some) && none(other) => vec![some, other],
            _ => return (false, arms.iter().collect()),
        };
        (self.is_array_element(value), order)
    }

    fn emit_array_pattern(&mut self, pattern: &Pattern, items: &[Pattern], val: &str, ty: &str, fail: &str) {
        // SAFETY: as in inferred_expr_type.
        let array = self.types.and_then(|types| unsafe { &*types }.get(&pattern.id)).cloned();
        let elem_ty = array.and_then(|ty| self.array_elem_type_from_infertype(&ty)).expect("the type checker knows it");
        let rest = items.iter().position(|item| matches!(item.node, PatternKind::Rest(_)));
        let count = items.len() - usize::from(rest.is_some());

        let (len_ptr, len, fits) = (self.tmp(), self.tmp(), self.tmp());
        self.emit(format!("  {len_ptr} = getelementptr inbounds %struct.TyArray, %struct.TyArray* {val}, i32 0, i32 1"));
        self.emit(format!("  {len} = load i64, i64* {len_ptr}"));
        self.emit(format!("  {fits} = icmp {} i64 {len}, {count}", if rest.is_some() { "sge" } else { "eq" }));
        self.emit_continue_if(&fits, fail);
        for (i, item) in items.iter().enumerate() {
            if let PatternKind::Rest(inner) = &item.node {
                if matches!(inner.node, PatternKind::Wildcard) {
                    continue;
                }
                let (size, slice, task) = (self.tmp(), self.tmp(), self.emit_task_load());
                self.emit(format!("  {size} = sub i64 {len}, {count}"));
                self.emit(format!("  {slice} = call {ty} @ty_array_slice(i8* {task}, {ty} {val}, i64 {i}, i64 {size})"));
                self.emit_part(inner, &slice, ty, fail, false);
                continue;
            }
            let mut at = i.to_string();
            if rest.is_some_and(|rest| i > rest) {
                at = self.tmp();
                self.emit(format!("  {at} = sub i64 {len}, {}", items.len() - i));
            }
            let (raw, typed, held) = (self.tmp(), self.tmp(), self.tmp());
            self.emit(format!("  {raw} = call i8* @array.at({ty} {val}, i64 {at})"));
            self.emit(format!("  {typed} = bitcast i8* {raw} to {elem_ty}*"));
            self.emit(format!("  {held} = load {elem_ty}, {elem_ty}* {typed}"));
            self.emit_part(item, &held, &elem_ty, fail, false);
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