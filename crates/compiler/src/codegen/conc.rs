//! Conc (coroutine) emission
//!
//! Handles codegen for `conc { ... }` blocks including closure capture,
//! slab allocation, trampoline emission, and spawning.

use crate::ast::*;
use crate::codegen::copy::copy_arg;
use crate::codegen::typeregistry::IrFunction;
use crate::codegen::ir_builder::IrBuilder;

impl<'a> IrBuilder<'a> {
    // ── Conc (concurrent block) emission ──────────────────────────────────────

    pub fn emit_conc(&mut self, body: &Block) {
        let captured_names = self.collect_captured_vars(body);
        let captured: Vec<(String, String, String)> = captured_names
            .iter()
            .filter_map(|name| {
                if let Some(slot) = self.locals.get(name) {
                    let ty = self.locals_type.get(name).cloned().unwrap_or("i32".into());
                    Some((name.clone(), slot.clone(), ty))
                } else {
                    self.emit(format!(
                        "  ; BUG: capture '{}' not found in locals — missing let binding?",
                        name
                    ));
                    None
                }
            })
            .collect();

        let tramp_name = format!("__ty_conc_{}", self.label("tramp"));
        let tramp_ir = if captured.is_empty() {
            self.emit_conc_no_capture(body, &tramp_name)
        } else {
            self.emit_conc_closure(body, &tramp_name, &captured)
        };

        // Spawn
        let fn_cast = self.tmp();
        self.emit(format!(
            "  {} = bitcast void(i8*, i8*)* @{} to i8*",
            fn_cast, tramp_name
        ));
        let tv = self.emit_task_load();
        if let Some((closure_arg, closure_size, copy)) = tramp_ir.1 {
            self.emit(format!(
                "  call i8* @ty_spawn_closure(i8* {}, i8* {}, i8* {}, i64 {}, {})",
                tv,
                fn_cast,
                closure_arg,
                closure_size,
                copy_arg(copy.as_deref())
            ));
        } else {
            self.emit(format!(
                "  call i8* @ty_spawn(i8* {}, i8* {}, i8* null)",
                tv, fn_cast
            ));
        }
        self.conc_functions.push(tramp_ir.0);
    }

    /// The task does not get the fields that its body never names: a socket in one may
    /// belong to another task.
    fn clear_unnamed(&mut self, body: &Block, path: &str, ty: &str, ptr: &str) {
        let Some(named) = self.ownership.named.get(&body.block_id) else { return };
        let inside = format!("{path}.");
        if named.contains(path) || !named.iter().any(|p| p.starts_with(&inside)) {
            return;
        }
        let Some(fields) = ty.strip_prefix("%struct.").and_then(|name| self.reg.struct_fields.get(name)) else { return };
        for (i, (field, field_ty)) in fields.clone().iter().enumerate() {
            let field_path = format!("{path}.{field}");
            let inside = format!("{field_path}.");
            let used = named.iter().any(|p| *p == field_path || p.starts_with(&inside));
            let gep = self.tmp();
            self.emit(format!("  {gep} = getelementptr inbounds {ty}, {ty}* {ptr}, i32 0, i32 {i}"));
            if used {
                self.clear_unnamed(body, &field_path, field_ty, &gep);
            } else {
                self.emit(format!("  store {field_ty} zeroinitializer, {field_ty}* {gep}"));
            }
        }
    }

    /// Returns (IrFunction, optional (closure_i8_ptr, closure_size, copy_fn)).
    fn emit_conc_no_capture(
        &mut self,
        body: &Block,
        tramp_name: &str,
    ) -> (IrFunction, Option<(String, i64, Option<String>)>) {
        let ctx = self.save_context();
        self.current_fn_ret_ty = "void".to_string();
        self.current_fn_name = Some(tramp_name.to_string());
        self.next_tmp = ctx.next_tmp;
        self.emit("entry:".to_string());
        self.emit_hidden_param("task");
        self.emit_hidden_param("arg");
        // !! Remove the parent-locals copy here entirely.
        // Free variables must be captured via emit_conc_closure, not by
        // referencing parent alloca slots that won't exist in this coroutine.
        self.emit_block_stmts(body, "void");
        // No closure to free — nothing was heap-allocated for this trampoline.
        self.emit("  ret void".to_string());
        let saved_tmp = self.next_tmp;
        let ir = IrFunction {
            name: tramp_name.to_string(),
            body: self.finish_function_ir(),
            ret_type: "void".to_string(),
            params: vec![
                ("task".to_string(), "i8*".to_string()),
                ("arg".to_string(), "i8*".to_string()),
            ],
            annotations: vec![],
        };
        self.restore_context(ctx);
        self.next_tmp = saved_tmp;
        (ir, None)
    }

    fn emit_conc_closure(
        &mut self,
        body: &Block,
        tramp_name: &str,
        captured: &[(String, String, String)],
    ) -> (IrFunction, Option<(String, i64, Option<String>)>) {
        let closure_ty = format!("%closure.{}", tramp_name);
        let closure_field_tys: Vec<String> = captured.iter().map(|(_, _, ty)| ty.clone()).collect();
        let (closure_size, _) = self
            .reg
            .fields_size_align(closure_field_tys.iter().map(String::as_str));

        self.reg.type_decls.push(format!(
            "{} = type {{ {} }}",
            closure_ty,
            closure_field_tys.join(", ")
        ));

        // Heap-allocate the closure via slab_alloc so it survives past the
        // current stack frame.
        let task_slot = self.emit_task_load();
        let raw_ptr = self.tmp();
        self.emit(format!(
            "  {} = call i8* @slab_alloc_sized(i8* {}, i64 {})",
            raw_ptr, task_slot, closure_size
        ));
        // Bitcast the raw heap pointer to the typed closure struct pointer
        let closure_slot = self.tmp();
        self.emit(format!(
            "  {} = bitcast i8* {} to {}*",
            closure_slot, raw_ptr, closure_ty
        ));

        for (idx, (name, slot, ty)) in captured.iter().enumerate() {
            let gep = self.tmp();
            self.emit(format!(
                "  {} = getelementptr inbounds {}, {}* {}, i32 0, i32 {}",
                gep, closure_ty, closure_ty, closure_slot, idx
            ));
            let loaded = self.tmp();
            self.emit(format!("  {} = load {}, {}* {}", loaded, ty, ty, slot));
            self.emit(format!("  store {} {}, {}* {}", ty, loaded, ty, gep));
            self.clear_unnamed(body, name, ty, &gep);
        }

        let parts = closure_field_tys
            .iter()
            .enumerate()
            .map(|(i, ty)| (i, ty.clone(), None))
            .collect();
        let copy = self.gen_copy_fn(&closure_ty, parts);

        // Pass the heap-allocated closure pointer (already i8* from slab_alloc)
        let closure_i8 = raw_ptr;

        // Emit trampoline in saved context
        let ctx = self.save_context();
        self.current_fn_ret_ty = "void".to_string();
        self.current_fn_name = Some(tramp_name.to_string());
        self.next_tmp = ctx.next_tmp;
        self.emit("entry:".to_string());
        self.emit_hidden_param("task");
        self.emit_hidden_param("arg");

        let arg_slot = self.locals["%arg"].clone();
        let arg_i8 = self.tmp();
        self.emit(format!("  {} = load i8*, i8** {}", arg_i8, arg_slot));
        let cl = self.tmp();
        self.emit(format!(
            "  {} = bitcast i8* {} to {}*",
            cl, arg_i8, closure_ty
        ));

        for (idx, (name, _, ty)) in captured.iter().enumerate() {
            let gep = self.tmp();
            self.emit(format!(
                "  {} = getelementptr inbounds {}, {}* {}, i32 0, i32 {}",
                gep, closure_ty, closure_ty, cl, idx
            ));
            let loaded = self.tmp();
            self.emit(format!(
                "  {} = load {}, {}* {}",
                loaded, ty, ty, gep
            ));
            let slot = self.tmp();
            self.emit_alloca(&slot, ty);
            self.emit(format!("  store {} {}, {}* {}", ty, loaded, ty, slot));
            self.locals.insert(name.clone(), slot);
            self.locals_type.insert(name.clone(), ty.clone());
        }

        self.emit_block_stmts(body, "void");
        // The closure goes with the task's memory.
        self.emit("  ret void".to_string());
        let saved_tmp = self.next_tmp;
        let ir = IrFunction {
            name: tramp_name.to_string(),
            body: self.finish_function_ir(),
            ret_type: "void".to_string(),
            params: vec![
                ("task".to_string(), "i8*".to_string()),
                ("arg".to_string(), "i8*".to_string()),
            ],
            annotations: vec![],
        };
        self.restore_context(ctx);
        self.next_tmp = saved_tmp;
        (ir, Some((closure_i8, closure_size, copy)))
    }
}
