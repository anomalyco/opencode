//! Generates static property keys, direct `fieldDecode` readers, and directional
//! `EncodeVal` / `EncodeData` impls under `crates/opencode-plugin-runtime/src/generated/records/`.
//! Splits record impls across line-bounded `part_N.rs` files so every generated file stays well
//! under the workspace 800-line ceiling.

use std::collections::{BTreeSet, HashSet};

use super::super::Out;
use super::super::model::{Contract, MemberKind, Service, TypeDef, TypeKind};
use super::super::sig;
use super::bindings::{
    DESKTOP_ONLY_SERVICES, is_rust_u32_opaque, record_has_non_data, strip_generic_args,
};
use super::service_meta::{head, unwrap_collection_ty, upper};
use super::types::{self, RustField, snake};

/// Soft per-file ceiling for `records/part_N.rs` (leaves wide headroom below the 800-line cap).
const RECORD_PART_MAX_LINES: usize = 450;

#[derive(Default)]
struct TypeSet {
    field_decode_records: BTreeSet<String>,
    key_only_records: BTreeSet<String>,
    sync_records: BTreeSet<String>,
    async_records: BTreeSet<String>,
    sync_enums: BTreeSet<String>,
    async_enums: BTreeSet<String>,
    sync_opaques: BTreeSet<String>,
    async_opaques: BTreeSet<String>,
    object_handles: BTreeSet<String>,
}

fn collect_types(c: &Contract, services: &[&Service]) -> Result<TypeSet, String> {
    let mut set = TypeSet::default();
    for s in services {
        for m in s.members.iter().filter(|m| m.kind == MemberKind::Method && m.is_rust_bound()) {
            let raw = m.sig.as_deref().ok_or_else(|| format!("{}.{}: missing sig", s.name, m.name))?;
            let parsed = sig::parse_sig(raw).map_err(|e| format!("{}.{}: {e}", s.name, m.name))?;
            for p in &parsed.params {
                let (inner, _) = sig::strip_optional(sig::unwrap_parens(&p.ty));
                if let Some(t) = c.type_def(inner)
                    && t.rust
                    && t.kind == TypeKind::Record
                {
                    if t.field_decode {
                        set.field_decode_records.insert(t.name.clone());
                    } else if record_has_non_data(c, &t.name, &mut HashSet::new()) {
                        collect_record_keys(c, &t.name, &mut set.key_only_records);
                    }
                }
            }
            if m.yields {
                collect_output(
                    c,
                    &parsed.ret,
                    &mut set.async_records,
                    &mut set.async_enums,
                    &mut set.async_opaques,
                    None,
                );
            } else {
                collect_output(
                    c,
                    &parsed.ret,
                    &mut set.sync_records,
                    &mut set.sync_enums,
                    &mut set.sync_opaques,
                    Some(&mut set.object_handles),
                );
            }
        }
    }
    Ok(set)
}

fn collect_record_keys(c: &Contract, ty: &str, out: &mut BTreeSet<String>) {
    if sig::is_function(ty) {
        return;
    }
    let (inner, _) = sig::strip_optional(sig::unwrap_parens(ty));
    if let Some(col) = unwrap_collection_ty(inner) {
        collect_record_keys(c, col.elem(), out);
        return;
    }
    if let Some(t) = c.type_def(inner)
        && t.rust
        && t.kind == TypeKind::Record
        && out.insert(t.name.clone())
    {
        for f in c.fields_of(t) {
            collect_record_keys(c, &f.ty, out);
        }
    }
}

fn collect_output(
    c: &Contract,
    ty: &str,
    records: &mut BTreeSet<String>,
    enums: &mut BTreeSet<String>,
    opaques: &mut BTreeSet<String>,
    objects: Option<&mut BTreeSet<String>>,
) {
    if sig::is_function(ty) {
        return;
    }
    let (inner, _) = sig::strip_optional(sig::unwrap_parens(ty));
    if let Some(col) = unwrap_collection_ty(inner) {
        collect_output(c, col.elem(), records, enums, opaques, objects);
        return;
    }
    let base = strip_generic_args(inner);
    if let Some(e) = c.enum_def(base)
        && e.rust
    {
        enums.insert(e.name.clone());
        return;
    }
    if is_rust_u32_opaque(c, base) {
        opaques.insert(base.to_owned());
        return;
    }
    if let Some(objs) = objects
        && let Some(t) = c.type_def(base)
        && t.rust
        && t.kind == TypeKind::Object
    {
        objs.insert(t.name.clone());
        return;
    }
    if let Some(t) = c.type_def(base)
        && t.rust
        && t.kind == TypeKind::Record
        && records.insert(t.name.clone())
    {
        for f in c.fields_of(t) {
            if matches!(types::field(c, &f.ty), Ok(RustField::Data(_) | RustField::DataOrCallback(_))) {
                collect_output(c, &f.ty, records, enums, opaques, None);
            }
        }
    }
}

/// Emits `records/mod.rs`, `records/enums.rs` (when needed), and `records/part_N.rs`.
pub(super) fn runtime_record_files(c: &Contract, services: &[&Service]) -> Result<Vec<(String, String)>, String> {
    let types = collect_types(c, services)?;
    let web_services: Vec<&Service> = services
        .iter()
        .copied()
        .filter(|s| !DESKTOP_ONLY_SERVICES.contains(&s.name.as_str()))
        .collect();
    let web_types = collect_types(c, &web_services)?;
    let mut files = Vec::new();
    let mut mods = Vec::new();
    let mut reexports = Vec::new();

    let all_enums: BTreeSet<&str> =
        types.sync_enums.iter().chain(&types.async_enums).map(String::as_str).collect();
    if !all_enums.is_empty() {
        let mut o = generated_out("Directional PsychoScript encoders for bound contract string enums.");
        o.line("use opencode_plugin_spec as spec;");
        o.line("use rune_psychoscript::Data;");
        o.line("use rune_psychoscript::bridge::{HostCtx, Val};");
        o.blank();
        o.line("use crate::bindings::{EncodeData, EncodeVal};");
        for ename in all_enums {
            emit_simple_encoders(
                &mut o,
                ename,
                types
                    .sync_enums
                    .contains(ename)
                    .then_some(("ctx", "ctx.new_str(self.as_str())", !web_types.sync_enums.contains(ename))),
                types
                    .async_enums
                    .contains(ename)
                    .then_some(("Data::String(self.as_str().to_owned())", !web_types.async_enums.contains(ename))),
            );
        }
        mods.push("enums".to_owned());
        files.push(("records/enums.rs".to_owned(), o.finish()));
    }

    let all_opaques: BTreeSet<&str> =
        types.sync_opaques.iter().chain(&types.async_opaques).map(String::as_str).collect();
    if !all_opaques.is_empty() || !types.object_handles.is_empty() {
        let mut o = generated_out("Directional encoders for opaque numeric handles and static key tables for bound host objects.");
        o.line("use opencode_plugin_spec as spec;");
        o.line("use rune_psychoscript::Data;");
        o.line("use rune_psychoscript::bridge::{HostCtx, Key, Val};");
        o.blank();
        o.line("use crate::bindings::{EncodeData, EncodeVal};");
        for hname in all_opaques {
            emit_simple_encoders(
                &mut o,
                hname,
                types
                    .sync_opaques
                    .contains(hname)
                    .then_some(("_ctx", "Val::from(self.0)", !web_types.sync_opaques.contains(hname))),
                types
                    .async_opaques
                    .contains(hname)
                    .then_some(("Data::Integer(i64::from(self.0))", !web_types.async_opaques.contains(hname))),
            );
        }
        for oname in &types.object_handles {
            let Some(t) = c.type_def(oname) else { continue };
            let mod_name = snake(&t.name);
            o.blank();
            o.line(&format!("/// Static member keys for host object `{}` (zero dynamic key interning).", t.name));
            if !web_types.object_handles.contains(oname) {
                o.line("#[cfg(not(target_arch = \"wasm32\"))]");
            }
            o.line(&format!("pub mod {mod_name} {{"));
            o.line("    use rune_psychoscript::bridge::Key;");
            for m in &t.members {
                o.line(&format!("    pub const KEY_{}: Key = Key::new(\"{}\");", upper(&m.name), m.name));
            }
            o.line("}");
        }
        mods.push("handles".to_owned());
        reexports.push("handles".to_owned());
        files.push(("records/handles.rs".to_owned(), o.finish()));
    }

    let emitted_records: BTreeSet<&str> = types
        .field_decode_records
        .iter()
        .chain(&types.key_only_records)
        .chain(&types.sync_records)
        .chain(&types.async_records)
        .map(String::as_str)
        .collect();

    let mut chunks: Vec<Vec<String>> = Vec::new();
    let mut cur_blocks: Vec<String> = Vec::new();
    let mut cur_lines: usize = 16;
    for rname in emitted_records {
        let Some(t) = c.type_def(rname) else { continue };
        let mod_desktop_only = !web_types.field_decode_records.contains(rname)
            && !web_types.key_only_records.contains(rname)
            && !web_types.sync_records.contains(rname)
            && !web_types.async_records.contains(rname);
        let block = render_record_block(
            c,
            t,
            mod_desktop_only,
            types.sync_records.contains(rname).then_some(!web_types.sync_records.contains(rname)),
            types.async_records.contains(rname).then_some(!web_types.async_records.contains(rname)),
        )?;
        let block_lines = block.lines().count() + 1;
        if !cur_blocks.is_empty() && cur_lines + block_lines > RECORD_PART_MAX_LINES {
            chunks.push(std::mem::take(&mut cur_blocks));
            cur_lines = 16;
        }
        cur_lines += block_lines;
        cur_blocks.push(block);
    }
    if !cur_blocks.is_empty() {
        chunks.push(cur_blocks);
    }

    for (idx, blocks) in chunks.into_iter().enumerate() {
        let part = format!("part_{}", idx + 1);
        let mut o = generated_out(&format!(
            "Static property keys, field decoders, and directional encoders for bound contract records (part {}).",
            idx + 1
        ));
        o.line("use opencode_plugin_spec as spec;");
        o.line("use rune_psychoscript::bridge::{HostCtx, Key, Val};");
        o.line("use rune_psychoscript::{Data, JsError, JsResult};");
        o.blank();
        o.line("use crate::bindings::{EncodeData, EncodeVal, data_from_pairs, val_from_pairs};");
        for block in blocks {
            o.blank();
            o.line(block.trim_end_matches('\n'));
        }
        mods.push(part.clone());
        reexports.push(part.clone());
        files.push((format!("records/{part}.rs"), o.finish()));
    }

    let mut mod_rs = Out::default();
    head(&mut mod_rs, "Static property keys, field decoders, and directional encoders for bound contract records and enums.");
    mod_rs.line("#![forbid(unsafe_code)]");
    mod_rs.blank();
    for m in &mods {
        mod_rs.line(&format!("mod {m};"));
    }
    if !reexports.is_empty() {
        mod_rs.blank();
        for m in &reexports {
            mod_rs.line(&format!("pub use {m}::*;"));
        }
    }
    files.insert(0, ("records/mod.rs".to_owned(), mod_rs.finish()));
    Ok(files)
}

fn generated_out(doc: &str) -> Out {
    let mut o = Out::default();
    head(&mut o, doc);
    o.line("#![forbid(unsafe_code)]");
    o.line("#![allow(dead_code, unused_imports)]");
    o.blank();
    o
}

fn emit_simple_encoders(
    o: &mut Out,
    name: &str,
    sync_val: Option<(&str, &str, bool)>,
    async_data: Option<(&str, bool)>,
) {
    if let Some((val_ctx, val_body, desktop_only)) = sync_val {
        o.blank();
        if desktop_only {
            o.line("#[cfg(not(target_arch = \"wasm32\"))]");
        }
        o.line(&format!("impl EncodeVal for spec::{name} {{"));
        o.line("    #[inline]");
        o.line(&format!("    fn encode_val(self, {val_ctx}: &mut HostCtx<'_>) -> Val {{"));
        o.line(&format!("        {val_body}"));
        o.line("    }");
        o.line("}");
    }
    if let Some((data_body, desktop_only)) = async_data {
        o.blank();
        if desktop_only {
            o.line("#[cfg(not(target_arch = \"wasm32\"))]");
        }
        o.line(&format!("impl EncodeData for spec::{name} {{"));
        o.line("    #[inline]");
        o.line("    fn encode_data(self) -> Data {");
        o.line(&format!("        {data_body}"));
        o.line("    }");
        o.line("}");
    }
}

fn render_record_block(
    c: &Contract,
    t: &TypeDef,
    mod_desktop_only: bool,
    sync: Option<bool>,
    async_out: Option<bool>,
) -> Result<String, String> {
    let fields = c.fields_of(t);
    let mut data_fields = Vec::with_capacity(fields.len());
    for f in &fields {
        if matches!(
            types::field(c, &f.ty).map_err(|e| format!("{}.{}: {e}", t.name, f.name))?,
            RustField::Data(_) | RustField::DataOrCallback(_)
        ) {
            data_fields.push(f);
        }
    }
    let mod_name = snake(&t.name);
    let mut o = Out::default();
    o.line(&format!("/// Static property keys for `{}` (zero dynamic key interning).", t.name));
    if mod_desktop_only {
        o.line("#[cfg(not(target_arch = \"wasm32\"))]");
    }
    o.line(&format!("pub mod {mod_name} {{"));
    if t.field_decode {
        o.line("    use opencode_plugin_spec as spec;");
        o.line("    use rune_psychoscript::bridge::{HostCtx, Key, Val};");
        o.line("    use rune_psychoscript::{JsError, JsResult};");
    } else {
        o.line("    use rune_psychoscript::bridge::Key;");
    }
    for f in &fields {
        o.line(&format!("    pub const KEY_{}: Key = Key::new(\"{}\");", upper(&f.name), f.name));
    }
    if t.field_decode {
        o.blank();
        o.line(&format!("    /// Reads `{}` directly from a JS object using static keys.", t.name));
        o.line("    #[allow(clippy::field_reassign_with_default)]");
        o.line(&format!("    pub fn decode_fields(ctx: &HostCtx<'_>, obj: Val) -> JsResult<spec::{}> {{", t.name));
        o.line("        if !ctx.is_object(obj) {");
        o.line(&format!("            return Err(JsError::runtime(\"{}: expected object\"));", t.name));
        o.line("        }");
        o.line(&format!("        let mut out = spec::{}::default();", t.name));
        for f in &fields {
            let (inner, _) = sig::strip_optional(&f.ty);
            let field_rs = snake(&f.name);
            let key = format!("KEY_{}", upper(&f.name));
            match inner {
                "string" | "IconName" => {
                    o.line(&format!("        out.{field_rs} = ctx.obj_get(obj, {key}).and_then(|v| ctx.as_str(v));"));
                }
                "integer" => {
                    o.line(&format!("        out.{field_rs} = ctx.obj_get_f64(obj, {key}).filter(|n| n.is_finite()).map(|n| n as i64);"));
                }
                "number" => {
                    o.line(&format!("        out.{field_rs} = ctx.obj_get_f64(obj, {key});"));
                }
                "boolean" => {
                    o.line(&format!("        out.{field_rs} = ctx.obj_get(obj, {key}).and_then(Val::as_bool);"));
                }
                enum_name if c.enum_def(enum_name).is_some_and(|e| e.rust) => {
                    o.line(&format!("        if let Some(raw) = ctx.obj_get(obj, {key}).and_then(|v| ctx.as_str(v)) {{"));
                    o.line(&format!(
                        "            out.{field_rs} = Some(spec::{enum_name}::parse(&raw).ok_or_else(|| JsError::runtime(format!(\"{}: unknown {} {{raw:?}}\")))?);",
                        t.name, f.name
                    ));
                    o.line("        }");
                }
                other => {
                    return Err(format!("{}.{}: unsupported fieldDecode type `{other}`", t.name, f.name));
                }
            }
        }
        o.line("        Ok(out)");
        o.line("    }");
    }
    o.line("}");

    let has_optional = data_fields.iter().any(|f| sig::strip_optional(&f.ty).1);
    if let Some(desktop_only) = sync {
        o.blank();
        if desktop_only {
            o.line("#[cfg(not(target_arch = \"wasm32\"))]");
        }
        o.line(&format!("impl EncodeVal for spec::{} {{", t.name));
        if has_optional {
            o.line("    #[allow(clippy::manual_map)]");
        }
        o.line("    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {");
        if data_fields.is_empty() {
            o.line("        val_from_pairs(ctx, &[])");
        } else {
            o.line("        let pairs = [");
            for f in &data_fields {
                let (_, optional) = sig::strip_optional(&f.ty);
                let field_rs = snake(&f.name);
                let key = format!("{mod_name}::KEY_{}", upper(&f.name));
                if optional {
                    o.line(&format!(
                        "            ({key}, match self.{field_rs} {{ Some(v) => Some(v.encode_val(ctx)), None => None }}),"
                    ));
                } else {
                    o.line(&format!("            ({key}, Some(self.{field_rs}.encode_val(ctx))),"));
                }
            }
            o.line("        ];");
            o.line("        val_from_pairs(ctx, &pairs)");
        }
        o.line("    }");
        o.line("}");
    }
    if let Some(desktop_only) = async_out {
        o.blank();
        if desktop_only {
            o.line("#[cfg(not(target_arch = \"wasm32\"))]");
        }
        o.line(&format!("impl EncodeData for spec::{} {{", t.name));
        if has_optional {
            o.line("    #[allow(clippy::manual_map)]");
        }
        o.line("    fn encode_data(self) -> Data {");
        if data_fields.is_empty() {
            o.line("        data_from_pairs(&mut [])");
        } else {
            o.line("        data_from_pairs(&mut [");
            for f in &data_fields {
                let (_, optional) = sig::strip_optional(&f.ty);
                let field_rs = snake(&f.name);
                let key = format!("{mod_name}::KEY_{}.as_str()", upper(&f.name));
                if optional {
                    o.line(&format!(
                        "            ({key}, match self.{field_rs} {{ Some(v) => Some(v.encode_data()), None => None }}),"
                    ));
                } else {
                    o.line(&format!("            ({key}, Some(self.{field_rs}.encode_data())),"));
                }
            }
            o.line("        ])");
        }
        o.line("    }");
        o.line("}");
    }
    Ok(o.finish())
}
