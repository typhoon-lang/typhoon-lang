//! Statement emission helpers (Let, If, Loop, Match, Conc, etc.)

use crate::ast::*;
use crate::codegen::get_size_class;
use crate::codegen::ir_builder::IrBuilder;
use crate::type_inference::InferType;

impl<'a> IrBuilder<'a> {
    // ── Function emission ──────────────────────────────────────────────────────

    /// Emit a user function body.
    pub fn emit_function(
        &mut self,
        name: &Identifier,
        params: &[Parameter],
        ret_ty: &str,
        body: &Block,
    ) -> String {
        self.reset_for_function(&name.name, ret_ty);
        self.emit("entry:".to_string());
        self.emit("  call void @ty_safepoint()".to_string());
        self.emit_function_param("task".to_string(), "i8*".to_string());
        for p in params {
            let ty = self
                .reg
                .lower_type(&p.type_annotation, &self.reg.opaque_structs);
            self.emit_function_param(p.name.name.clone(), ty);
        }

        let terminated = self.emit_block_stmts(body, ret_ty);

        if !terminated {
            if let Some(expr) = &body.trailing_expression {
                let val = self.emit_expr(expr);
                let ty = self.expr_llvm_type(expr);
                self.emit(format!("  ret {} {}", ty, val));
            } else if self
                .lines
                .iter()
                .filter(|l| !l.trim_start().is_empty() && !l.trim_start().starts_with(';'))
                .last()
                .map_or(false, |l| {
                    !l.trim_end().ends_with(':')
                        && !l.starts_with("ret ")
                        && !l.starts_with("unreachable")
                })
            {
                if ret_ty == "void" {
                    self.emit("  ret void".to_string());
                } else {
                    let z = self.reg.zero_value(ret_ty);
                    self.emit(format!("  ret {} {}", ret_ty, z));
                }
            }
        }

        // Guard against a dangling empty label
        if self
            .lines
            .last()
            .map_or(false, |l| l.trim_end().ends_with(':'))
        {
            if ret_ty == "void" {
                self.emit("  ret void".to_string());
            } else {
                let z = self.reg.zero_value(ret_ty);
                self.emit(format!("  ret {} {}", ret_ty, z));
            }
        }

        self.finish_function_ir()
    }

    pub fn emit_function_param(&mut self, name: String, ty: String) {
        let slot = self.tmp();
        self.emit_alloca(&slot, &ty);
        self.emit(format!("  store {} %{}, {}* {}", ty, name, ty, slot));
        self.locals.insert(name.clone(), slot);
        self.locals_type.insert(name, ty);
    }

    // ── Conc emission is handled by the pattern module

    /// LLVM type of an array literal's elements, from its first element. An
    /// empty literal takes it from the inferred type.
    pub fn array_literal_elem_ty(&mut self, literal: &Expression, elems: &[Expression]) -> String {
        if let Some(first) = elems.first() {
            return self.expr_llvm_type(first);
        }
        self.array_elem_llvm_type(literal)
            .unwrap_or_else(|| "i32".to_string())
    }

    /// LLVM type of the elements of an array-typed expression.
    pub fn array_elem_llvm_type(&mut self, array: &Expression) -> Option<String> {
        let ty = self.inferred_expr_type(array).cloned()?;
        self.array_elem_type_from_infertype(&ty)
    }

    // ── Let binding ───────────────────────────────────────────────────────────

    pub fn emit_let(
        &mut self,
        name: &Identifier,
        initializer: &Expression,
        type_annotation: Option<&Type>,
        mutable: bool,
    ) {
        // Track mutable variables for closure capture purposes
        if mutable {
            self.mutable_vars.insert(name.name.clone());
        } else {
            self.mutable_vars.remove(&name.name);
        }

        // Array literal: always a TyArray, which is what `for`, indexing and
        // push expect.
        if let ExpressionKind::Literal(Literal {
            kind: LiteralKind::Array(_),
            ..
        }) = &initializer.node
        {
            let ty = "%struct.TyArray*";
            let arr = self.emit_expr(initializer);
            let slot = self.tmp();
            self.emit_alloca(&slot, ty);
            self.emit(format!("  store {} {}, {}* {}", ty, arr, ty, slot));
            self.locals.insert(name.name.clone(), slot);
            self.locals_type.insert(name.name.clone(), ty.to_string());
            return;
        }

        // General case
        // Special-case chan constructor so we can use the annotated element type to size the channel.
        if let ExpressionKind::Call { func, args } = &initializer.node {
            if args.is_empty() {
                if let ExpressionKind::Identifier(id) = &func.node {
                    if id.name == "chan" {
                        let elem_ty = type_annotation
                            .and_then(Self::chan_elem_type_from_annotation)
                            .map(|t| self.lower_type(t))
                            .unwrap_or_else(|| "i8".to_string());
                        let elem_size = self.llvm_const_sizeof(&elem_ty);
                        let chan_ptr = self.tmp();
                        let chan_elem_src = type_annotation
                            .and_then(Self::chan_elem_type_from_annotation)
                            .map(|t| t.node.name.clone())
                            .unwrap_or_else(|| "Int8".to_string());
                        // Default to a small buffered channel to avoid deadlocks when producers run
                        // synchronously (e.g. when `conc` is lowered without spawning).
                        self.emit(format!(
                            "  {} = call i8* @ty_chan_new(i64 {}, i64 64)",
                            chan_ptr, elem_size
                        ));

                        let ty = type_annotation
                            .map(|t| self.lower_type(t))
                            .unwrap_or_else(|| "i8*".to_string());
                        let slot = self.tmp();
                        self.emit_alloca(&slot, &ty);
                        self.emit(format!("  store {} {}, {}* {}", ty, chan_ptr, ty, slot));
                        self.locals.insert(name.name.clone(), slot);
                        self.locals_type.insert(name.name.clone(), ty);
                        // elem_ty for sizing stays as before (lowered LLVM type)
                        self.chan_elem_tys.insert(name.name.clone(), chan_elem_src);
                        return;
                    }
                }
            }
        }

        // General case
        let value = self.emit_expr(initializer);
        let init_ty = {
            let t = self.expr_llvm_type(initializer);
            if t == "void" {
                // expr_llvm_type returns "void" for match/block expressions whose
                // type checker entry is Unit due to NodeId collision or statement-
                // level match. Recover the real type from the last emitted load
                // (emit_match_expression always ends with `%tN = load <ty>, <ty>* <slot>`).
                self.lines
                    .iter()
                    .rev()
                    .find_map(|l| {
                        let t = l.trim_start();
                        if t.starts_with(&format!("{} = load ", value)) {
                            t.strip_prefix(&format!("{} = load ", value))
                                .and_then(|rest| rest.split(',').next())
                                .map(|ty| ty.trim().to_string())
                                .filter(|ty| ty != "void")
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| "i32".to_string())
            } else {
                t
            }
        };
        let ty = type_annotation
            .map(|t| self.lower_type(t))
            .unwrap_or_else(|| init_ty.clone());
        let value = self.emit_widen(&value, &init_ty, &ty);
        let chan_elem_src = type_annotation
            .and_then(Self::chan_elem_type_from_annotation)
            .map(|t| t.node.name.clone())
            .or_else(|| {
                self.actual_inferred_type(initializer).and_then(|t| {
                    let elem = Self::chan_elem_infer_type(&t)?;
                    Some(match elem {
                        InferType::Con(name) => name.clone(),
                        _ => self.lower_infer_type(elem),
                    })
                })
            });

        if !ty.ends_with('*')
            && ty != "void"
            && mutable
            && ty.starts_with("%struct.")
            && !self.reg.enum_layouts.contains_key(&ty)
        {
            // Slab allocation for mutable user struct values only (not enum aggregates)
            let size = self.llvm_const_sizeof(&ty);
            let class_id = get_size_class(size);
            let tv = self.emit_task_load();
            let raw_ptr = self.tmp();
            self.emit(format!(
                "  {} = call i8* @slab_alloc(i8* {}, i32 {})",
                raw_ptr, tv, class_id
            ));
            let typed_ptr = self.tmp();
            self.emit(format!(
                "  {} = bitcast i8* {} to {}*",
                typed_ptr, raw_ptr, ty
            ));

            self.emit(format!("  store {} {}, {}* {}", ty, value, ty, typed_ptr));
            self.locals.insert(name.name.clone(), typed_ptr);
            self.locals_type.insert(name.name.clone(), ty.clone());
        } else {
            // Default stack allocation (alloca)
            let slot = self.tmp();
            self.emit_alloca(&slot, &ty);
            self.emit(format!("  store {} {}, {}* {}", ty, value, ty, slot));
            self.locals.insert(name.name.clone(), slot);
            self.locals_type.insert(name.name.clone(), ty.clone());
        }
        if let Some(elem_src) = chan_elem_src {
            self.chan_elem_tys.insert(name.name.clone(), elem_src);
        }
    }

    fn chan_elem_type_from_annotation(ty: &Type) -> Option<&Type> {
        match ty.node.name.as_str() {
            "Ref" if ty.node.generic_args.len() == 1 => {
                Self::chan_elem_type_from_annotation(&ty.node.generic_args[0])
            }
            "Chan" if ty.node.generic_args.len() == 1 => Some(&ty.node.generic_args[0]),
            _ => None,
        }
    }

    fn chan_elem_infer_type(ty: &InferType) -> Option<&InferType> {
        match ty {
            InferType::App(name, args) if name == "Ref" && args.len() == 1 => {
                Self::chan_elem_infer_type(&args[0])
            }
            InferType::App(name, args) if name == "Chan" && args.len() == 1 => Some(&args[0]),
            _ => None,
        }
    }
}
