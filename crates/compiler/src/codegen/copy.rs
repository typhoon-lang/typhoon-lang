use super::ir_builder::IrBuilder;
use super::typeregistry::{IrFunction, CHAN_TY};

/// Deep copies for values that cross to another task. A task's memory is freed
/// when it finishes, so the other task must not keep pointers into it.
impl<'a> IrBuilder<'a> {
    /// The `TyCopyFn` for values of this LLVM type, generated on first use.
    /// `None` when nothing in the value points into task memory: numbers and `ref`.
    pub fn copy_fn(&mut self, ty: &str) -> Option<String> {
        match ty {
            "%struct.Str*" => return Some("ty_copy_str".to_string()),
            "%struct.Buf*" => return Some("ty_copy_buf".to_string()),
            "%struct.TyArray*" => return Some("ty_copy_array".to_string()),
            // Not copied but shared: the other task then keeps it alive too.
            CHAN_TY => return Some("ty_copy_chan".to_string()),
            // Not copied either: the other task becomes the owner, who closes it in the end.
            "%struct.File*" | "%struct.Socket*" | "%struct.Listener*" | "%struct.ReadSocket*" | "%struct.WriteSocket*" => {
                return Some("ty_copy_handle".to_string())
            }
            _ => {}
        }
        if let Some(layout) = self.reg.enum_layouts.get(ty) {
            let mut parts: Vec<_> = layout
                .variants
                .values()
                .filter_map(|v| Some((v.payload_index?, v.payload_ty.clone()?, Some(v.tag_value))))
                .collect();
            parts.sort_unstable();
            return self.gen_copy_fn(ty, parts);
        }
        // Pointers never match a struct name: they end in `*`.
        let fields = self.reg.struct_fields.get(ty.strip_prefix("%struct.")?)?;
        let parts = fields
            .iter()
            .enumerate()
            .map(|(i, (_, field_ty))| (i, field_ty.clone(), None))
            .collect();
        self.gen_copy_fn(ty, parts)
    }

    /// `parts` are (field index, type, enum tag the field is valid for).
    pub fn gen_copy_fn(
        &mut self,
        ty: &str,
        parts: Vec<(usize, String, Option<i64>)>,
    ) -> Option<String> {
        let name = format!("__ty_copy_{}", ty.trim_start_matches('%').replace('.', "_"));
        if self.conc_functions.iter().any(|f| f.name == name) {
            return Some(name);
        }

        let mut body = vec![
            "entry:".to_string(),
            format!("  %v = bitcast i8* %slot to {}*", ty),
        ];
        for (i, (field, part_ty, tag)) in parts.into_iter().enumerate() {
            let Some(copy) = self.copy_fn(&part_ty) else {
                continue;
            };
            if let Some(tag) = tag {
                body.push(format!(
                    "  %tagp{i} = getelementptr inbounds {ty}, {ty}* %v, i32 0, i32 0"
                ));
                body.push(format!("  %tag{i} = load i32, i32* %tagp{i}"));
                body.push(format!("  %is{i} = icmp eq i32 %tag{i}, {tag}"));
                body.push(format!("  br i1 %is{i}, label %copy{i}, label %next{i}"));
                body.push(format!("copy{i}:"));
            }
            body.push(format!(
                "  %f{i} = getelementptr inbounds {ty}, {ty}* %v, i32 0, i32 {field}"
            ));
            body.push(format!("  %p{i} = bitcast {part_ty}* %f{i} to i8*"));
            body.push(format!("  call void @{copy}(i8* %task, i8* %p{i})"));
            if tag.is_some() {
                body.push(format!("  br label %next{i}"));
                body.push(format!("next{i}:"));
            }
        }
        if body.len() == 2 {
            return None;
        }
        body.push("  ret void".to_string());

        self.conc_functions.push(IrFunction {
            name: name.clone(),
            body: body.join("\n"),
            ret_type: "void".to_string(),
            params: vec![
                ("task".to_string(), "i8*".to_string()),
                ("slot".to_string(), "i8*".to_string()),
            ],
            annotations: vec![],
        });
        Some(name)
    }

    /// Whether `copy_fn` knows everything a value of this type can point to.
    pub fn copy_fn_is_complete(&self, ty: &str) -> bool {
        if let Some(layout) = self.reg.enum_layouts.get(ty) {
            return layout.variants.values().filter_map(|v| v.payload_ty.as_ref()).all(|t| self.copy_fn_is_complete(t));
        }
        match ty.strip_prefix("%struct.") {
            Some(name) if !name.ends_with('*') => self
                .reg
                .struct_fields
                .get(name)
                .is_some_and(|fields| fields.iter().all(|(_, t)| self.copy_fn_is_complete(t))),
            _ => ty != "i8*",
        }
    }

    /// Bytes per channel slot. Copied messages are followed by a pointer to the
    /// memory they own, except `Buf`: see ty_chan_send_copy in scheduler.c.
    pub fn chan_slot_size(&mut self, elem_ty: &str) -> i64 {
        let trailer = match self.copy_fn(elem_ty).as_deref() {
            None | Some("ty_copy_buf") => 0,
            Some(_) => 8,
        };
        self.reg.llvm_const_sizeof(elem_ty) + trailer
    }
}

/// A `TyCopyFn` argument in a call.
pub fn copy_arg(copy: Option<&str>) -> String {
    match copy {
        Some(name) => format!("void (i8*, i8*)* @{}", name),
        None => "void (i8*, i8*)* null".to_string(),
    }
}
