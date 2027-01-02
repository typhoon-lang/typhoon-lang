//! IR Builder - core state and emit helpers
//!
//! Maintains per-function emit state, context save/restore for conc trampolines,
//! and low-level line emission.

use crate::ast::*;
use crate::codegen::effects::{drop_idle_rounds, put_small_into_loops, Effects};
use crate::codegen::typeregistry::{held, CHAN_TY};
use crate::codegen::{IrFunction, IrModule, TypeRegistry, is_main, build_fn_annotations, annotation_ns_for_symbol, link_symbol_name};
use crate::free_names::free_names;
use crate::liveness::Ownership;
use crate::span::Span;
use crate::type_inference::{InferType, TypeVarId};
use std::collections::{HashMap, HashSet};

// ── Saved function context (for nested emission, e.g. conc trampolines) ───────

#[derive(Debug)]
pub struct FnContext {
    pub lines: Vec<String>,
    pub entry_allocas: Vec<String>,
    pub fn_name: Option<String>,
    pub ret_ty: String,
    pub locals: HashMap<String, String>,
    pub locals_type: HashMap<String, String>,
    pub mutable_vars: HashSet<String>,
    pub next_tmp: usize,
    pub scoped_chans: Vec<String>,
}

// ── IR builder ────────────────────────────────────────────────────────────────

/// Main IR builder state. Contains emit state, variable tracking, and registries.
pub struct IrBuilder<'a> {
    // Emit state
    pub lines: Vec<String>,
    pub entry_allocas: Vec<String>,
    pub next_tmp: usize,
    pub next_label: usize,
    /// Where `continue` and `break` go, and how many `scoped_chans` stay.
    pub loop_labels: Vec<(String, String, usize)>,
    pub current_fn_name: Option<String>,
    pub current_fn_ret_ty: String,

    // Variable tracking
    pub locals: HashMap<String, String>,
    pub locals_type: HashMap<String, String>,
    pub mutable_vars: HashSet<String>,
    /// While the pattern of a `let mut` is written.
    pub binds_mutable: bool,
    /// Slots of the channels to release when their block ends, outermost first.
    pub scoped_chans: Vec<String>,

    // Registries (stable across functions)
    pub reg: TypeRegistry,
    pub adt_structs: HashMap<String, String>,

    // External state
    pub types: Option<*const HashMap<NodeId, InferType>>,
    pub ownership: &'a Ownership,
    /// How the current function calls itself again at its end.
    pub again: Option<Again>,
    pub original_ns_by_symbol: &'a HashMap<String, String>,
    pub enum_variants: &'a HashMap<String, (String, Vec<TypeVarId>, Option<InferType>)>,

    // Completed trampolines waiting to be appended
    pub conc_functions: Vec<IrFunction>,
}

/// A function that calls itself at its end goes back to its start instead.
pub struct Again {
    pub start: String,
    /// (address, type) of each parameter.
    pub params: Vec<(String, String)>,
    pub used: bool,
}

impl<'a> IrBuilder<'a> {
    pub fn new(
        ownership: &'a Ownership,
        original_ns_by_symbol: &'a HashMap<String, String>,
        enum_variants: &'a HashMap<String, (String, Vec<TypeVarId>, Option<InferType>)>,
    ) -> Self {
        Self {
            lines: Vec::new(),
            entry_allocas: Vec::new(),
            next_tmp: 0,
            next_label: 0,
            loop_labels: Vec::new(),
            current_fn_name: None,
            current_fn_ret_ty: "void".to_string(),
            locals: HashMap::new(),
            locals_type: HashMap::new(),
            mutable_vars: HashSet::new(),
            binds_mutable: false,
            reg: TypeRegistry::new(),
            adt_structs: HashMap::new(),
            types: None,
            ownership,
            again: None,
            original_ns_by_symbol,
            enum_variants,
            conc_functions: Vec::new(),
            scoped_chans: Vec::new(),
        }
    }

    // ── Context save/restore ──────────────────────────────────────────────────

    pub fn save_context(&mut self) -> FnContext {
        FnContext {
            lines: std::mem::take(&mut self.lines),
            entry_allocas: std::mem::take(&mut self.entry_allocas),
            fn_name: self.current_fn_name.clone(),
            ret_ty: self.current_fn_ret_ty.clone(),
            locals: std::mem::take(&mut self.locals),
            locals_type: std::mem::take(&mut self.locals_type),
            mutable_vars: std::mem::take(&mut self.mutable_vars),
            next_tmp: self.next_tmp,
            scoped_chans: std::mem::take(&mut self.scoped_chans),
        }
    }

    pub fn restore_context(&mut self, ctx: FnContext) {
        self.lines = ctx.lines;
        self.entry_allocas = ctx.entry_allocas;
        self.current_fn_name = ctx.fn_name;
        self.current_fn_ret_ty = ctx.ret_ty;
        self.locals = ctx.locals;
        self.locals_type = ctx.locals_type;
        self.mutable_vars = ctx.mutable_vars;
        self.next_tmp = ctx.next_tmp;
        self.scoped_chans = ctx.scoped_chans;
    }

    pub fn reset_for_function(&mut self, name: &str, ret_ty: &str) {
        self.lines.clear();
        self.entry_allocas.clear();
        self.locals.clear();
        self.locals_type.clear();
        self.mutable_vars.clear();
        self.next_tmp = 0;
        self.current_fn_ret_ty = ret_ty.to_string();
        self.current_fn_name = Some(name.to_string());
        self.scoped_chans.clear();
    }

    // ── Low-level emitters ────────────────────────────────────────────────────

    pub fn emit(&mut self, line: String) {
        self.lines.push(line);
    }

    pub fn tmp(&mut self) -> String {
        let n = self.next_tmp;
        self.next_tmp += 1;
        format!("%t{}", n)
    }

    pub fn label(&mut self, prefix: &str) -> String {
        let n = self.next_label;
        self.next_label += 1;
        format!("{}_{}", prefix, n)
    }

    pub fn annotate_span(&mut self, span: &Span) {
        if *span != Span::default() {
            self.emit(format!(
                "  ; span {}..{} @ {}:{}",
                span.start, span.end, span.line, span.col
            ));
        }
    }

    /// Emit an alloca into the entry block regardless of the current basic block.
    pub fn emit_alloca(&mut self, tmp: &str, ty: &str) {
        let ty = if ty == "void" { "i32" } else { ty };
        self.entry_allocas
            .push(format!("  {} = alloca {}", tmp, ty));
    }

    /// Splice hoisted entry_allocas in right after the "entry:" label line.
    pub fn finish_function_ir(&mut self) -> String {
        let mut all = Vec::with_capacity(self.lines.len() + self.entry_allocas.len());
        if let Some(first) = self.lines.first() {
            all.push(first.clone());
        }
        all.extend(self.entry_allocas.drain(..));
        if self.lines.len() > 1 {
            all.extend(self.lines[1..].iter().cloned());
        }
        all.join("\n")
    }

    /// The task's memory: a parameter of every function.
    pub fn emit_task_load(&mut self) -> String {
        "%task".to_string()
    }

    // ── Captured variable analysis ────────────────────────────────────────────

    pub fn collect_captured_vars(&self, block: &Block) -> Vec<String> {
        // Functions are called by symbol and variants are built in place.
        let mut captured = free_names(block);
        captured.retain(|name| {
            !self.reg.func_sigs.contains_key(name)
                && !self.reg.extern_fns.contains(name)
                && !self.enum_variants.contains_key(name)
        });
        captured
    }

    // ── Enum name resolution ─────────────────────────────────────────────────────
    // Uses enum_variants to look up the enum name from a variant name.
    // Falls back to the variant name if not found (for simple non-generic enums).

    pub fn enum_name_for_variant(&self, variant: &str) -> String {
        self.enum_variants
            .get(variant)
            .map(|(enum_name, _, _)| enum_name.clone())
            .unwrap_or_else(|| variant.to_string())
    }
    pub fn struct_field_info(&self, struct_name: &str, field_name: &str) -> (usize, String) {
        self.reg.struct_field_info(struct_name, field_name)
    }
    pub fn method_symbol_for_call(&self, base_ty: &str, method: &str) -> Option<String> {
        self.reg.method_symbol_for_call(base_ty, method)
    }

    pub fn expr_llvm_type(&mut self, expr: &Expression) -> String {
        // Locals (most specific)
        if let ExpressionKind::Identifier(id) = &expr.node {
            if let Some(ty) = self.locals_type.get(&id.name) {
                return ty.clone();
            }
        }
        // The declared type: functions that return through a pointer are special.
        if let ExpressionKind::Call { func, .. } = &expr.node {
            if let ExpressionKind::Identifier(id) = &func.node {
                if id.name == "chan" {
                    return CHAN_TY.to_string();
                }
                if let Some((ret_ty, c_param_types)) = self.reg.func_sigs.get(&id.name).cloned() {
                    if self.reg.out_result_funcs.contains(&id.name) {
                        if let Some(last) = c_param_types.last() {
                            return last.trim_end_matches('*').to_string();
                        }
                    }
                    return ret_ty;
                }
            }
            if let ExpressionKind::FieldAccess { base, field } = &func.node {
                let base_ty = self.expr_llvm_type(base);
                let local_name = self.method_symbol(base, &base_ty, &field.name).unwrap_or_default();
                let rt_name = local_name.replacen("__ty_method__", "__ty_rt__", 1);
                if let Some((ret_ty, _)) = self
                    .reg
                    .func_sigs
                    .get(&local_name)
                    .cloned()
                    .or_else(|| self.reg.func_sigs.get(&rt_name).cloned())
                {
                    if self.reg.out_result_funcs.contains(&local_name)
                        || self.reg.out_result_funcs.contains(&rt_name)
                    {
                        // Out-pointer convention (e.g. Result<T,E>-returning
                        // methods): the real Typhoon-visible type isn't the
                        // declared C return type, same handling as the
                        // free-function branch above would give it.
                    } else {
                        return ret_ty;
                    }
                }
            }
        }
        // Cast: always return the target type, ignoring any inference
        // (type checker may store the inner type causing wrong width here).
        if let ExpressionKind::Cast { target_type, .. } = &expr.node {
            return self.lower_type(target_type);
        }
        if let Some(ty) = self.actual_inferred_type(expr) {
            return self.lower_infer_type(&ty);
        }
        match &expr.node {
            ExpressionKind::StructInit { name, .. }
                if self.reg.opaque_structs.contains(&name.name) =>
            {
                format!("%struct.{}*", name.name)
            }
            ExpressionKind::StructInit { name, .. } => format!("%struct.{}", name.name),
            ExpressionKind::MergeExpression { base, .. } => base
                .as_ref()
                .map(|b| self.expr_llvm_type(b))
                .unwrap_or_else(|| "%struct.?".to_string()),
            ExpressionKind::FieldAccess { base, field } => {
                let base_ty = self.expr_llvm_type(base);
                let struct_name = base_ty.trim_start_matches("%struct.").to_string();
                self.struct_field_info(&struct_name, &field.name).1
            }
            ExpressionKind::Call { func, .. } => {
                if let ExpressionKind::FieldAccess { base, field } = &func.node {
                    let base_ty = self.expr_llvm_type(base);
                    if base_ty == "%struct.TyArray*" {
                        match field.name.as_str() {
                            "len" => return "i32".to_string(),
                            _ => {}
                        }
                    }
                    if let Some(sym) = self.method_symbol_for_call(&base_ty, &field.name) {
                        return self
                            .reg
                            .func_sigs
                            .get(&sym)
                            .map(|(r, _)| r.clone())
                            .unwrap_or_else(|| "i32".to_string());
                    }
                } else if let ExpressionKind::Identifier(id) = &func.node {
                    if id.name == "chan" {
                        return CHAN_TY.to_string();
                    }
                    if let Some((_, c_param_types)) = self.reg.func_sigs.get(&id.name).cloned() {
                        if self.reg.out_result_funcs.contains(&id.name) {
                            // C ABI holds the Result via trailing pointer.
                            // Return the pointed-to struct type so the value
                            // loaded out of the alloca has the right LLVM type.
                            if let Some(last) = c_param_types.last() {
                                return last.trim_end_matches('*').to_string();
                            }
                        }
                        if let Some((r, _)) = self.reg.func_sigs.get(&id.name) {
                            return r.clone();
                        }
                        return "i32".to_string();
                    }
                    return "i32".to_string();
                }
                "i32".to_string()
            }
            ExpressionKind::Block(b) => b
                .trailing_expression
                .as_ref()
                .map(|e| self.expr_llvm_type(e))
                .unwrap_or_else(|| "void".to_string()),
            ExpressionKind::TryOperator { expr } => self.expr_llvm_type(expr),
            _ => "i32".to_string(),
        }
    }

    // ── Type inference helpers ─────────────────────────────────────────────────────

    /// Get the inferred type for an expression from the type checker's map.
    /// Methods are named after the type as the program writes it.
    pub fn method_symbol(&self, base: &Expression, base_ty: &str, method: &str) -> Option<String> {
        match self.inferred_expr_type(base) {
            Some(InferType::Con(name) | InferType::App(name, _)) => Some(format!("__ty_method__{}__{}", name, method)),
            _ => self.reg.method_symbol_for_call(base_ty, method),
        }
    }

    pub fn inferred_expr_type(&self, expr: &Expression) -> Option<&InferType> {
        // SAFETY: types map lives longer than this builder call.
        let types = unsafe { &*self.types? };
        types.get(&expr.id)
    }

    /// Get the inferred type for an expression, preferring actual_inferred_type
    /// which handles casts and other adjustments.
    pub fn actual_inferred_type(&mut self, expr: &Expression) -> Option<InferType> {
        if let ExpressionKind::Cast { target_type, .. } = &expr.node {
            // For casts, return the target type as the inferred type
            let ty_name = target_type.node.name.clone();
            if target_type.node.generic_args.is_empty() {
                return Some(InferType::Con(ty_name));
            } else {
                let args: Vec<InferType> = target_type.node.generic_args
                    .iter()
                    .map(|a| InferType::Con(a.node.name.clone()))
                    .collect();
                return Some(InferType::App(ty_name, args));
            }
        }
        self.inferred_expr_type(expr).cloned()
    }

    /// Lower an InferType to an LLVM type string.
    pub fn lower_infer_type(&mut self, ty: &InferType) -> String {
        self.reg.lower_infer_type(ty)
    }

    /// Ensure enum layout for an inferred type (e.g., Option<T>, Result<T,E>).
    pub fn ensure_enum_layout_for_infer(&mut self, ty: &InferType) {
        let InferType::App(name, args) = ty else {
            return;
        };
        let Some(def) = self.reg.enum_defs.get(name).cloned() else {
            return;
        };
        if def.gen_params.len() != args.len() {
            return;
        }

        let llvm_args: Vec<String> = args.iter().map(|a| self.lower_infer_type(a)).collect();

        let opaque_structs = self.reg.opaque_structs.clone();
        let mut lower_payload =
            |payload: &EnumVariantPayloadKind, subst: &HashMap<String, String>| -> Option<String> {
                TypeRegistry::lower_enum_payload(payload, subst, &opaque_structs)
            };

        self.reg
            .ensure_enum_layout(&def, &llvm_args, &|_, _| String::new(), &mut lower_payload);
    }

    /// Ensure enum layout for an AST Type node.
    pub fn ensure_enum_layout_for_type(&mut self, ty: &Type) {
        let name = ty.node.name.as_str();
        let Some(def) = self.reg.enum_defs.get(name).cloned() else {
            return;
        };
        if def.gen_params.len() != ty.node.generic_args.len() {
            return;
        }
        let llvm_args: Vec<String> = ty
            .node
            .generic_args
            .iter()
            .map(|a| TypeRegistry::lower_type_with_opaque_structs(a, &self.reg.opaque_structs))
            .collect();
        let opaque_structs = self.reg.opaque_structs.clone();
        let mut lower_payload =
            |payload: &EnumVariantPayloadKind, subst: &HashMap<String, String>| -> Option<String> {
                TypeRegistry::lower_enum_payload(payload, subst, &opaque_structs)
            };
        self.reg
            .ensure_enum_layout(&def, &llvm_args, &|_, _| String::new(), &mut lower_payload);
    }

    /// Scan a declaration for ADTs (enums) that need layout emission.
    pub fn scan_decl_for_adts(&mut self, decl: &Declaration) {
        self.reg.scan_decl_for_adts(decl);
    }

    /// Ensure ADT layout for all types in an InferType.
    pub fn ensure_adt_for_infertype(&mut self, ty: &InferType) {
        self.reg.ensure_adt_for_infertype(ty);
    }

    // ── String literal emission ──────────────────────────────────────────────────

    pub fn emit_string(&mut self, s: &str) -> String {
        let (global, n) = if let Some(v) = self.reg.string_pool.get(s).cloned() {
            v
        } else {
            let id = self.reg.string_pool.len();
            let global = format!("@.str.{}", id);
            let bytes = s.as_bytes();
            let n = bytes.len() + 1;
            self.reg.extra_preamble.push(format!(
                "{} = private unnamed_addr constant [{} x i8] c\"{}\\00\"",
                global,
                n,
                crate::codegen::llvm_escape(bytes)
            ));
            let pair = (global.clone(), n);
            self.reg.string_pool.insert(s.to_string(), pair.clone());
            pair
        };
        let len = n - 1;

        let ptr_tmp = self.tmp();
        self.emit(format!(
            "  {} = getelementptr inbounds [{} x i8], [{} x i8]* {}, i32 0, i32 0",
            ptr_tmp, n, n, global
        ));

        let tv = self.emit_task_load();
        let raw = self.tmp();
        self.emit(format!(
            "  {} = call i8* @slab_alloc(i8* {}, i32 1)",
            raw, tv
        ));
        let str_val = self.tmp();
        self.emit(format!(
            "  {} = bitcast i8* {} to %struct.Str*",
            str_val, raw
        ));
        let ptr_field = self.tmp();
        self.emit(format!(
            "  {} = getelementptr inbounds %struct.Str, %struct.Str* {}, i32 0, i32 0",
            ptr_field, str_val
        ));
        self.emit(format!("  store i8* {}, i8** {}", ptr_tmp, ptr_field));
        let len_field = self.tmp();
        self.emit(format!(
            "  {} = getelementptr inbounds %struct.Str, %struct.Str* {}, i32 0, i32 1",
            len_field, str_val
        ));
        self.emit(format!("  store i32 {}, i32* {}", len, len_field));

        str_val
    }

    // ── Type lowering helpers ────────────────────────────────────────────────────

    pub fn lower_type(&self, ty: &Type) -> String {
        self.reg.lower_type(ty, &self.reg.opaque_structs)
    }

    /// Get the array element type from an inferred Array type.
    pub fn array_elem_type_from_infertype(&mut self, ty: &InferType) -> Option<String> {
        if let InferType::App(name, args) = ty {
            if name == "Array" && args.len() == 1 {
                return Some(held(self.lower_infer_type(&args[0])));
            }
        }
        None
    }

    /// Check if a return type needs the out-result ABI (size > 8 bytes).
    pub fn needs_out_result_abi(return_type: &Option<Type>) -> bool {
        TypeRegistry::needs_out_result_abi(return_type)
    }

    /// Get the zero value for a given LLVM type.
    pub fn zero_value(&self, ty: &str) -> String {
        self.reg.zero_value(ty)
    }

    /// Get the sizeof for an LLVM type.
    pub fn llvm_const_sizeof(&self, ty: &str) -> i64 {
        self.reg.llvm_const_sizeof(ty)
    }

    /// Get the alignof for an LLVM type.
    pub fn llvm_const_alignof(&self, ty: &str) -> i64 {
        self.reg.llvm_const_alignof(ty)
    }

    /// The value of `expr`, widened to the type of the place it goes to.
    pub fn emit_as(&mut self, expr: &Expression, ty: &str) -> String {
        let val = self.emit_expr(expr);
        let val_ty = self.expr_llvm_type(expr);
        self.emit_widen(&val, &val_ty, ty)
    }

    /// The wider of two number types.
    pub fn wider_llvm_type(a: String, b: String) -> String {
        let rank = |ty: &str| {
            ["i8", "i16", "i32", "i64", "half", "float", "double"].iter().position(|t| *t == ty)
        };
        if rank(&b) > rank(&a) { b } else { a }
    }

    /// Widen a value from actual_ty to expected_ty.
    pub fn emit_widen(&mut self, val: &str, actual_ty: &str, expected_ty: &str) -> String {
        if actual_ty == expected_ty {
            return val.to_string();
        }
        if actual_ty == "void" {
            return "0".to_string(); // nobody reads it: see `held`
        }
        if expected_ty.ends_with('*') && matches!(actual_ty, "i1" | "i8" | "i16" | "i32" | "i64") {
            if val == "0" {
                return "null".to_string();
            }
        }
        let int_rank = |t: &str| -> Option<u8> {
            match t {
                "i8" => Some(0),
                "i16" => Some(1),
                "i32" => Some(2),
                "i64" => Some(3),
                _ => None,
            }
        };
        let float_rank = |t: &str| -> Option<u8> {
            match t {
                "half" => Some(0),
                "float" => Some(1),
                "double" => Some(2),
                _ => None,
            }
        };
        if let (Some(a), Some(e)) = (int_rank(actual_ty), int_rank(expected_ty)) {
            if a < e {
                // A literal is already exact in the wider type; going through
                // i32 would cut it to 32 bits.
                if val.parse::<i64>().is_ok() {
                    return val.to_string();
                }
                let tmp = self.tmp();
                self.emit(format!(
                    "  {} = sext {} {} to {}",
                    tmp, actual_ty, val, expected_ty
                ));
                return tmp;
            }
        }
        if let (Some(a), Some(e)) = (float_rank(actual_ty), float_rank(expected_ty)) {
            if a < e {
                let tmp = self.tmp();
                self.emit(format!(
                    "  {} = fpext {} {} to {}",
                    tmp, actual_ty, val, expected_ty
                ));
                return tmp;
            }
        }
        val.to_string()
    }

    // Pattern methods are defined in pattern.rs module
}

/// Entry point - lower a whole module to IR
impl<'a> IrBuilder<'a> {
    pub fn lower_module(
        module: &Module,
        types: &HashMap<NodeId, InferType>,
        specializations: &HashMap<(String, Vec<InferType>), String>,
        ownership: &'a Ownership,
        original_ns_by_symbol: &HashMap<String, String>,
        enum_variants: &'a HashMap<String, (String, Vec<TypeVarId>, Option<InferType>)>,
    ) -> IrModule {
        let mut b = IrBuilder::new(ownership, original_ns_by_symbol, enum_variants);
        b.types = Some(types as *const _);
        b.collect_types(module);

    let mut all_functions: Vec<IrFunction> = module
        .declarations
        .iter()
        .filter_map(|decl| {
            let DeclarationKind::Function {
                name,
                return_type,
                body,
                params,
                generics,
                ..
            } = &decl.node
            else {
                return None;
            };
            if !generics.is_empty() {
                return None;
            }

            let ret_ty = return_type
                .as_ref()
                .map(|ty| b.lower_type(ty))
                .unwrap_or_else(|| "void".to_string());

            if is_main(&name.name) {
                // An Int32 main returns the exit code; anything else exits 0.
                let has_exit_code = ret_ty == "i32";
                let body_ret = if has_exit_code { "i32" } else { "void" };
                let body_ir = b.emit_main_body(params, body, body_ret);
                b.conc_functions.push(IrFunction {
                    name: "__ty_main_body".to_string(),
                    body: body_ir,
                    ret_type: body_ret.to_string(),
                    params: vec![
                        ("task".to_string(), "i8*".to_string()),
                        ("arg".to_string(), "i8*".to_string()),
                    ],
                    annotations: vec![],
                });
                b.conc_functions.push(IrFunction {
                    name: "__ty_main_entry".to_string(),
                    body: IrBuilder::emit_main_entry(has_exit_code),
                    ret_type: "void".to_string(),
                    params: vec![
                        ("task".to_string(), "i8*".to_string()),
                        ("arg".to_string(), "i8*".to_string()),
                    ],
                    annotations: vec![],
                });
                Some(IrFunction {
                    name: "main".to_string(),
                    body: b.emit_bootstrap_main(),
                    ret_type: "i32".to_string(),
                    params: vec![],
                    annotations: vec![],
                })
            } else {
                let body_ir = b.emit_function(name, params, &ret_ty, body);
                let mut param_list: Vec<(String, String)> = params
                    .iter()
                    .map(|p| (format!("p.{}", p.name.name), held(b.lower_type(&p.type_annotation))))
                    .collect();
                param_list.insert(0, ("task".to_string(), "i8*".to_string()));
                let annotations = build_fn_annotations(
                    annotation_ns_for_symbol(
                        module.name.as_deref().unwrap_or(""),
                        &name.name,
                        b.original_ns_by_symbol,
                    ),
                    &name.name,
                    params,
                    return_type.as_ref(),
                );
                Some(IrFunction {
                    name: link_symbol_name(&name.name),
                    body: body_ir,
                    ret_type: ret_ty,
                    params: param_list,
                    annotations,
                })
            }
        })
        .collect();

    for ((_func_name, _concrete_types), spec_name) in specializations {
        let func_name = _func_name.clone();
        if let Some(decl) = module.declarations.iter().find(|d| {
            matches!(&d.node, DeclarationKind::Function { name, .. } if name.name == func_name)
        }) {
            if let DeclarationKind::Function { name, params, body, return_type, .. } = &decl.node {
                let ret_ty = return_type.as_ref()
                    .map(|ty| b.lower_type(ty,))
                    .unwrap_or_else(|| "void".to_string());
                let body_ir = b.emit_function(name, params, &ret_ty, body);
                let mut param_list: Vec<(String, String)> = params.iter()
                    .map(|p| (format!("p.{}", p.name.name), held(b.lower_type(&p.type_annotation))))
                    .collect();
                param_list.insert(0, ("task".to_string(), "i8*".to_string()));
                let annotations = build_fn_annotations(
                        annotation_ns_for_symbol(
                            module.name.as_deref().unwrap_or(""),
                            name.name.as_str(),
                            b.original_ns_by_symbol,
                        ),
                        name.name.as_str(),
                        params,
                        return_type.as_ref(),
                    );
                all_functions.push(IrFunction {
                    name: spec_name.clone(), body: body_ir, ret_type: ret_ty, params: param_list,
                    annotations,
                });
            }
        }
    }

    b.free_on_return(&mut all_functions);
    all_functions.extend(b.conc_functions.drain(..));
    let effects = Effects::of(all_functions.iter());
    drop_idle_rounds(&mut all_functions, &effects);
    put_small_into_loops(&mut all_functions, &effects);
    IrModule {
        functions: all_functions,
        preamble: b.reg.preamble(),
    }
}

    /// Emit the coroutine that runs the user's `main` and then ends the program.
    fn emit_main_entry(has_exit_code: bool) -> String {
        if has_exit_code {
            "entry:\n  \
               %code = call i32 @__ty_main_body(i8* %task, i8* %arg)\n  \
               call void @ty_program_end(i32 %code)\n  \
               unreachable"
        } else {
            "entry:\n  call void @__ty_main_body(i8* %task, i8* %arg)\n  call void @ty_program_end(i32 0)\n  unreachable"
        }
        .to_string()
    }

    /// Emit the user's `main` body as `__ty_main_body(task: i8*, arg: i8*)`,
    /// which ignores `arg`.  Scheduler init is NOT emitted here — the thin
    /// bootstrap `main()` owns that.
    pub fn emit_main_body(&mut self, params: &[Parameter], body: &Block, ret_ty: &str) -> String {
        self.reset_for_function("__ty_main_body", ret_ty);
        self.emit("entry:".to_string());
        self.emit_safepoint();
        // Bind task and arg params (arg is unused but must be accepted).
        self.emit_hidden_param("arg");

        // User params (main normally has none, but handle them anyway).
        for param in params {
            let ty = held(self.lower_type(&param.type_annotation));
            let slot = self.tmp();
            self.emit_alloca(&slot, &ty);
            if let Some(factory) = self.reg.default_factories.get(&ty).cloned() {
                let v = self.tmp();
                let args = self
                    .reg
                    .func_sigs
                    .get(&factory)
                    .filter(|(_, params)| params.is_empty())
                    .map_or("i8* %task", |_| "");
                self.emit(format!("  {} = call {} @{}({})", v, ty, factory, args));
                self.emit(format!("  store {} {}, {}* {}", ty, v, ty, slot));
            } else {
                let z = self.zero_value(&ty);
                self.emit(format!("  store {} {}, {}* {}", ty, z, ty, slot));
            }
            self.locals.insert(param.name.name.clone(), slot.clone());
            self.locals_type.insert(param.name.name.clone(), ty);
        }
        self.emit_body(body, ret_ty);

        self.finish_function_ir()
    }

    /// Emit the thin C-style `main()` that:
    ///   1. initialises the arena, scheduler, and I/O subsystem
    ///   2. spawns `__ty_main_entry` as a coroutine (Go-style: main IS a goroutine)
    ///   3. runs the scheduler, until `__ty_main_entry` ends the program
    pub fn emit_bootstrap_main(&mut self) -> String {
        vec![
            "entry:".to_string(),
            // Arena + scheduler + I/O + Net init
            "  %arena = call i8* @slab_arena_new()".to_string(),
            "  call void @ty_sched_init()".to_string(),
            "  call void @ty_net_init()".to_string(),
            // Cast __ty_main_entry to i8* function pointer and spawn it
            "  %main_fn = bitcast void(i8*, i8*)* @__ty_main_entry to i8*".to_string(),
            "  call i8* @ty_spawn(i8* %arena, i8* %main_fn, i8* null)".to_string(),
            "  call void @ty_sched_run()".to_string(),
            "  unreachable".to_string(),
        ]
        .join("\n")
    }
}
