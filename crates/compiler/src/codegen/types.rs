//! Type lowering and enum layout management
//!
//! Handles AST-to-LLVM type lowering, enum layout computation, and type utilities.

use crate::ast::*;
use crate::codegen::typeregistry::{held, TypeRegistry, EnumDef, EnumVariantDef, STACK_PROBE};
use crate::codegen::ir_builder::IrBuilder;
use crate::codegen::{is_no_task_intrinsic, ty_type_name, annotation_ns_for_decl, annotation_ns_for_symbol};

/// What a program does to its arrays and texts all the time. `alwaysinline` works without
/// optimisation too. Each calls the runtime only if the array is shared or full, or has
/// no such element. The fields are those of TyArray, Buf and TyRounds in ty_mem.h, and the
/// first ones of SlabArena in ty_mem.c.
///
/// A value that is used after a branch goes through the stack, and a processor that
/// learns late where a write goes can run the rounds of a loop one by one, 4 times
/// slower. So `push` writes the length first of all, before its branch, two conditions are made one (`and` becomes two branches), and `var` is
/// written only after a copy.
const ARRAY_FNS: &str = r#"define void @array.share(%struct.TyArray* %arr) ${
  %shared.at = getelementptr inbounds %struct.TyArray, %struct.TyArray* %arr, i32 0, i32 5
  store atomic i32 1, i32* %shared.at monotonic, align 4
  ret void
}
define i1 @arena.reached(i8* %task, i8* %place, i64 %word) ${
  %arena = bitcast i8* %task to i64*
  %page.at = getelementptr i64, i64* %arena, i64 1
  %page = load i64, i64* %page.at
  %grown.at = getelementptr i64, i64* %arena, i64 2
  %grown = load i64, i64* %grown.at
  %page.ptr = inttoptr i64 %page to i64*
  %end.at = getelementptr i64, i64* %page.ptr, i64 1
  %end = load i64, i64* %end.at
  %in.page = sub i64 %end, %page
  %used = add i64 %in.page, %grown
  %words = bitcast i8* %place to i64*
  %limit.at = getelementptr i64, i64* %words, i64 %word
  %limit = load i64, i64* %limit.at
  %full = icmp uge i64 %used, %limit
  ret i1 %full
}
define i1 @rounds.full(i8* %task, i8* %rounds) ${
  %full = call i1 @arena.reached(i8* %task, i8* %rounds, i64 5)
  ret i1 %full
}
define i1 @call.wanted(i8* %task) ${
  %wanted = call i1 @arena.reached(i8* %task, i8* %task, i64 3)
  ret i1 %wanted
}
define void @buf.push_byte(i8* %task, %struct.Buf* %buf, i8 %c) ${
  %words = bitcast %struct.Buf* %buf to i64*
  %len.at = getelementptr i64, i64* %words, i64 1
  %len = load i64, i64* %len.at
  %cap.at = getelementptr i64, i64* %words, i64 2
  %cap = load i64, i64* %cap.at
  %needs = add i64 %len, 2
  %fits = icmp sle i64 %needs, %cap
  br i1 %fits, label %add, label %slow
add:
  %data.at = bitcast %struct.Buf* %buf to i8**
  %data = load i8*, i8** %data.at
  %words2 = bitcast %struct.Buf* %buf to i64*
  %len.at2 = getelementptr i64, i64* %words2, i64 1
  %at = load i64, i64* %len.at2
  %place = getelementptr i8, i8* %data, i64 %at
  store i8 %c, i8* %place
  %more = add i64 %at, 1
  store i64 %more, i64* %len.at2
  %end = getelementptr i8, i8* %data, i64 %more
  store i8 0, i8* %end
  ret void
slow:
  call void @ty_buf_push_byte(i8* %task, %struct.Buf* %buf, i8 %c)
  ret void
}
define i8* @array.elem(%struct.TyArray* %arr, i64 %i) ${
  %data.at = getelementptr inbounds %struct.TyArray, %struct.TyArray* %arr, i32 0, i32 0
  %data = load i8*, i8** %data.at
  %size.at = getelementptr inbounds %struct.TyArray, %struct.TyArray* %arr, i32 0, i32 3
  %size = load i64, i64* %size.at
  %offset = mul i64 %i, %size
  %elem = getelementptr i8, i8* %data, i64 %offset
  ret i8* %elem
}
define i8* @array.get_ptr(%struct.TyArray* %arr, i64 %i) ${
  %len.at = getelementptr inbounds %struct.TyArray, %struct.TyArray* %arr, i32 0, i32 1
  %len = load i64, i64* %len.at
  %elem = call i8* @array.elem(%struct.TyArray* %arr, i64 %i)
  %ok = icmp ult i64 %i, %len
  %found = select i1 %ok, i8* %elem, i8* null
  ret i8* %found
}
define i8* @array.at(%struct.TyArray* %arr, i64 %i) ${
  %elem = call i8* @array.get_ptr(%struct.TyArray* %arr, i64 %i)
  %ok = icmp ne i8* %elem, null
  br i1 %ok, label %in, label %out
in:
  ret i8* %elem
out:
  %never = call i8* @ty_array_at(%struct.TyArray* %arr, i64 %i)
  ret i8* %never
}
define i8* @array.slot(i8* %task, %struct.TyArray** %var, i64 %i) ${
  %arr = load %struct.TyArray*, %struct.TyArray** %var
  %len.at = getelementptr inbounds %struct.TyArray, %struct.TyArray* %arr, i32 0, i32 1
  %len = load i64, i64* %len.at
  %shared.at = getelementptr inbounds %struct.TyArray, %struct.TyArray* %arr, i32 0, i32 5
  %shared = load atomic i32, i32* %shared.at monotonic, align 4
  %mine = icmp eq i32 %shared, 0
  %usable = select i1 %mine, i64 %len, i64 0
  %ok = icmp ult i64 %i, %usable
  br i1 %ok, label %in, label %slow
slow:
  %old = load %struct.TyArray*, %struct.TyArray** %var
  %own = call %struct.TyArray* @ty_array_own(i8* %task, %struct.TyArray* %old)
  store %struct.TyArray* %own, %struct.TyArray** %var
  %checked = call i8* @ty_array_at(%struct.TyArray* %own, i64 %i)
  br label %in
in:
  %now = load %struct.TyArray*, %struct.TyArray** %var
  %elem = call i8* @array.elem(%struct.TyArray* %now, i64 %i)
  ret i8* %elem
}
define i8* @array.push(i8* %task, %struct.TyArray** %var) ${
  %arr = load %struct.TyArray*, %struct.TyArray** %var
  %len.at = getelementptr inbounds %struct.TyArray, %struct.TyArray* %arr, i32 0, i32 1
  %len = load i64, i64* %len.at
  %cap.at = getelementptr inbounds %struct.TyArray, %struct.TyArray* %arr, i32 0, i32 2
  %cap = load i64, i64* %cap.at
  %shared.at = getelementptr inbounds %struct.TyArray, %struct.TyArray* %arr, i32 0, i32 5
  %shared = load atomic i32, i32* %shared.at monotonic, align 4
  %mine = icmp eq i32 %shared, 0
  %usable = select i1 %mine, i64 %cap, i64 0
  %ok = icmp slt i64 %len, %usable
  %one = zext i1 %ok to i64
  %more = add i64 %len, %one
  store i64 %more, i64* %len.at
  %elem = call i8* @array.elem(%struct.TyArray* %arr, i64 %len)
  br i1 %ok, label %add, label %slow
add:
  ret i8* %elem
slow:
  %old = load %struct.TyArray*, %struct.TyArray** %var
  %own = call %struct.TyArray* @ty_array_own(i8* %task, %struct.TyArray* %old)
  store %struct.TyArray* %own, %struct.TyArray** %var
  %new = call i8* @ty_array_push(i8* %task, %struct.TyArray* %own)
  ret i8* %new
}"#;

impl<'a> IrBuilder<'a> {
    // ── Type collection ───────────────────────────────────────────────────────

    pub fn collect_types(&mut self, module: &Module) {
        self.reg = TypeRegistry::new();
        self.adt_structs.clear();

        self.reg.push_type_decl(
            "TyArray",
            "%struct.TyArray = type { i8*, i64, i64, i64, i64, i32 }".to_string(),
        );

        self.reg
            .push_type_decl("Str", "%struct.Str = type { i8*, i32 }".to_string());

        self.reg
            .push_type_decl("Chan", "%struct.Chan = type { i8 }".to_string());

        self.collect_enum_defs(module);
        self.register_module_sigs(module);
        self.register_runtime_decls();

        for decl in &module.declarations {
            self.scan_decl_for_adts(decl);
        }
        if let Some(ptr) = self.types {
            let types = unsafe { &*ptr };
            for ty in types.values() {
                self.ensure_adt_for_infertype(ty);
            }
        }
    }

    fn collect_enum_defs(&mut self, module: &Module) {
        for decl in &module.declarations {
            if let DeclarationKind::Enum {
                name,
                generics,
                variants,
            } = &decl.node
            {
                let gen_params = generics.iter().map(|g| g.node.name.name.clone()).collect();
                let variants = variants
                    .iter()
                    .map(|v| EnumVariantDef {
                        name: v.node.name.name.clone(),
                        payload: v.node.payload.as_ref().map(|p| p.node.clone()),
                    })
                    .collect();
                self.reg.enum_defs.insert(
                    name.name.clone(),
                    EnumDef {
                        name: name.name.clone(),
                        gen_params,
                        variants,
                    },
                );
            }
        }
    }

    fn register_runtime_decls(&mut self) {
        let decls = [
            "declare void @ty_sched_init     ()",
            "declare void @ty_sched_run      ()",
            "declare void @ty_program_end    (i32)",
            "declare i8*  @ty_spawn          (i8*, i8*, i8*)",
            "declare i8*  @ty_spawn_closure  (i8*, i8*, i8*, i64, void (i8*, i8*)*)",
            "declare void @ty_yield          ()",
            "declare void @ty_safepoint      ()",
            "declare %struct.Chan* @ty_chan_new_in (i8*, i64, i64)",
            "declare i32  @ty_chan_send      (i8*, %struct.Chan*, i8*)",
            "declare i32  @ty_chan_recv      (i8*, %struct.Chan*, i8*)",
            "declare i32  @ty_chan_try_send  (i8*, %struct.Chan*, i8*)",
            "declare i32  @ty_chan_try_recv  (i8*, %struct.Chan*, i8*)",
            "declare i32  @ty_chan_select    (i8*, %struct.Chan**, i32, i32)",
            "declare void @ty_chan_close     (%struct.Chan*)",
            "declare i32  @ty_chan_send_copy     (i8*, %struct.Chan*, i8*, void (i8*, i8*)*)",
            "declare i32  @ty_chan_recv_copy     (i8*, %struct.Chan*, i8*, void (i8*, i8*)*)",
            "declare i32  @ty_chan_try_send_copy (i8*, %struct.Chan*, i8*, void (i8*, i8*)*)",
            "declare i32  @ty_chan_try_recv_copy (i8*, %struct.Chan*, i8*, void (i8*, i8*)*)",
            "declare void @ty_rounds_enter      (i8*, i8*)",
            "declare void @ty_call_enter        (i8*, i8*)",
            "declare i32  @ty_call_full         (i8*, i8*)",
            "declare void @ty_call_free_end     (i8*, i8*)",
            "@ty_preempt_tick = external global i32",
            "declare void @ty_rounds_free_begin (i8*, i8*)",
            "declare void @ty_rounds_free_end   (i8*, i8*)",
            "declare void @ty_copy_str       (i8*, i8*)",
            "declare void @ty_copy_buf       (i8*, i8*)",
            "declare void @ty_copy_array     (i8*, i8*)",
            "declare void @ty_copy_chan      (i8*, i8*)",
            "declare void @ty_copy_handle    (i8*, i8*)",
            "declare void @ty_chan_drop      (i8*, %struct.Chan*)",
            "declare %struct.TyArray* @ty_array_from_fixed (i8*, i8*, i64, i64, i64, void (i8*, i8*)*)",
            "declare i8*              @ty_array_push       (i8*, %struct.TyArray*)",
            "declare %struct.TyArray* @ty_array_copy       (i8*, %struct.TyArray*)",
            "declare %struct.TyArray* @ty_array_slice      (i8*, %struct.TyArray*, i64, i64)",
            "declare %struct.TyArray* @ty_array_own        (i8*, %struct.TyArray*)",
            "declare void             @ty_array_extend     (i8*, %struct.TyArray*, %struct.TyArray*)",
            "declare i8*              @ty_array_at         (%struct.TyArray*, i64)",
            "declare i32  @ty_str_eq       (%struct.Str*, %struct.Str*)",
            "declare %struct.Str* @ty_str_join  (i8*, %struct.Str*, %struct.Str*)",
            "declare void @ty_buf_push_str  (i8*, %struct.Buf*, %struct.Str*)",
            "declare void @ty_buf_push_byte (i8*, %struct.Buf*, i8)",
            "declare void @ty_buf_push_int  (i8*, %struct.Buf*, i64)",
            "declare void @ty_buf_push_bool (i8*, %struct.Buf*, i32)",
            "declare void @ty_buf_push_float(i8*, %struct.Buf*, double, i32)",
            "declare i8*  @slab_arena_new  ()",
            "declare i8*  @slab_alloc      (i8* %task, i32 %size_class)",
            "declare i8*  @slab_alloc_sized(i8* %task, i64 %size)",
            "declare void @ty_net_init              ()",
            "declare i64  @ty_sys_write (i32 %fd, i8* %buf, i64 %len)",
            "declare i64  @ty_sys_read  (i32 %fd, i8* %buf, i64 %len)",
        ];
        for d in decls {
            let sym = d
                .split('@')
                .nth(1)
                .and_then(|s| s.split('(').next())
                .unwrap_or(d)
                .trim()
                .to_string();
            self.reg.push_declare(&sym, d.to_string());
        }
        self.reg.extra_preamble.push(ARRAY_FNS.replace("$", &format!("alwaysinline {STACK_PROBE}")));

        let sigs: &[(&str, &str, &[&str])] = &[
            ("ty_spawn", "i8*", &["i8*", "i8*"]),
            ("ty_spawn_closure", "i8*", &["i8*", "i8*", "i64"]),
            ("ty_yield", "void", &[]),
            ("ty_safepoint", "void", &[]),
            ("ty_chan_new_in", "%struct.Chan*", &["i64", "i64"]),
            ("ty_chan_send", "i32", &["%struct.Chan*", "i8*"]),
            ("ty_chan_recv", "i32", &["%struct.Chan*", "i8*"]),
            ("ty_chan_try_send", "i32", &["%struct.Chan*", "i8*"]),
            ("ty_chan_try_recv", "i32", &["%struct.Chan*", "i8*"]),
            ("ty_chan_close", "void", &["%struct.Chan*"]),
        ];
        for (name, ret, params) in sigs {
            self.reg.func_sigs.insert(
                name.to_string(),
                (
                    ret.to_string(),
                    params.iter().map(|s| s.to_string()).collect(),
                ),
            );
        }
    }

    fn register_module_sigs(&mut self, module: &Module) {
        let module_ns = module.name.as_deref().unwrap_or("");
        self.reg
            .opaque_structs
            .extend(
                module
                    .declarations
                    .iter()
                    .filter_map(|decl| match &decl.node {
                        DeclarationKind::Struct { name, fields, .. } if fields.is_empty() => {
                            Some(name.name.clone())
                        }
                        _ => None,
                    }),
            );
        for decl in &module.declarations {
            let ns_comment = annotation_ns_for_decl(module_ns, decl, self.original_ns_by_symbol)
                .map(|ns| format!("; @ty_ns: {}", ns));
            match &decl.node {
                DeclarationKind::Struct { name, fields, .. } => {
                    let mut field_types = Vec::new();
                    let mut field_map = Vec::new();
                    for (id, ty) in fields {
                        let lt = held(self.reg.lower_type(ty, &self.reg.opaque_structs));
                        field_types.push(lt.clone());
                        field_map.push((id.name.clone(), lt));
                    }
                    let line = format!(
                        "%struct.{} = type {}",
                        name.name,
                        if field_types.is_empty() {
                            "opaque".to_string()
                        } else {
                            format!("{{ {} }}", field_types.join(", "))
                        }
                    );
                    let annotated_line = if let Some(ref ns) = ns_comment {
                        format!("{}\n{}", ns, line)
                    } else {
                        line
                    };
                    self.reg.push_type_decl(&name.name, annotated_line);
                    self.reg.struct_fields.insert(name.name.clone(), field_map);
                }
                DeclarationKind::Enum { name, .. } => {
                    let line = format!("%enum.{} = type opaque", name.name);
                    let annotated = if let Some(ref ns) = ns_comment {
                        format!("{}\n{}", ns, line)
                    } else {
                        line
                    };
                    self.reg.push_type_decl(&name.name, annotated);
                }
                DeclarationKind::Newtype { name, type_alias } => {
                    let line = format!(
                        "%newtype.{} = type {}",
                        name.name,
                        self.reg.lower_type(type_alias, &self.reg.opaque_structs)
                    );
                    let annotated = if let Some(ref ns) = ns_comment {
                        format!("{}\n{}", ns, line)
                    } else {
                        line
                    };
                    self.reg.push_type_decl(&name.name, annotated);
                }
                DeclarationKind::Function {
                    name,
                    return_type,
                    params,
                    ..
                } => {
                    let ret_ty = return_type
                        .as_ref()
                        .map(|ty| self.reg.lower_type(ty, &self.reg.opaque_structs))
                        .unwrap_or_else(|| "void".to_string());
                    let mut param_types: Vec<String> = params
                        .iter()
                        .map(|p| held(self.reg.lower_type(&p.type_annotation, &self.reg.opaque_structs)))
                        .collect();
                    param_types.insert(0, "i8*".to_string());
                    self.reg
                        .func_sigs
                        .insert(name.name.clone(), (ret_ty, param_types));
                }
                DeclarationKind::UnsafeOrExtern(uoe) => {
                    if let UnsafeOrExternKind::Extern { declarations, .. } = &uoe.node {
                        for Spanned { node, .. } in declarations {
                            let FunctionSignatureKind {
                                name,
                                params,
                                return_type,
                                out_result,
                                ..
                            } = node;
                            let ty_sig_ret = return_type
                                .as_ref()
                                .map(|ty| self.reg.lower_type(ty, &self.reg.opaque_structs))
                                .unwrap_or_else(|| "void".to_string());
                            // C returns structs by value differently per platform (Windows
                            // passes a hidden pointer), so runtime functions never do.
                            let returns_plain_struct = name.name.starts_with("__ty_rt__")
                                && return_type.as_ref().is_some_and(|t| t.node.generic_args.is_empty())
                                && ty_sig_ret.starts_with("%struct.")
                                && !ty_sig_ret.ends_with('*');
                            let out_result = *out_result
                                || returns_plain_struct
                                || IrBuilder::needs_out_result_abi(return_type);
                            let out_result = &out_result;
                            let mut param_types: Vec<String> = params
                                .iter()
                                .map(|p| held(self.reg.lower_type(&p.type_annotation, &self.reg.opaque_structs)))
                                .collect();
                            let is_method_stub = name.name.starts_with("__ty_method__");
                            if params.is_empty()
                                && ty_sig_ret.starts_with("%struct.")
                                && ty_sig_ret.ends_with('*')
                            {
                                self.reg
                                    .default_factories
                                    .entry(ty_sig_ret.clone())
                                    .or_insert_with(|| name.name.clone());
                            }

                            let mut ann_lines: Vec<String> = Vec::new();
                            if let Some(ns) = annotation_ns_for_symbol(
                                module_ns,
                                &name.name,
                                self.original_ns_by_symbol,
                            ) {
                                ann_lines.push(format!("; @ty_ns: {}", ns));
                            }
                            let sig_params: Vec<String> = params
                                .iter()
                                .map(|p| {
                                    format!("{}: {}", p.name.name, ty_type_name(&p.type_annotation))
                                })
                                .collect();
                            let sig_ret = return_type
                                .as_ref()
                                .map(|ty| format!(" -> {}", ty_type_name(ty)))
                                .unwrap_or_default();
                            ann_lines.push(format!(
                                "; @ty_sig: fn {}({}){}",
                                name.name,
                                sig_params.join(", "),
                                sig_ret
                            ));
                            if *out_result {
                                ann_lines.push("; @ty_out_result".to_string());
                            }

                            if *out_result {
                                self.reg.out_result_funcs.insert(name.name.clone());
                                let mut c_param_types = vec!["i8*".to_string()];
                                c_param_types.extend(param_types.clone());
                                c_param_types.push(format!("{}*", ty_sig_ret));
                                let decl_line = format!(
                                    "declare void @{}({})",
                                    name.name,
                                    c_param_types.join(", ")
                                );
                                let annotated = format!(
                                    "{}\n{}",
                                    ann_lines.join("\n"),
                                    decl_line
                                );
                                self.reg.push_declare(&name.name, annotated);
                                self.reg
                                    .func_sigs
                                    .insert(name.name.clone(), ("void".to_string(), c_param_types));
                            } else {
                                if is_method_stub {
                                    param_types.insert(0, "i8*".to_string());
                                } else if !is_no_task_intrinsic(&name.name) {
                                    param_types.insert(0, "i8*".to_string());
                                }
                                let decl_line = format!(
                                    "declare {} @{}({})",
                                    ty_sig_ret,
                                    name.name,
                                    param_types.join(", ")
                                );
                                let annotated = format!(
                                    "{}\n{}",
                                    ann_lines.join("\n"),
                                    decl_line
                                );
                                self.reg.push_declare(&name.name, annotated);
                                self.reg
                                    .func_sigs
                                    .insert(name.name.clone(), (ty_sig_ret, param_types));
                                if !is_method_stub && is_no_task_intrinsic(&name.name) {
                                    self.reg.extern_fns.insert(name.name.clone());
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}