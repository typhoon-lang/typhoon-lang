//! LLVM IR Code Generation for Typhoon
//!
//! This module provides the main codegen pipeline: lowering a typed AST
//! (with liveness drop map) into an LLVM IR module string.

mod typeregistry;
mod ir_builder;
mod conc;
mod copy;
mod effects;
mod recursion;
mod types;
mod emit_stmt;
mod emit_expr;
mod emit_match;
mod pattern;
mod emit;

pub use typeregistry::*;
pub use ir_builder::*;
// Internal modules - not re-exported to avoid unused import warnings
// pub use conc::*;
// pub use types::*;
// pub use emit_stmt::*;
// pub use emit_expr::*;
// pub use emit_match::*;
// pub use pattern::*;
// pub use emit::*;

// ── Entry point (public API) ──────────────────────────────────────────────────

pub struct Codegen;

impl Codegen {
    pub fn lower_module(
        module: &Module,
        types: &HashMap<NodeId, InferType>,
        specializations: &HashMap<(String, Vec<InferType>), String>,
        ownership: &Ownership,
        original_ns_by_symbol: &HashMap<String, String>,
        enum_variants: &HashMap<String, (String, Vec<TypeVarId>, Option<InferType>)>,
    ) -> IrModule {
        crate::codegen::ir_builder::IrBuilder::lower_module(
            module,
            types,
            specializations,
            ownership,
            original_ns_by_symbol,
            enum_variants,
        )
    }
}

// Re-export TypeVarId for external use
pub use crate::type_inference::TypeVarId;

// ── Free functions ────────────────────────────────────────────────────────────

pub fn is_main(name: &str) -> bool {
    name == "main" || name.ends_with("__main")
}

pub fn int_suffix_to_llvm(suffix: &str) -> &'static str {
    match suffix {
        "i8" | "u8" => "i8",
        "i16" => "i16",
        "i64" => "i64",
        _ => "i32",
    }
}

pub fn array_elem_type_from_str(array_ty: &str) -> String {
    if let (Some(x), Some(end)) = (array_ty.find(" x "), array_ty.find(']')) {
        array_ty[x + 3..end].to_string()
    } else {
        "i32".to_string()
    }
}

pub fn is_no_task_intrinsic(name: &str) -> bool {
    matches!(
        name,
        "ty_yield"
            | "ty_chan_close"
            | "slab_arena_new"
            | "ty_sys_write"
            | "ty_sys_read"
            | "ty_str_len"
            | "ty_str_byte"
            | "ty_net_global"
    )
}

pub fn runtime_intrinsic_name(name: &str) -> Option<String> {
    match name {
        "__ty_buf_new" => Some("ty_buf_new".to_string()),
        "__ty_buf_push_str" => Some("ty_buf_push_str".to_string()),
        "__ty_buf_into_str" => Some("ty_buf_into_str".to_string()),
        "spawn" => Some("ty_spawn".to_string()),
        "yield" => Some("ty_yield".to_string()),
        // See ARRAY_FNS in types.rs.
        "ty_buf_push_byte" => Some("buf.push_byte".to_string()),
        _ => None,
    }
}

// ── IR annotation helpers ────────────────────────────────────────────────────

/// Reconstruct a Typhoon-level type name from an AST Type node.
pub fn ty_type_name(ty: &Type) -> String {
    let base = ty.node.name.as_str();
    if ty.node.generic_args.is_empty() {
        base.to_string()
    } else {
        let args: Vec<String> = ty.node.generic_args.iter().map(ty_type_name).collect();
        format!("{}<{}>", base, args.join(", "))
    }
}

/// Build the `; @ty_sig: fn name(p: T, ...) -> R` string for a function.
pub fn ty_sig_line(fn_name: &str, params: &[Parameter], return_type: Option<&Type>) -> String {
    let param_strs: Vec<String> = params
        .iter()
        .map(|p| format!("{}: {}", p.name.name, ty_type_name(&p.type_annotation)))
        .collect();
    let ret_part = return_type
        .map(|ty| format!(" -> {}", ty_type_name(ty)))
        .unwrap_or_default();
    format!(
        "; @ty_sig: fn {}({}){}",
        fn_name,
        param_strs.join(", "),
        ret_part
    )
}

pub fn annotation_ns_for_decl<'a>(
    module_ns: &'a str,
    decl: &Declaration,
    original_ns_by_symbol: &'a HashMap<String, String>,
) -> Option<&'a str> {
    match &decl.node {
        DeclarationKind::Struct { name, .. }
        | DeclarationKind::Enum { name, .. }
        | DeclarationKind::Newtype { name, .. }
        | DeclarationKind::Function { name, .. } => {
            annotation_ns_for_symbol(module_ns, &name.name, original_ns_by_symbol)
        }
        DeclarationKind::UnsafeOrExtern(Spanned {
            node: UnsafeOrExternKind::Extern { declarations, .. },
            ..
        }) => declarations.first().and_then(|sig| {
            annotation_ns_for_symbol(module_ns, &sig.node.name.name, original_ns_by_symbol)
        }),
        _ => {
            if module_ns.is_empty() {
                None
            } else {
                Some(module_ns)
            }
        }
    }
}

pub fn annotation_ns_for_symbol<'a>(
    module_ns: &'a str,
    symbol: &str,
    original_ns_by_symbol: &'a HashMap<String, String>,
) -> Option<&'a str> {
    original_ns_by_symbol
        .get(symbol)
        .map(String::as_str)
        .or_else(|| (!module_ns.is_empty()).then_some(module_ns))
}

/// Build the annotation vec for a user-defined function.
pub fn build_fn_annotations(
    decl_ns: Option<&str>,
    fn_name: &str,
    params: &[Parameter],
    return_type: Option<&Type>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(ns) = decl_ns {
        if !ns.is_empty() {
            out.push(format!("; @ty_ns: {}", ns));
        }
    }
    out.push(ty_sig_line(fn_name, params, return_type));
    out
}

pub fn link_symbol_name(name: &str) -> String {
    if name == "main" || name == "main__main" {
        "__ty_user_main".to_string()
    } else {
        name.to_string()
    }
}

pub fn llvm_escape(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes {
        match b {
            b'\\' => out.push_str("\\5C"),
            b'"' => out.push_str("\\22"),
            b'\n' => out.push_str("\\0A"),
            b'\r' => out.push_str("\\0D"),
            b'\t' => out.push_str("\\09"),
            0x20..=0x7E => out.push(b as char),
            _ => out.push_str(&format!("\\{:02X}", b)),
        }
    }
    out
}

pub fn mangle_llvm_type_name(llvm_ty: &str) -> String {
    llvm_ty
        .replace("%struct.", "struct_")
        .replace('%', "")
        .replace('*', "ptr")
        .replace(' ', "")
        .replace('.', "_")
        .replace('[', "arr")
        .replace(']', "")
        .replace('{', "")
        .replace('}', "")
        .replace(',', "_")
        .replace('<', "")
        .replace('>', "")
}

/// Inverse of mangle_llvm_type_name.
pub fn parse_enum_from_mangled(mangled: &str) -> Option<(String, Vec<String>)> {
    let known_prefixes = ["Result", "Option"];
    for prefix in &known_prefixes {
        if let Some(suffix) = mangled.strip_prefix(prefix) {
            if suffix.is_empty() {
                return Some((prefix.to_string(), vec![]));
            }
            let payload_str = suffix.strip_prefix("__")?;
            let llvm_types: Vec<String> = payload_str
                .split("__")
                .map(|seg| unmangle_llvm_type_segment(seg))
                .filter(|s| !s.is_empty())
                .collect();
            return Some((prefix.to_string(), llvm_types));
        }
    }
    None
}

pub fn llvm_ty_to_infer_name(llvm_ty: &str) -> String {
    match llvm_ty {
        "i8" => "Int8".to_string(),
        "i16" => "Int16".to_string(),
        "i32" => "Int32".to_string(),
        "i64" => "Int64".to_string(),
        "i1" => "Bool".to_string(),
        "i8*" => "Ref".to_string(),
        "%struct.Str" => "Str".to_string(),
        _ => {
            llvm_ty
                .strip_prefix("%struct.")
                .unwrap_or(llvm_ty)
                .to_string()
        }
    }
}

pub fn unmangle_llvm_type_segment(name: &str) -> String {
    let mut s = name.to_string();
    if s.ends_with("ptr") {
        s = format!("{}*", s.strip_suffix("ptr").unwrap());
    }
    if let Some(inner) = s.strip_prefix("struct_") {
        s = format!("%struct.{}", inner);
    }
    s
}

// Re-export required types from parent modules
pub use crate::ast::{NodeId, Spanned, Declaration, DeclarationKind, Parameter, Type, TypeKind, Expression, ExpressionKind, Literal, LiteralKind, Block, Statement, StatementKind, Pattern, PatternKind, Operator, MatchArm, EnumVariantKind, EnumVariantPayloadKind, UnsafeOrExternKind, FunctionSignatureKind, UsePathKind, ElseBranchKind, LoopKindKind, Module, EnumVariant};
pub use crate::codegen::typeregistry::{EnumDef, EnumVariantDef, EnumVariantLayout, IrModule};
pub use crate::span::Span;
pub use crate::type_inference::InferType;
pub use crate::liveness::Ownership;
use std::collections::HashMap;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Lexer;
    use crate::parser::Parser;

    fn compile(source: &str) -> String {
        let mut src = source.trim().to_string();
        if !src.starts_with("namespace main") {
            src = format!("namespace main\n{}", src);
        }
        if !src.contains("fn main") {
            src.push_str("\nfn main() -> Int32 { return 0; }");
        }
        let module = Parser::new(Lexer::new(src).tokenize())
            .parse_module()
            .unwrap();
        let mut checker = crate::type_inference::TypeChecker::new();
        checker
            .check_module(&module)
            .unwrap();
        let mut liveness = crate::liveness::LiveAnalyzer::with_types(checker.types());
        let ownership = liveness.analyze_module(&module).cloned().unwrap_or_default();
        Codegen::lower_module(
            &module,
            checker.types(),
            &checker.specializations,
            &ownership,
            &std::collections::HashMap::new(),
            &checker.registry.enum_variants,
        )
        .to_llvm_ir()
    }

    #[test]
    fn lowers_function_declarations() {
        assert!(compile("fn id(a: Int32) -> Int32 { return a; }")
            .contains("define i32 @id(i8* %task, i32 %p.a)"));
    }

    #[test]
    #[cfg(not(windows))]
    fn every_function_probes_its_stack() {
        let text = compile(
            "fn main() -> Int32 { let ch = chan<[Str]>(); conc { ch.send([\"a\"]); } return 0; }",
        );
        let defines: Vec<_> = text.lines().filter(|l| l.starts_with("define ")).collect();
        assert!(defines.iter().any(|l| l.contains("@__ty_conc_tramp_")));
        assert!(defines.iter().all(|l| l.ends_with(" \"probe-stack\"=\"inline-asm\" {")));
    }

    /// Calling the runtime each time made a function call twice as slow.
    #[test]
    fn functions_call_the_scheduler_only_when_its_clock_moved() {
        let text = compile("fn f(n: Int32) -> Int32 { if n < 2 { return n; } return f(n - 1) + f(n - 2); }");
        let body = text.split("\ndefine ").find(|f| f.contains("@f(i8* %task")).unwrap();
        let lines: Vec<_> = body.lines().collect();
        let calls: Vec<_> = (0..lines.len()).filter(|&i| lines[i].contains("@ty_safepoint(")).collect();
        assert_eq!(calls.len(), 1, "{body}");
        let block = lines[..calls[0]].iter().rposition(|l| !l.starts_with(' ')).unwrap();
        assert!(lines[block].starts_with("tick_"), "{body}");
        let block = lines[block..calls[0]].join("\n");
        assert!(block.contains("bitcast i8* %task to i32*"), "{body}");
        assert!(block.contains("@ty_preempt_tick"), "kept on the stack for a rare call: {body}");
    }

    /// Something in every loop and every recursion has to, or other tasks wait for it forever.
    #[test]
    fn only_small_functions_that_end_soon_do_not_look_at_the_clock() {
        let looks = |f: &str| {
            let text = compile(&format!("fn g(n: Int32) -> Int32 {{ return n; }} {f} fn main() -> Int32 {{ let mut i = 0; while i < 9 {{ i += f(i) + 1; }} return 0; }}"));
            let body = |name: &str| text.split("\ndefine ").find(|b| b.contains(name)).unwrap().to_string();
            assert!(body("@__ty_main_body(").contains("@ty_safepoint("));
            body("@f(i8* %task").contains("@ty_safepoint(")
        };
        assert!(!looks("fn f(n: Int32) -> Int32 { return g(n) + 1; }"));
        assert!(looks("fn f(n: Int32) -> Int32 { if n < 2 { return n; } return f(n - 1); }"), "recursion");
        assert!(looks("fn h(n: Int32) -> Int32 { if n < 2 { return n; } return f(n - 1); } fn f(n: Int32) -> Int32 { return h(n); }"), "recursion of two");
        assert!(looks("fn f(n: Int32) -> Int32 { let mut k = 0; while k < n { k += 1; } return k; }"), "a loop");
        let long = "k += g(k) * 3; ".repeat(40);
        assert!(looks(&format!("fn f(n: Int32) -> Int32 {{ let mut k = n; {long} return k; }}")), "much code");
    }

    #[test]
    fn large_array_literals_do_not_grow_the_stack_frame() {
        let items = vec!["[n, 1]"; 1000].join(", ");
        let text = compile(&format!(
            "fn big(n: Int32) -> Int32 {{ let xs = [{}]; return n; }} fn main() -> Int32 {{ return big(1); }}",
            items
        ));
        assert!(!text.contains("alloca ["));
        let most = text.split("\ndefine ").map(|f| f.matches("@ty_array_from_fixed(").count()).max();
        assert!(most.unwrap() <= 100, "{:?}", most);
    }

    #[test]
    fn emits_basic_llvm_ir() {
        let text = compile("fn main() -> Int32 { return 0; }");
        assert!(text.contains("define i32 @main()"));
        assert!(text.contains("ret i32 0"));
    }

    #[test]
    fn lowers_let_bindings() {
        let text = compile("fn main() -> Int32 { let x: Int32 = 3; return x; }");
        assert!(
            text.contains("alloca i32"),
            "expected alloca for immutable scalar let"
        );
        assert!(text.contains("store i32 3"));
        assert!(text.contains("load i32"));
    }

    #[test]
    fn runtime_functions_return_plain_structs_through_an_out_pointer() {
        let text = compile("struct Pair { a: Int64, b: Int64 } extern \"C\" { fn __ty_rt__Pair__make(n: Int64) -> Pair } fn main() -> Int32 { let p = __ty_rt__Pair__make(1 as Int64); return 0; }");
        assert!(text.contains("declare void @__ty_rt__Pair__make(i8*, i64, %struct.Pair*)"));
        assert!(text.contains("call void @__ty_rt__Pair__make("));
    }

    #[test]
    fn int64_literals_are_not_cut_to_32_bits() {
        let text = compile("fn main() -> Int32 { let a = 2147483648 as Int64; let b: Int64 = 5000000000; return 0; }");
        assert!(text.contains("store i64 2147483648,"));
        assert!(text.contains("store i64 5000000000,"));
    }

    #[test]
    fn casts_a_method_result_by_its_type() {
        let text = compile("fn f(s: Str) -> Int32 { return s.length() as Int32; } fn main() -> Int32 { return f(\"a\"); }");
        assert!(text.contains("= trunc i64 "));
    }

    #[test]
    fn empty_arrays_use_the_annotated_element_size() {
        let text = compile("fn main() -> Int32 { let mut xs: [Int64] = []; xs += 1 as Int64; return xs.len(); }");
        assert!(text.contains("i64 0, i64 8, i64 8, "), "8-byte elements");
    }

    #[test]
    fn values_for_another_task_are_copied_only_when_they_point_into_task_memory() {
        let text = compile("struct M { id: Int32, name: Str } fn main() -> Int32 { let ms: ref chan<M> = chan<M>(); let ns: ref chan<Int32> = chan<Int32>(); let s = \"a\"; let n = 1; conc { ms.send(M { id: 1, name: s }); } conc { ns.send(n); } conc { let m = n; } return 0; }");
        assert!(text.contains("define void @__ty_copy_struct_M(i8* %task, i8* %slot)"));
        assert!(text.contains("void (i8*, i8*)* @__ty_copy_struct_M)"));
        assert!(text.contains(", i64 24, i64 4096)"), "message plus its memory");
        assert!(text.contains(", i64 4, i64 4096)"));
        assert!(text.contains("call i32 @ty_chan_send(i8*"), "numbers are not copied");
        assert!(text.contains(", void (i8*, i8*)* null)"), "nor captures without pointers");
    }

    #[test]
    fn a_loop_frees_its_rounds_only_if_they_can_allocate() {
        let text = |body: &str| compile(&format!("fn f(n: Int32) -> Int32 {{ return n; }} fn main() -> Int32 {{ let mut s = \"\"; let mut xs = [1]; let n = 5; let mut i = 0; {body} return 0; }}"));
        let freed = |body: &str| text(body).matches("call void @ty_rounds_free_end(").count();
        assert_eq!(freed("while i < 9 { i += 1; xs[0] = i * n; }"), 0);
        assert_eq!(freed("for x in xs { i += x; }"), 0);
        assert_eq!(freed("while i < 9 { i += f(i); }"), 0);
        assert_eq!(freed("while i < 9 { i += f(i); let ys = [i]; }"), 1);
        assert_eq!(freed("while i < 9 { while n < i { i += 1; } s = \"a\"; i += 1; }"), 1);
        assert_eq!(freed("while i < 9 { let ys = xs; xs[0] = i; i += 1; }"), 1, "a copy in each round");
        let kept = text("while i < 9 { s = \"a\"; i += 1; }");
        let kept = kept.split("@ty_rounds_free_begin(i8* %t").nth(1).unwrap().split("@ty_rounds_free_end").next().unwrap();
        assert_eq!(kept.matches("call void @ty_copy_str(").count(), 1);
        assert!(!kept.contains("@ty_copy_array("), "the loop does not mention `xs`");
    }

    #[test]
    fn a_channel_is_released_when_its_block_ends_unless_it_may_live_on() {
        let drops = |body: &str| {
            let text = compile(&format!("fn keep(c: ref chan<Int32>) -> Int32 {{ return 0; }} fn main() -> Int32 {{ {body} }}"));
            text.matches("call void @ty_chan_drop(").count()
        };
        assert_eq!(drops("let c = chan<Int32>(); c.send(1); return 0;"), 1);
        assert_eq!(drops("let mut i = 0; while i < 9 { let c = chan<Int32>(); conc { c.send(1); } i += 1 } return 0;"), 1);
        // One for each way out: `break`, `return` and the end of the block.
        let ways = "let mut i = 0; while i < 9 { let c = chan<Int32>(); if i == 1 { break; } if i == 2 { return 1; } i += 1 } return 0;";
        assert_eq!(drops(ways), 3);
        assert_eq!(drops("let c = chan<Int32>(); keep(c); return 0;"), 0);
        assert_eq!(drops("let c = chan<Int32>(); let d = c; return 0;"), 0);
        assert_eq!(drops("let c = chan<Int32>(); let cs = [c]; return 0;"), 0);
    }

    #[test]
    fn tasks_and_messages_share_channels() {
        let text = compile("struct Ask { n: Int32, back: ref chan<Int32> } fn main() -> Int32 { let a = chan<Ask>(); let b = chan<Int32>(); conc { a.send(Ask { n: 1, back: b }); } return 0; }");
        let copies = |ty: &str| {
            let body = text.split(&format!("define void @__ty_copy_{ty}")).nth(1).unwrap();
            body.split("ret void").next().unwrap().matches("call void @ty_copy_chan(").count()
        };
        assert_eq!(copies("struct_Ask"), 1, "inside a message");
        assert_eq!(copies("closure"), 2, "captured by conc");
    }

    #[test]
    fn channels_are_sized_by_the_type_they_are_created_with() {
        for create in ["let c = chan<Str>();", "let c: ref chan<Str> = chan<Str>();", "let c: ref chan<Str> = chan();"] {
            let text = compile(&format!("fn main() -> Int32 {{ {create} c.send(\"a\"); return 0; }}"));
            assert!(text.contains(", i64 16, i64 4096)"), "{create}");
        }
        let text = compile("fn main() -> Int32 { let c = chan<Int64>(); return 0; }");
        assert!(text.contains(", i64 8, i64 4096)"));
    }

    #[test]
    fn mutable_structs_get_room_for_all_their_fields() {
        // Three 8-byte fields after padding.
        let text = compile("struct S { a: Int32, b: Int64, c: [Int32] } fn main() -> Int32 { let mut s = S { a: 1, b: 2, c: [3] }; return s.a; }");
        assert!(text.contains("@slab_alloc_sized(i8* %t") && text.contains(", i64 24)"));
    }

    #[test]
    fn arrays_change_in_place_only_through_their_own_variable() {
        let text = compile("fn main() -> Int32 { let mut xs = [1]; xs = xs + 2; xs[0] = 9; return 0; }");
        assert!(text.contains("= call i8* @array.push(i8* %t"));
        assert!(text.contains("= call i8* @array.slot(i8* %t"));
        assert!(!text.contains("= call %struct.TyArray* @ty_array_copy("));

        let text = compile("fn main() -> Int32 { let mut xs = [1]; let ys = xs + 2; return 0; }");
        assert!(text.contains("= call %struct.TyArray* @ty_array_copy("));
    }

    #[test]
    fn appending_writes_the_length_before_anything_else() {
        let text = compile("fn main() -> Int32 { let mut xs = [1]; xs += 2; return 0; }");
        let push = text.split("define i8* @array.push(").nth(1).unwrap();
        let first = push.lines().find(|l| l.contains("store ") || l.contains("br ")).unwrap();
        assert!(first.contains("store i64 %more, i64* %len.at"), "4 times slower: {push}");
        assert!(!text.contains("store i8* %task"), "a parameter needs no copy on the stack");
    }

    #[test]
    fn recv_builds_some_or_none_from_the_status() {
        let text = compile("enum Option<T> { Some(T) None } fn main() -> Int32 { let ch: ref chan<Int32> = chan<Int32>(); match ch.recv() { Some(v) => { return v; } None => { return 0; } } }");
        assert!(text.contains("= call i32 @ty_chan_recv("));
        assert!(text.contains("recv_some") && text.contains("recv_none"));
    }

    #[test]
    fn try_recv_does_not_wait() {
        let text = compile("enum Option<T> { Some(T) None } fn main() -> Int32 { let ch: ref chan<Int32> = chan<Int32>(); match ch.try_recv() { Some(v) => { return v; } None => { return 0; } } }");
        assert!(text.contains("= call i32 @ty_chan_try_recv("));
        assert!(!text.contains("call void @ty_yield()"));
    }

    #[test]
    fn emits_if_branches() {
        let text =
            compile("fn main(flag: Bool) -> Int32 { if flag { return 1; } else { return 2; } }");
        assert!(text.contains("br i1"));
        assert!(text.contains("if_merge"));
    }

    #[test]
    fn lowers_struct_init_and_merge() {
        let text = compile("struct User { id: Int32, age: Int32 } fn main() -> Int32 { let user: User = User { id: 1, age: 2 }; let updated: User = { ...user, age: 3 }; return 0; }");
        assert!(text.contains("%struct.User = type"));
        assert!(text.contains("insertvalue %struct.User"));
    }

    #[test]
    fn heap_allocates_mutable_struct_lets() {
        let text = compile("struct Point { x: Int32, y: Int32 } fn main() -> Int32 { let mut p: Point = Point { x: 1, y: 2 }; return 0; }");
        assert!(text.contains("call i8* @slab_alloc"));
        assert!(text.contains("bitcast i8*"));
        assert!(text.contains("%struct.Point*"));
    }

    #[test]
    fn widens_mutable_array_literals_to_tyarray() {
        let text = compile("fn main() -> Int32 { let mut xs: Array<Int32> = [1,2,3]; return 0; }");
        assert!(text.contains("%struct.TyArray = type"));
        assert!(text.contains("@ty_array_from_fixed"));
    }

    #[test]
    fn lowers_struct_method_calls_as_function_calls() {
        let text = compile("struct User { id: Int32 } fn __ty_method__User__get_id(self: User) -> Int32 { return self.id; } fn main() -> Int32 { let u: User = User { id: 1 }; return u.get_id(); }");
        assert!(text.contains("call i32 @__ty_method__User__get_id"));
    }

    #[test]
    fn lowers_array_push_and_index_to_runtime_calls() {
        let text = compile("enum Option<T> { Some(T) None } fn main() -> Int32 { let mut xs: Array<Int32> = [1,2]; xs = xs + 3; let v: Option<Int32> = xs[0]; return 0; }");
        assert!(text.contains("= call i8* @array.push(i8* %t"));
        assert!(text.contains("= call i8* @array.get_ptr(%struct.TyArray* %t"));
    }

    #[test]
    fn push_type_decl_upgrades_annotated_opaque_stub_instead_of_duplicating() {
        // Reproduces the exact shape driver.rs produces: an opaque stub
        // carrying a glued-on `@ty_ns` comment (one Vec entry, embedded \n),
        // followed later by ensure_enum_layout's concrete definition for the
        // same mangled symbol. Before the fix this silently duplicated the
        // type line and clang/llvm rejected the .ll with "redefinition of
        // type" — see main_ll_linked.ll:26 vs :39.
        let mut reg = TypeRegistry::new();
        let name = "Result__struct_Handleptr__i32";
        let opaque_annotated = format!("; @ty_ns: std::result\n%struct.{} = type opaque", name);
        assert!(reg.push_type_decl(name, opaque_annotated));

        let concrete = format!("%struct.{} = type {{ i32, %struct.Handle*, i32 }}", name);
        assert!(reg.push_type_decl(&format!("%struct.{}", name), concrete.clone()));

        let matching: Vec<_> = reg
            .type_decls
            .iter()
            .filter(|d| d.contains(name) && d.contains("= type"))
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "expected exactly one type_decls entry for {}, found {:?}",
            name,
            matching
        );
        assert!(matching[0].ends_with(&concrete));
    }

    #[test]
    fn lowers_struct_field_of_generic_array_type_to_tyarray_pointer() {
        // Reproduces main_ll_linked.ll:505 "Cannot allocate unsized type
        // %struct.main__Popcount" — a struct with an `Array<Int32>` field
        // must lower that field to the concrete %struct.TyArray* runtime
        // pointer, not fall through to mangle_app_struct_name and produce
        // an undefined %struct.Array__i32 with no body anywhere in the IR.
        let text =
            compile("struct Popcount { counts: Array<Int32> } fn main() -> Int32 { return 0; }");
        assert!(
            text.contains("%struct.main__Popcount = type { %struct.TyArray* }")
                || text.contains("%struct.Popcount = type { %struct.TyArray* }"),
            "expected Popcount's Array<Int32> field lowered to %struct.TyArray*, got:\n{}",
            text
        );
        assert!(
            !text.contains("%struct.Array__i32"),
            "must not emit the undefined monomorphized Array__i32 struct name"
        );
    }

    #[test]
    fn lowers_empty_struct_as_opaque_handle_without_name_allowlist() {
        let text = compile(
            "struct Handle {} fn identity(value: Handle) -> Handle { return value; } fn main() -> Int32 { return 0; }",
        );
        assert!(
            text.contains("define %struct.Handle* @identity(i8* %task, %struct.Handle* %p.value)"),
            "expected empty struct to lower as opaque handle pointer, got:\n{}",
            text
        );
    }

    #[test]
    fn lowers_result_constructors_to_aggregate_values() {
        let text = compile(
            "enum Result<T, E> { Ok(T) Err(E) } fn main() -> Result<Int32, Str> { return Ok(1); }",
        );
        assert!(text.contains("%struct.Result__"));
        assert!(text.contains("insertvalue %struct.Result__"));
    }

    #[test]
    fn needs_out_result_abi_flags_large_result_but_not_small_one() {
        // Result<Handle, Int32>-shaped types (a pointer + tag + small int,
        // 24 bytes) must be forced onto the out-pointer ABI convention on
        // every target — a bare by-value return of this size crosses the
        // register-return limit on both SysV (>16) and Windows x64 (>8),
        // and disagreeing with the real C ABI is exactly what caused
        // the first user argument to arrive as NULL on Windows:
        // the caller and the separately-compiled C runtime function
        // disagreed about whether a hidden return pointer occupied the
        // first argument register, shifting every subsequent argument by
        // one slot.
        let big = Spanned::new_dummy(
            TypeKind {
                name: "Result".to_string(),
                generic_args: vec![
                    Spanned::new_dummy(
                        TypeKind {
                            name: "Handle".to_string(),
                            generic_args: vec![],
                        },
                        Span::default(),
                    ),
                    Spanned::new_dummy(
                        TypeKind {
                            name: "Int32".to_string(),
                            generic_args: vec![],
                        },
                        Span::default(),
                    ),
                ],
            },
            Span::default(),
        );
        assert!(IrBuilder::needs_out_result_abi(&Some(big)));

        // Two Int32 fields (tag=4 + pad0 + i32=4 = 8 bytes) fits in a single
        // register-return slot on every target — must NOT be forced.
        let small = Spanned::new_dummy(
            TypeKind {
                name: "Option".to_string(),
                generic_args: vec![Spanned::new_dummy(
                    TypeKind {
                        name: "Int32".to_string(),
                        generic_args: vec![],
                    },
                    Span::default(),
                )],
            },
            Span::default(),
        );
        assert!(!IrBuilder::needs_out_result_abi(&Some(small)));

        // tag + padding + Int64 payload is 16 bytes and exceeds the portable
        // 8-byte direct-return limit.
        let boundary = Spanned::new_dummy(
            TypeKind {
                name: "Option".to_string(),
                generic_args: vec![Spanned::new_dummy(
                    TypeKind {
                        name: "Int64".to_string(),
                        generic_args: vec![],
                    },
                    Span::default(),
                )],
            },
            Span::default(),
        );
        assert!(IrBuilder::needs_out_result_abi(&Some(boundary)));

        // Non-generic / no return type: never forced.
        assert!(!IrBuilder::needs_out_result_abi(&None));
    }

    #[test]
    fn lowers_bare_colon_variant_payload_same_as_single_tuple() {
        // `Code: Int32` (new bare-type payload) must produce the exact same
        // struct layout as `Code(Int32)` would — same field count, same
        // payload type, same tag rules. Confirms EnumVariantPayloadKind::Unit
        // is not a second-class citizen next to Tuple/Struct.
        let text = compile(
            "enum Reading { Temperature: Float32, Offline } fn main() -> Reading { return Temperature(1.5); }",
        );
        assert!(text.contains("%struct.Reading = type"));
        assert!(
            text.contains("insertvalue %struct.Reading"),
            "expected Reading constructor insertion, got:\n{}",
            text
        );
    }

    #[test]
    fn lowers_match_block_to_control_flow() {
        let text = compile("namespace main\nfn main(x: Int32) -> Int32 { match x { 0 => { return 1; }, _ => { return 2; } } }");
        assert!(text.contains("label %match_next"));
        assert!(text.contains("icmp eq i32"));
        assert!(text.contains("match_merge"));
    }

    #[test]
    fn lowers_match_exp_to_control_flow() {
        let text = compile(
            "namespace main\nfn main(x: Int32) -> Int32 { return match x { 0 => 1, _ => 2, } }",
        );
        assert!(text.contains("label %match_next"));
        assert!(text.contains("icmp eq i32"));
        assert!(text.contains("match_merge"));
    }

    #[test]
    fn lowers_if_let_to_control_flow() {
        let text = compile("enum Result<T, E> { Ok(T) Err(E) } fn main(x: Result<Int32, Str>) -> Int32 { if let Ok(v) = x { return v; } else { return 0; } }");
        assert!(text.contains("label %iflet_else"));
        assert!(text.contains("extractvalue"));
        assert!(text.contains("iflet_merge"));
    }

    #[test]
    fn main_return_value_is_the_exit_code() {
        let text = compile("fn main() -> Int32 { while true { return 3; } return 0; }");
        assert!(text.contains("define i32 @__ty_main_body("));
        assert!(text.contains("ret i32 3"), "return inside a loop must return");
        assert!(text.contains("call void @ty_program_end(i32 %code)"));
    }

    #[test]
    fn continue_in_for_advances_the_index() {
        let text = compile("fn main() -> Int32 { for s in [\"a\", \"b\"] { continue; } return 0; }");
        assert!(text.contains("= load %struct.Str**, %struct.Str*** "));
        let next = text.split("for_next").nth(1).unwrap();
        assert!(text.contains(&format!("br label %for_next{}", next.lines().next().unwrap())));
    }
}
