//! Generates static property keys, direct `fieldDecode` readers, and directional
//! `EncodeVal` / `EncodeData` impls under `crates/opencode-plugin-runtime/src/generated/records/`.
//! Splits record impls across line-bounded `part_N.rs` files so every generated file stays well
//! under the workspace 800-line ceiling.

use std::collections::BTreeSet;

use super::super::Out;
use super::super::model::{Contract, MemberKind, Service, TypeDef, TypeKind};
use super::super::sig;
use super::service_meta::{head, upper};
use super::types::{self, RustField, snake};

/// Soft per-file ceiling for `records/part_N.rs` (leaves wide headroom below the 800-line cap).
const RECORD_PART_MAX_LINES: usize = 450;

#[derive(Default)]
struct TypeSet {
    field_decode_records: BTreeSet<String>,
    sync_records: BTreeSet<String>,
    async_records: BTreeSet<String>,
    sync_enums: BTreeSet<String>,
    async_enums: BTreeSet<String>,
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
                    && t.field_decode
                    && t.kind == TypeKind::Record
                {
                    set.field_decode_records.insert(t.name.clone());
                }
            }
            if m.yields {
                collect_output(c, &parsed.ret, &mut set.async_records, &mut set.async_enums);
            } else {
                collect_output(c, &parsed.ret, &mut set.sync_records, &mut set.sync_enums);
            }
        }
    }
    Ok(set)
}

fn collect_output(c: &Contract, ty: &str, records: &mut BTreeSet<String>, enums: &mut BTreeSet<String>) {
    if sig::is_function(ty) {
        return;
    }
    let (inner, _) = sig::strip_optional(sig::unwrap_parens(ty));
    if let Some(body) = inner.strip_prefix('{').and_then(|t| t.strip_suffix('}')) {
        let body = body.trim();
        let elem = body.strip_prefix("[string]:").map(str::trim).unwrap_or(body);
        collect_output(c, elem, records, enums);
        return;
    }
    if let Some(e) = c.enum_def(inner)
        && e.rust
    {
        enums.insert(e.name.clone());
        return;
    }
    if let Some(t) = c.type_def(inner)
        && t.rust
        && t.kind == TypeKind::Record
        && records.insert(t.name.clone())
    {
        for f in c.fields_of(t) {
            if matches!(types::field(c, &f.ty), Ok(RustField::Data(_) | RustField::DataOrCallback(_))) {
                collect_output(c, &f.ty, records, enums);
            }
        }
    }
}

/// Emits `records/mod.rs`, `records/enums.rs` (when needed), and `records/part_N.rs`.
pub(super) fn runtime_record_files(c: &Contract, services: &[&Service]) -> Result<Vec<(String, String)>, String> {
    let types = collect_types(c, services)?;
    let mut files = Vec::new();
    let mut mods = Vec::new();
    let mut reexports = Vec::new();

    let all_enums: BTreeSet<&str> =
        types.sync_enums.iter().chain(&types.async_enums).map(String::as_str).collect();
    if !all_enums.is_empty() {
        let mut o = Out::default();
        head(&mut o, "Directional PsychoScript encoders for bound contract string enums.");
        o.line("#![forbid(unsafe_code)]");
        o.line("#![allow(dead_code, unused_imports)]");
        o.blank();
        o.line("use opencode_plugin_spec as spec;");
        o.line("use rune_psychoscript::Data;");
        o.line("use rune_psychoscript::bridge::{HostCtx, Val};");
        o.blank();
        o.line("use crate::bindings::{EncodeData, EncodeVal};");
        for ename in all_enums {
            if types.sync_enums.contains(ename) {
                o.blank();
                o.line(&format!("impl EncodeVal for spec::{ename} {{"));
                o.line("    #[inline]");
                o.line("    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {");
                o.line("        ctx.new_str(self.as_str())");
                o.line("    }");
                o.line("}");
            }
            if types.async_enums.contains(ename) {
                o.blank();
                o.line(&format!("impl EncodeData for spec::{ename} {{"));
                o.line("    #[inline]");
                o.line("    fn encode_data(self) -> Data {");
                o.line("        Data::String(self.as_str().to_owned())");
                o.line("    }");
                o.line("}");
            }
        }
        mods.push("enums".to_owned());
        files.push(("records/enums.rs".to_owned(), o.finish()));
    }

    let emitted_records: BTreeSet<&str> = types
        .field_decode_records
        .iter()
        .chain(&types.sync_records)
        .chain(&types.async_records)
        .map(String::as_str)
        .collect();

    let mut chunks: Vec<Vec<String>> = Vec::new();
    let mut cur_blocks: Vec<String> = Vec::new();
    let mut cur_lines: usize = 16;
    for rname in emitted_records {
        let Some(t) = c.type_def(rname) else { continue };
        let block = render_record_block(
            c,
            t,
            types.sync_records.contains(rname),
            types.async_records.contains(rname),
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
        let mut o = Out::default();
        head(
            &mut o,
            &format!(
                "Static property keys, field decoders, and directional encoders for bound contract records (part {}).",
                idx + 1
            ),
        );
        o.line("#![forbid(unsafe_code)]");
        o.line("#![allow(dead_code, unused_imports)]");
        o.blank();
        o.line("use std::collections::BTreeMap;");
        o.blank();
        o.line("use opencode_plugin_spec as spec;");
        o.line("use rune_psychoscript::bridge::{HostCtx, Key, Val};");
        o.line("use rune_psychoscript::{Data, JsError, JsResult};");
        o.blank();
        o.line("use crate::bindings::{EncodeData, EncodeVal};");
        o.line("use crate::js::record;");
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

fn render_record_block(c: &Contract, t: &TypeDef, sync: bool, async_out: bool) -> Result<String, String> {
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
                    o.line(&format!("        out.{field_rs} = ctx.obj_get_f64(obj, {key}).map(|n| n as i64);"));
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

    if sync {
        o.blank();
        o.line(&format!("impl EncodeVal for spec::{} {{", t.name));
        o.line("    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {");
        for f in &data_fields {
            let (_, optional) = sig::strip_optional(&f.ty);
            let field_rs = snake(&f.name);
            let var = format!("v_{}", field_rs.trim_start_matches("r#"));
            if optional {
                o.line(&format!("        let {var} = self.{field_rs}.map(|v| v.encode_val(ctx));"));
            } else {
                o.line(&format!("        let {var} = self.{field_rs}.encode_val(ctx);"));
            }
        }
        o.line(&format!("        record(ctx, {}, |out| {{", data_fields.len()));
        for f in &data_fields {
            let (_, optional) = sig::strip_optional(&f.ty);
            let field_rs = snake(&f.name);
            let var = format!("v_{}", field_rs.trim_start_matches("r#"));
            let key = format!("{mod_name}::KEY_{}", upper(&f.name));
            if optional {
                o.line(&format!("            if let Some(v) = {var} {{ out.key_val({key}, v); }}"));
            } else {
                o.line(&format!("            out.key_val({key}, {var});"));
            }
        }
        o.line("        })");
        o.line("    }");
        o.line("}");
    }
    if async_out {
        o.blank();
        o.line(&format!("impl EncodeData for spec::{} {{", t.name));
        o.line("    fn encode_data(self) -> Data {");
        o.line("        let mut out = BTreeMap::new();");
        for f in &data_fields {
            let (_, optional) = sig::strip_optional(&f.ty);
            let field_rs = snake(&f.name);
            let key = format!("{mod_name}::KEY_{}.as_str()", upper(&f.name));
            if optional {
                o.line(&format!("        if let Some(v) = self.{field_rs} {{ out.insert({key}.to_owned(), v.encode_data()); }}"));
            } else {
                o.line(&format!("        out.insert({key}.to_owned(), self.{field_rs}.encode_data());"));
            }
        }
        o.line("        Data::Map(out)");
        o.line("    }");
        o.line("}");
    }
    Ok(o.finish())
}
