//! Statement and expression emission
//!
//! Handles emission of all statement kinds (let, return, if, match, loop, conc)
//! and expression kinds (literals, calls, binary ops, field access, etc.)

use crate::ast::*;
use crate::codegen::effects::{called_in, rounds_mark, rounds_note, TICK};
use crate::codegen::ir_builder::IrBuilder;
use crate::codegen::typeregistry::CHAN_TY;
use crate::flow::{arms_diverge, expr_diverges};
use crate::free_names::{chan_escapes, free_names, free_names_in};

/// Runtime functions that never allocate.
pub const NO_ALLOC: [&str; 12] = [
    "@ty_safepoint(", "@array.elem(", "@array.get_ptr(", "@array.at(", "@array.slot(", "@ty_str_eq(", "@ty_str_len(", "@ty_str_byte(", "@ty_rounds_", "@ty_call_", "@call.wanted(", "@llvm.",
];

/// What a loop needs to free the memory of its rounds.
pub struct Rounds {
    place: String,
    /// What it can change or replace: (function that walks it, type, address).
    kept: Vec<(String, String, String)>,
    /// The lines that do it, in case the loop turns out to allocate nothing: see effects.rs.
    lines: Vec<std::ops::Range<usize>>,
    id: usize,
}

// ── Statement emission ────────────────────────────────────────────────────────

impl<'a> IrBuilder<'a> {
    /// Run `f` in its own scope: variables it creates are forgotten afterwards,
    /// and outer variables they hid are visible again.
    pub fn in_scope<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let locals = self.locals.clone();
        let locals_type = self.locals_type.clone();
        let mutable_vars = self.mutable_vars.clone();
        let result = f(self);
        self.locals = locals;
        self.locals_type = locals_type;
        self.mutable_vars = mutable_vars;
        result
    }

    /// Emit all statements in `block`. Returns true if a terminator was emitted.
    pub fn emit_block_stmts(&mut self, block: &Block, ret_ty: &str) -> bool {
        self.annotate_span(&block.span);
        let outer_chans = self.scoped_chans.len();
        for (i, stmt) in block.statements.iter().enumerate() {
            if self.emit_stmt(stmt, ret_ty) {
                self.scoped_chans.truncate(outer_chans);
                return true;
            }
            if let StatementKind::LetBinding { pattern, initializer, .. } = &stmt.node {
                let init = &initializer.node;
                let name = pattern.get_identifier().map(|id| id.name.as_str());
                let rest = &block.statements[i + 1..];
                if let Some(name) = name.filter(|_| init.is_chan_call() || init.chan_constructor_type().is_some()) {
                    if !chan_escapes(name, rest, block.trailing_expression.as_deref()) {
                        self.scoped_chans.push(self.locals[name].clone());
                    }
                }
            }
        }
        self.emit_chan_drops(outer_chans);
        self.scoped_chans.truncate(outer_chans);
        false
    }

    /// Release the channels of every block we are leaving. Without this they
    /// would live until the task ends, which a server's main task never does.
    pub fn emit_chan_drops(&mut self, outer: usize) {
        for slot in self.scoped_chans[outer..].to_vec() {
            let chan = self.tmp();
            self.emit(format!("  {} = load {}, {}* {}", chan, CHAN_TY, CHAN_TY, slot));
            let task = self.emit_task_load();
            self.emit(format!("  call void @ty_chan_drop(i8* {}, {} {})", task, CHAN_TY, chan));
        }
    }

    /// Whether the last instruction already left the current basic block.
    pub fn terminated(&self) -> bool {
        self.lines
            .iter()
            .rev()
            .map(|line| line.trim_start())
            .find(|line| !line.is_empty() && !line.starts_with(';'))
            .is_some_and(|line| ["ret ", "br ", "unreachable"].iter().any(|op| line.starts_with(op)))
    }

    fn end_if_diverged(&mut self, diverged: bool) -> bool {
        if diverged && !self.terminated() {
            self.emit("  unreachable".to_string());
        }
        diverged
    }

    /// Emit one statement. Returns true if it is a terminator.
    pub fn emit_stmt(&mut self, stmt: &Statement, ret_ty: &str) -> bool {
        match &stmt.node {
            StatementKind::Return(Some(expr)) => {
                if self.emit_again(expr) {
                    return true;
                }
                if expr_diverges(expr) {
                    self.emit_expr(expr);
                    return self.end_if_diverged(true);
                }
                let expr = self.return_last_calls_of_value(expr);
                let val = self.emit_as(&expr, ret_ty);
                self.emit_chan_drops(0);
                if ret_ty == "void" {
                    self.emit("  ret void".to_string());
                } else {
                    self.emit(format!("  ret {} {}", ret_ty, val));
                }
                true
            }
            StatementKind::Return(None) => {
                self.emit_chan_drops(0);
                self.emit("  ret void".to_string());
                true
            }
            StatementKind::Break => {
                let (_, end, outer_chans) = self.loop_labels.last().unwrap().clone();
                self.emit_chan_drops(outer_chans);
                self.emit(format!("  br label %{}", end));
                true
            }
            StatementKind::Continue => {
                let (start, _, outer_chans) = self.loop_labels.last().unwrap().clone();
                self.emit_chan_drops(outer_chans);
                self.emit(format!("  br label %{}", start));
                true
            }
            StatementKind::LetBinding {
                pattern,
                initializer,
                type_annotation,
                mutable,
                else_block,
            } => {
                if let Some(name) = pattern.get_identifier() {
                    self.emit_let(name, initializer, type_annotation.as_ref(), *mutable);
                    return false;
                }
                // Destructuring let with optional else block
                let else_lbl = self.label("letelse_fail");
                let merge_lbl = self.label("letelse_ok");
                // The names of the pattern are not known in the `else` block.
                let before = (self.locals.clone(), self.locals_type.clone());
                let outer = std::mem::replace(&mut self.binds_mutable, *mutable);
                if !self.emit_element_pattern(pattern, initializer, &else_lbl) {
                    let init_ty = self.expr_llvm_type(initializer);
                    let ty = type_annotation.as_ref().map_or(init_ty, |t| self.lower_type(t));
                    let val = self.emit_as(initializer, &ty);
                    self.emit_pattern(pattern, &val, &ty, &else_lbl);
                }
                self.binds_mutable = outer;
                self.emit(format!("  br label %{}", merge_lbl));
                self.emit(format!("{}:", else_lbl));
                if let Some(block) = else_block {
                    let after = (std::mem::replace(&mut self.locals, before.0), std::mem::replace(&mut self.locals_type, before.1));
                    self.in_scope(|s| s.emit_block_stmts(block, ret_ty));
                    (self.locals, self.locals_type) = after;
                }
                // The type checker made sure that this place is never reached.
                if !self.terminated() {
                    self.emit("  unreachable".to_string());
                }
                self.emit(format!("{}:", merge_lbl));
                false
            }
            StatementKind::Const { name, type_annotation, initializer } => {
                self.emit_let(name, initializer, type_annotation.as_ref(), false);
                false
            }
            StatementKind::Expression(expr) => {
                self.emit_expr(expr);
                self.end_if_diverged(expr_diverges(expr))
            }
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.emit_if(condition, then_branch, else_branch.as_ref(), ret_ty),
            StatementKind::Match { expr, arms } => {
                self.emit_match(expr, arms, None);
                self.end_if_diverged(arms_diverge(arms))
            }
            StatementKind::Loop { kind, body } => {
                self.in_scope(|s| s.emit_loop(kind, body, ret_ty));
                false
            }
            StatementKind::Conc { body } => {
                self.emit_conc(body);
                false
            }
            _ => false,
        }
    }

    /// Emit an if statement. Returns true if it terminates.
    fn emit_if(
        &mut self,
        condition: &Expression,
        then_branch: &Block,
        else_branch: Option<&ElseBranch>,
        ret_ty: &str,
    ) -> bool {
        let cond = self.emit_expr(condition);
        let then_lbl = self.label("then");
        let else_lbl = self.label("else");
        let merge_lbl = self.label("if_merge");
        let cont_lbl = self.label("if_cont");

        self.emit(format!(
            "  br i1 {}, label %{}, label %{}",
            cond, then_lbl, else_lbl
        ));

        self.emit(format!("{}:", then_lbl));
        let then_term = self.in_scope(|s| s.emit_block_stmts(then_branch, ret_ty));
        if !then_term {
            self.emit(format!("  br label %{}", merge_lbl));
        }

        self.emit(format!("{}:", else_lbl));
        let else_term = match else_branch {
            None => {
                self.emit(format!("  br label %{}", merge_lbl));
                false
            }
            Some(eb) => match &eb.node {
                ElseBranchKind::Block(b) => {
                    let t = self.in_scope(|s| s.emit_block_stmts(b, ret_ty));
                    if !t {
                        self.emit(format!("  br label %{}", merge_lbl));
                    }
                    t
                }
                ElseBranchKind::If(stmt) => {
                    let t = self.emit_stmt(stmt, ret_ty);
                    if !t {
                        self.emit(format!("  br label %{}", merge_lbl));
                    }
                    t
                }
            },
        };

        if then_term && else_term {
            self.emit(format!("{}:", merge_lbl));
            self.emit("  unreachable".to_string());
            return true;
        }
        self.emit(format!("{}:", merge_lbl));
        self.emit(format!("  br label %{}", cont_lbl));
        self.emit(format!("{}:", cont_lbl));
        false
    }

    /// Before a loop: remembers how far the task's memory is. Whatever the loop
    /// changes it reaches through one of `names`, or through `iterated`.
    pub fn rounds_enter(&mut self, names: Vec<String>, iterated: Option<&str>) -> Option<Rounds> {
        let mut kept = Vec::new();
        for name in names {
            let Some(slot) = self.locals.get(&name).cloned() else { continue };
            let ty = self.locals_type.get(&name)?.clone();
            if !self.copy_fn_is_complete(&ty) {
                return None;
            }
            if let Some(copy) = self.copy_fn(&ty) {
                kept.push((copy, ty, slot));
            }
        }
        let from = self.lines.len();
        if let Some(array) = iterated {
            let slot = self.tmp();
            self.emit_alloca(&slot, "%struct.TyArray*");
            self.emit(format!("  store %struct.TyArray* {}, %struct.TyArray** {}", array, slot));
            kept.push(("ty_copy_array".to_string(), "%struct.TyArray*".to_string(), slot));
        }
        let words = self.tmp();
        self.emit_alloca(&words, "[6 x i64]"); // TyRounds
        let place = self.tmp();
        self.emit(format!("  {} = bitcast [6 x i64]* {} to i8*", place, words));
        let task = self.emit_task_load();
        self.emit(format!("  call void @ty_rounds_enter(i8* {}, i8* {})", task, place));
        Some(Rounds { place, kept, lines: vec![from..self.lines.len()], id: from })
    }

    /// Between two rounds: frees what they allocated, except what is kept.
    pub fn rounds_free(&mut self, rounds: &mut Option<Rounds>) {
        let Some(rounds) = rounds else { return };
        let from = self.lines.len();
        let (free, go_on) = (self.label("rounds_free"), self.label("rounds_go_on"));
        let is_full = self.tmp();
        let task = self.emit_task_load();
        let args = format!("(i8* {}, i8* {})", task, rounds.place);
        self.emit(format!("  {} = call i1 @rounds.full{}", is_full, args));
        self.emit(format!("  br i1 {}, label %{}, label %{}", is_full, free, go_on));
        self.emit(format!("{}:", free));
        self.emit(format!("  call void @ty_rounds_free_begin{}", args));
        for (copy, ty, slot) in &rounds.kept {
            let raw = self.tmp();
            self.emit(format!("  {} = bitcast {}* {} to i8*", raw, ty, slot));
            self.emit(format!("  call void @{}(i8* {}, i8* {})", copy, task, raw));
        }
        self.emit(format!("  call void @ty_rounds_free_end{}", args));
        self.emit(format!("  br label %{}", go_on));
        self.emit(format!("{}:", go_on));
        rounds.lines.push(from..self.lines.len());
    }

    /// After a loop: notes what is needed to take all of it out again if no round can allocate.
    pub fn rounds_leave(&mut self, rounds: Option<Rounds>) {
        let Some(rounds) = rounds else { return };
        let body = self.lines[rounds.lines.last().unwrap().end..].iter();
        let callees = called_in(body.map(String::as_str));
        for lines in rounds.lines {
            self.lines[lines].iter_mut().for_each(|line| line.push_str(&rounds_mark(rounds.id)));
        }
        self.emit(rounds_note(rounds.id, &callees));
    }

    /// At the start of each round and each function. Calls the scheduler only when its
    /// clock has moved on: short ones are common. The last time is the first word of the task.
    /// The call's block reads the clock again: to pass it on would write it to the stack
    /// each time.
    pub fn emit_safepoint(&mut self) {
        let from = self.lines.len();
        let (slot, now, last, moved) = (self.tmp(), self.tmp(), self.tmp(), self.tmp());
        let (call, go_on) = (self.label("tick"), self.label("tick_go_on"));
        self.emit(format!("  {} = bitcast i8* %task to i32*", slot));
        self.emit(format!("  {} = load atomic i32, i32* @ty_preempt_tick monotonic, align 4", now));
        self.emit(format!("  {} = load i32, i32* {}", last, slot));
        self.emit(format!("  {} = icmp ne i32 {}, {}", moved, now, last));
        self.emit(format!("  br i1 {}, label %{}, label %{}", moved, call, go_on));
        self.emit(format!("{}:", call));
        let (slot, now) = (self.tmp(), self.tmp());
        self.emit(format!("  {} = bitcast i8* %task to i32*", slot));
        self.emit(format!("  {} = load atomic i32, i32* @ty_preempt_tick monotonic, align 4", now));
        self.emit(format!("  store i32 {}, i32* {}", now, slot));
        self.emit("  call void @ty_safepoint()".to_string());
        self.emit(format!("  br label %{}", go_on));
        self.emit(format!("{}:", go_on));
        if self.loop_labels.is_empty() {
            self.lines[from..].iter_mut().for_each(|line| line.push_str(TICK));
        }
    }

    fn is_steady(&self, body: &Block, name: &str) -> bool {
        self.ownership.steady.get(&body.block_id).is_some_and(|names| names.contains(name))
    }

    fn emit_loop(&mut self, kind: &Spanned<LoopKindKind>, body: &Block, ret_ty: &str) {
        match &kind.node {
            LoopKindKind::While { condition, .. } => {
                let start = self.label("while_start");
                let body_lbl = self.label("while_body");
                let end = self.label("while_end");
                self.loop_labels.push((start.clone(), end.clone(), self.scoped_chans.len()));
                let mut names = free_names(body);
                names.extend(free_names_in(std::slice::from_ref(condition)));
                names.sort();
                names.dedup();
                names.retain(|name| !self.is_steady(body, name));
                let mut rounds = self.rounds_enter(names, None);
                self.emit(format!("  br label %{}", start));
                self.emit(format!("{}:", start));
                self.rounds_free(&mut rounds);
                let cond = self.emit_expr(condition);
                self.emit(format!(
                    "  br i1 {}, label %{}, label %{}",
                    cond, body_lbl, end
                ));
                self.emit(format!("{}:", body_lbl));
                self.emit_safepoint();
                if !self.emit_block_stmts(body, ret_ty) {
                    self.emit(format!("  br label %{}", start));
                }
                self.emit(format!("{}:", end));
                self.rounds_leave(rounds);
                self.loop_labels.pop();
            }
            LoopKindKind::For {
                pattern, iterator, ..
            } => {
                let iter_val = self.emit_expr(iterator);
                let elem_ty = self
                    .inferred_expr_type(iterator)
                    .cloned()
                    .and_then(|t| self.array_elem_type_from_infertype(&t))
                    .unwrap_or_else(|| "i32".to_string());

                let idx_slot = self.tmp();
                self.emit_alloca(&idx_slot, "i64");
                self.emit(format!("  store i64 0, i64* {}", idx_slot));

                let len_ptr = self.tmp();
                self.emit(format!("  {} = getelementptr inbounds %struct.TyArray, %struct.TyArray* {}, i32 0, i32 1", len_ptr, iter_val));
                let len = self.tmp();
                self.emit(format!("  {} = load i64, i64* {}", len, len_ptr));

                let start = self.label("for_start");
                let body_lbl = self.label("for_body");
                let end = self.label("for_end");
                // `continue` must still advance the index.
                let next_lbl = self.label("for_next");
                self.loop_labels.push((next_lbl.clone(), end.clone(), self.scoped_chans.len()));
                let names = free_names(body).into_iter().filter(|name| !self.is_steady(body, name)).collect();
                let iterated = Some(iter_val.as_str()).filter(|_| !self.is_steady(body, ""));
                let mut rounds = self.rounds_enter(names, iterated);
                self.emit(format!("  br label %{}", start));
                self.emit(format!("{}:", start));
                self.rounds_free(&mut rounds);

                let idx = self.tmp();
                self.emit(format!("  {} = load i64, i64* {}", idx, idx_slot));
                let cmp = self.tmp();
                self.emit(format!("  {} = icmp slt i64 {}, {}", cmp, idx, len));
                self.emit(format!(
                    "  br i1 {}, label %{}, label %{}",
                    cmp, body_lbl, end
                ));

                self.emit(format!("{}:", body_lbl));
                self.emit_safepoint();
                if !matches!(pattern.node, PatternKind::Wildcard) {
                    let elem_ptr_i8 = self.tmp();
                    self.emit(format!(
                        "  {} = call i8* @array.get_ptr(%struct.TyArray* {}, i64 {})",
                        elem_ptr_i8, iter_val, idx
                    ));
                    let elem_ptr = self.tmp();
                    self.emit(format!(
                        "  {} = bitcast i8* {} to {}*",
                        elem_ptr, elem_ptr_i8, elem_ty
                    ));
                    let elem_val = self.tmp();
                    self.emit(format!(
                        "  {} = load {}, {}* {}",
                        elem_val, elem_ty, elem_ty, elem_ptr
                    ));
                    // The type checker made sure that it matches.
                    self.emit_part(pattern, &elem_val, &elem_ty, &next_lbl, false);
                }

                if !self.emit_block_stmts(body, ret_ty) {
                    self.emit(format!("  br label %{}", next_lbl));
                }
                self.emit(format!("{}:", next_lbl));
                let idx2 = self.tmp();
                self.emit(format!("  {} = load i64, i64* {}", idx2, idx_slot));
                let next = self.tmp();
                self.emit(format!("  {} = add i64 {}, 1", next, idx2));
                self.emit(format!("  store i64 {}, i64* {}", next, idx_slot));
                self.emit(format!("  br label %{}", start));
                self.emit(format!("{}:", end));
                self.rounds_leave(rounds);
                self.loop_labels.pop();
            }
            LoopKindKind::Block(b) => {
                let start = self.label("loop_start");
                let end = self.label("loop_end");
                self.loop_labels.push((start.clone(), end.clone(), self.scoped_chans.len()));
                let names = free_names(b).into_iter().filter(|name| !self.is_steady(body, name)).collect();
                let mut rounds = self.rounds_enter(names, None);
                self.emit(format!("  br label %{}", start));
                self.emit(format!("{}:", start));
                self.rounds_free(&mut rounds);
                if !self.emit_block_stmts(b, ret_ty) {
                    self.emit_safepoint();
                    self.emit(format!("  br label %{}", start));
                }
                self.emit(format!("{}:", end));
                self.rounds_leave(rounds);
                self.loop_labels.pop();
            }
        }
    }
}