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
        self.emit_hidden_param("task");
        for p in params {
            let ty = self
                .reg
                .lower_type(&p.type_annotation, &self.reg.opaque_structs);
            self.emit_function_param(p.name.name.clone(), ty);
        }

        self.emit_body(body, ret_ty);
        self.finish_function_ir()
    }

    pub fn emit_body(&mut self, body: &Block, ret_ty: &str) {
        if self.emit_block_stmts(body, ret_ty) || self.terminated() {
            return;
        }
        if ret_ty == "void" {
            self.emit("  ret void".to_string());
        } else {
            // Not reached: the type checker rejects a body that forgets to return.
            let zero = self.zero_value(ret_ty);
            self.emit(format!("  ret {} {}", ret_ty, zero));
        }
    }

    /// `%task` or `%arg`, under a name that no variable can have.
    pub fn emit_hidden_param(&mut self, name: &str) {
        let slot = self.tmp();
        self.emit_alloca(&slot, "i8*");
        self.emit(format!("  store i8* %{}, i8** {}", name, slot));
        self.locals.insert(format!("%{}", name), slot);
    }

    pub fn emit_function_param(&mut self, name: String, ty: String) {
        let slot = self.tmp();
        self.emit_alloca(&slot, &ty);
        self.emit(format!("  store {} %p.{}, {}* {}", ty, name, ty, slot));
        self.locals.insert(name.clone(), slot);
        self.locals_type.insert(name, ty);
    }

    // ── Conc emission is handled by the pattern module

    pub fn array_literal_elem_ty(&mut self, literal: &Expression) -> String {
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
        let init_ty = match self.expr_llvm_type(initializer) {
            ty if ty == "void" => "i32".to_string(),
            ty => ty,
        };
        let ty = type_annotation
            .map(|t| self.lower_type(t))
            .unwrap_or(init_ty);
        let value = self.emit_as(initializer, &ty);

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
    }

    pub fn chan_elem_type_from_annotation(ty: &Type) -> Option<&Type> {
        match ty.node.name.as_str() {
            "Ref" if ty.node.generic_args.len() == 1 => {
                Self::chan_elem_type_from_annotation(&ty.node.generic_args[0])
            }
            "Chan" if ty.node.generic_args.len() == 1 => Some(&ty.node.generic_args[0]),
            _ => None,
        }
    }

    pub fn chan_elem_infer_type(ty: &InferType) -> Option<&InferType> {
        match ty {
            InferType::App(name, args) if name == "Ref" && args.len() == 1 => {
                Self::chan_elem_infer_type(&args[0])
            }
            InferType::App(name, args) if name == "Chan" && args.len() == 1 => Some(&args[0]),
            _ => None,
        }
    }
}
