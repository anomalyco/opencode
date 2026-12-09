//! Generates concrete, `App`-independent PsychoScript record codecs and typed service
//! traits/registrars (`crates/opencode-plugin-runtime/src/generated/`) from `contract.json`.

use std::collections::{BTreeSet, HashSet};

use super::super::Out;
use super::super::model::{Contract, Member, MemberKind, Service, TypeDef, TypeKind};
use super::super::sig::{self, Param};
use super::service_meta::{halves_expr, head, quote_list, signal_names_for, upper};
use super::types::snake;

/// Validates `"fieldDecode": true` records and their usage on `rust: true` services in `contract.json`.
pub fn validate_field_decode(c: &Contract, t: &TypeDef, errors: &mut Vec<String>) {
    if !t.field_decode {
        return;
    }
    if !t.rust || t.kind != TypeKind::Record {
        errors.push(format!("`{}`: `fieldDecode` requires `kind: \"record\"` and `rust: true`", t.name));
        return;
    }
    for f in c.fields_of(t) {
        let (inner, optional) = sig::strip_optional(&f.ty);
        let supported = matches!(inner, "string" | "IconName" | "number" | "integer" | "boolean")
            || c.enum_def(inner).is_some_and(|e| e.rust);
        if !optional || !supported {
            errors.push(format!(
                "{}.{}: `fieldDecode` only supports optional scalar or `rust: true` enum fields, found `{}`",
                t.name, f.name, f.ty
            ));
        }
    }
}

/// Rejects required (`!optional`) uses of `fieldDecode: true` records on `rust: true` service
/// methods so bindings never silently fall back to serde `arg_decode`.
pub fn validate_service_bindings(c: &Contract, errors: &mut Vec<String>) {
    for s in c.services.iter().filter(|s| s.rust) {
        for m in s.members.iter().filter(|m| m.kind == MemberKind::Method) {
            let Some(raw) = &m.sig else { continue };
            let Ok(parsed) = sig::parse_sig(raw) else { continue };
            for p in &parsed.params {
                let (inner, optional) = sig::strip_optional(sig::unwrap_parens(&p.ty));
                if !optional && c.type_def(inner).is_some_and(|t| t.field_decode) {
                    errors.push(format!(
                        "{}.{}: `fieldDecode` record `{inner}` must be optional (`{inner}?`)",
                        s.name, m.name
                    ));
                }
            }
        }
    }
}

/// Concrete PsychoScript record codecs and typed service bindings for `opencode-plugin-runtime`.
pub fn runtime_files(c: &Contract) -> Result<Vec<(String, String)>, String> {
    let services: Vec<&Service> = c.services.iter().filter(|s| s.rust).collect();
    let mut mod_rs = Out::default();
    head(&mut mod_rs, "Generated PsychoScript record codecs and typed host service bindings.");
    mod_rs.line("#![forbid(unsafe_code)]");
    mod_rs.blank();
    mod_rs.line("pub mod records;");
    mod_rs.line("pub mod services;");

    Ok(vec![
        ("mod.rs".to_owned(), mod_rs.finish()),
        ("records.rs".to_owned(), runtime_records(c, &services)?),
        ("services.rs".to_owned(), runtime_services(c, &services)?),
    ])
}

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
        for m in s.members.iter().filter(|m| m.kind == MemberKind::Method) {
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
            collect_output(c, &f.ty, records, enums);
        }
    }
}

fn runtime_records(c: &Contract, services: &[&Service]) -> Result<String, String> {
    let types = collect_types(c, services)?;
    let mut o = Out::default();
    head(&mut o, "Static property keys, field decoders, and directional encoders for bound contract records and enums.");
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

    let all_enums: BTreeSet<&str> = types.sync_enums.iter().chain(&types.async_enums).map(String::as_str).collect();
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

    let emitted_records: BTreeSet<&str> = types
        .field_decode_records
        .iter()
        .chain(&types.sync_records)
        .chain(&types.async_records)
        .map(String::as_str)
        .collect();

    for rname in emitted_records {
        let Some(t) = c.type_def(rname) else { continue };
        let fields = c.fields_of(t);
        let mod_name = snake(&t.name);
        o.blank();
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

        if types.sync_records.contains(rname) {
            o.blank();
            o.line(&format!("impl EncodeVal for spec::{} {{", t.name));
            o.line("    fn encode_val(self, ctx: &mut HostCtx<'_>) -> Val {");
            for f in &fields {
                let (_, optional) = sig::strip_optional(&f.ty);
                let field_rs = snake(&f.name);
                let var = format!("v_{}", field_rs.trim_start_matches("r#"));
                if optional {
                    o.line(&format!("        let {var} = self.{field_rs}.map(|v| v.encode_val(ctx));"));
                } else {
                    o.line(&format!("        let {var} = self.{field_rs}.encode_val(ctx);"));
                }
            }
            o.line(&format!("        record(ctx, {}, |out| {{", fields.len()));
            for f in &fields {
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
        if types.async_records.contains(rname) {
            o.blank();
            o.line(&format!("impl EncodeData for spec::{} {{", t.name));
            o.line("    fn encode_data(self) -> Data {");
            o.line("        let mut out = BTreeMap::new();");
            for f in &fields {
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
    }
    Ok(o.finish())
}

struct ParamCodec {
    rust_ty: String,
    decode_expr: String,
}

fn map_param(c: &Contract, owner: &str, index: usize, p: &Param) -> Result<ParamCodec, String> {
    let (inner, optional) = sig::strip_optional(sig::unwrap_parens(&p.ty));
    if let Some(body) = inner.strip_prefix('{').and_then(|t| t.strip_suffix('}')) {
        let body = body.trim();
        if body == "[string]: any" && optional {
            return Ok(ParamCodec {
                rust_ty: "Option<Val>".to_owned(),
                decode_expr: format!("arg_opt_val(args, {index})"),
            });
        }
        if body == "string" && !optional {
            return Ok(ParamCodec {
                rust_ty: "Vec<String>".to_owned(),
                decode_expr: format!("arg_str_vec(ctx, args, {index})?"),
            });
        }
        return Err(format!("{owner}: unsupported collection param type `{}`", p.ty));
    }
    let (rust_ty, decode_expr) = match (inner, optional) {
        ("string" | "IconName", false) => ("String".to_owned(), format!("arg_str(ctx, args, {index})?")),
        ("string" | "IconName", true) => ("Option<String>".to_owned(), format!("arg_opt_str(ctx, args, {index})?")),
        ("number", false) => ("f64".to_owned(), format!("arg_f64(args, {index})?")),
        ("number", true) => ("Option<f64>".to_owned(), format!("arg_opt_f64(args, {index})?")),
        ("integer", false) => ("i64".to_owned(), format!("arg_i64(args, {index})?")),
        ("integer", true) => ("Option<i64>".to_owned(), format!("arg_opt_i64(args, {index})?")),
        ("boolean", false) => ("bool".to_owned(), format!("arg_bool(args, {index})?")),
        ("boolean", true) => ("Option<bool>".to_owned(), format!("arg_opt_bool(args, {index})?")),
        (name, opt) => {
            if let Some(e) = c.enum_def(name)
                && e.rust
            {
                if opt {
                    (
                        format!("Option<spec::{name}>"),
                        format!("arg_opt_enum(ctx, args, {index}, \"{name}\", spec::{name}::parse)?"),
                    )
                } else {
                    (
                        format!("spec::{name}"),
                        format!("arg_enum(ctx, args, {index}, \"{name}\", spec::{name}::parse)?"),
                    )
                }
            } else if let Some(t) = c.type_def(name)
                && t.rust
                && t.kind == TypeKind::Record
            {
                if t.field_decode {
                    if !opt {
                        return Err(format!(
                            "{owner}: `fieldDecode` record `{name}` must be optional (`{name}?`)"
                        ));
                    }
                    let mod_name = snake(name);
                    (
                        format!("Option<spec::{name}>"),
                        format!(
                            "arg_opt_val(args, {index}).map(|v| records::{mod_name}::decode_fields(ctx, v)).transpose()?"
                        ),
                    )
                } else if opt {
                    (
                        format!("Option<spec::{name}>"),
                        format!("arg_opt_record::<spec::{name}>(ctx, args, {index}, \"{name}\")?"),
                    )
                } else {
                    (
                        format!("spec::{name}"),
                        format!("arg_decode::<spec::{name}>(ctx, args, {index}, \"{name}\")?"),
                    )
                }
            } else {
                return Err(format!(
                    "{owner}: unsupported param type `{}` (mark referenced record/enum `rust: true`)",
                    p.ty
                ));
            }
        }
    };
    Ok(ParamCodec { rust_ty, decode_expr })
}

struct SyncReturn {
    rust_ty: String,
    uses_encoded: bool,
}

fn map_sync_return(c: &Contract, owner: &str, ret: &str) -> Result<SyncReturn, String> {
    let ret = ret.trim();
    if ret.is_empty() || ret == "()" {
        return Ok(SyncReturn { rust_ty: "()".to_owned(), uses_encoded: false });
    }
    let (inner, optional) = sig::strip_optional(sig::unwrap_parens(ret));
    if let Some(body) = inner.strip_prefix('{').and_then(|t| t.strip_suffix('}')) {
        let body = body.trim();
        let elem = map_plain_value_type(c, owner, body)?;
        let base = if optional { format!("Option<Vec<{elem}>>") } else { format!("Vec<{elem}>") };
        return Ok(SyncReturn { rust_ty: format!("Encoded<{base}>"), uses_encoded: true });
    }
    match (inner, optional) {
        ("boolean", false) => Ok(SyncReturn { rust_ty: "bool".to_owned(), uses_encoded: false }),
        ("boolean", true) => Ok(SyncReturn { rust_ty: "Option<bool>".to_owned(), uses_encoded: false }),
        ("number", false) => Ok(SyncReturn { rust_ty: "f64".to_owned(), uses_encoded: false }),
        ("number", true) => Ok(SyncReturn { rust_ty: "Option<f64>".to_owned(), uses_encoded: false }),
        ("integer", false) => Ok(SyncReturn { rust_ty: "i64".to_owned(), uses_encoded: false }),
        ("integer", true) => Ok(SyncReturn { rust_ty: "Option<i64>".to_owned(), uses_encoded: false }),
        ("string" | "IconName", false) => Ok(SyncReturn { rust_ty: "Encoded<String>".to_owned(), uses_encoded: true }),
        ("string" | "IconName", true) => Ok(SyncReturn { rust_ty: "Option<String>".to_owned(), uses_encoded: false }),
        (name, opt) => {
            if let Some(e) = c.enum_def(name)
                && e.rust
            {
                let rust_ty = if opt { format!("Option<spec::{name}>") } else { format!("spec::{name}") };
                Ok(SyncReturn { rust_ty, uses_encoded: false })
            } else if let Some(t) = c.type_def(name)
                && t.rust
                && t.kind == TypeKind::Record
            {
                let base = if opt { format!("Option<spec::{name}>") } else { format!("spec::{name}") };
                Ok(SyncReturn { rust_ty: format!("Encoded<{base}>"), uses_encoded: true })
            } else {
                Err(format!("{owner}: unsupported sync return type `{ret}` (mark referenced record/enum `rust: true`)"))
            }
        }
    }
}

/// True only when `name` is an opaque/object host handle or a record containing one (or `buffer`).
/// Plain data records missing `rust: true` return `false` so codegen errors instead of silently falling back to `Data`.
fn contains_opaque_handle<'a>(c: &'a Contract, name: &'a str, seen: &mut HashSet<&'a str>) -> bool {
    if !seen.insert(name) {
        return false;
    }
    let Some(t) = c.type_def(name) else { return false };
    match t.kind {
        TypeKind::Opaque | TypeKind::Object => true,
        TypeKind::Record => c.fields_of(t).iter().any(|f| {
            let (inner, _) = sig::strip_optional(sig::unwrap_parens(&f.ty));
            inner == "buffer" || c.type_def(inner).is_some_and(|sub| contains_opaque_handle(c, sub.name.as_str(), seen))
        }),
        _ => false,
    }
}

fn map_async_return(c: &Contract, owner: &str, ret: &str) -> Result<String, String> {
    let ret = ret.trim();
    if ret.is_empty() || ret == "()" {
        return Ok("()".to_owned());
    }
    let (inner, optional) = sig::strip_optional(sig::unwrap_parens(ret));
    if let Some(body) = inner.strip_prefix('{').and_then(|t| t.strip_suffix('}')) {
        let body = body.trim();
        let elem = map_plain_value_type(c, owner, body)?;
        return Ok(if optional { format!("Option<Vec<{elem}>>") } else { format!("Vec<{elem}>") });
    }
    match map_plain_value_type(c, owner, inner) {
        Ok(ty) => Ok(if optional { format!("Option<{ty}>") } else { ty }),
        Err(_) if contains_opaque_handle(c, inner, &mut HashSet::new()) => Ok("Data".to_owned()),
        Err(e) => Err(e),
    }
}

fn map_plain_value_type(c: &Contract, owner: &str, ty: &str) -> Result<String, String> {
    match ty {
        "string" | "IconName" => Ok("String".to_owned()),
        "number" => Ok("f64".to_owned()),
        "integer" => Ok("i64".to_owned()),
        "boolean" => Ok("bool".to_owned()),
        name if c.enum_def(name).is_some_and(|e| e.rust) => Ok(format!("spec::{name}")),
        name if c.type_def(name).is_some_and(|t| t.rust && t.kind == TypeKind::Record) => Ok(format!("spec::{name}")),
        other => Err(format!("{owner}: unsupported value type `{other}` (mark it `rust: true`)")),
    }
}

fn runtime_services(c: &Contract, services: &[&Service]) -> Result<String, String> {
    let mut o = Out::default();
    head(&mut o, "Typed PsychoScript host service traits, static key tables, and registrars.");
    o.line("#![forbid(unsafe_code)]");
    o.line("#![allow(dead_code, unused_imports)]");
    o.blank();
    o.line("use std::rc::Rc;");
    o.blank();
    o.line("use opencode_plugin_spec as spec;");
    o.line("use rune_psychoscript::bridge::{HostCtx, Key, Val};");
    o.line("use rune_psychoscript::{Data, JsResult};");
    o.blank();
    o.line("use crate::bindings::{");
    o.line("    EncodeVal, Encoded, TypedCompleter, arg_enum, arg_opt_enum, arg_opt_record, arg_opt_val,");
    o.line("    check_method_half, check_service_half,");
    o.line("};");
    o.line("use crate::generated::records;");
    o.line("use crate::js::{");
    o.line("    arg_bool, arg_decode, arg_f64, arg_i64, arg_opt_bool, arg_opt_f64, arg_opt_i64,");
    o.line("    arg_opt_str, arg_str, arg_str_vec, async_method, method,");
    o.line("};");

    for s in services {
        emit_service_mod(&mut o, c, s)?;
    }
    Ok(o.finish())
}

fn emit_service_mod(o: &mut Out, c: &Contract, s: &Service) -> Result<(), String> {
    let mod_name = snake(&s.name);
    let methods: Vec<&Member> = s.members.iter().filter(|m| m.kind == MemberKind::Method).collect();
    let fields: Vec<&Member> = s.members.iter().filter(|m| m.kind == MemberKind::Field).collect();
    let per_half: Vec<Vec<&str>> = s.halves.iter().map(|h| signal_names_for(s, h)).collect();
    let uniform_signals = per_half.windows(2).all(|w| w[0] == w[1]);

    o.blank();
    o.line(&format!("/// Typed host bindings for the `{}` service.", s.name));
    o.line(&format!("pub mod {mod_name} {{"));
    o.line("    use super::*;");
    o.blank();
    o.line(&format!("    pub const SERVICE: &str = \"{}\";", s.name));
    o.line(&format!("    pub const HALVES: &[spec::Half] = {};", halves_expr(&s.halves, "spec::Half")));
    if uniform_signals {
        let sigs = per_half.first().map(Vec::as_slice).unwrap_or(&[]);
        o.line(&format!("    pub const SIGNALS: &[&str] = &[{}];", quote_list(sigs)));
    } else {
        o.line("    pub const fn signals(half: spec::Half) -> &'static [&'static str] {");
        o.line("        match half {");
        o.line(&format!("            spec::Half::Window => &[{}],", quote_list(&signal_names_for(s, "window"))));
        o.line(&format!("            spec::Half::App => &[{}],", quote_list(&signal_names_for(s, "app"))));
        o.line("        }");
        o.line("    }");
    }
    for f in &fields {
        o.line(&format!("    pub const KEY_{}: Key = Key::new(\"{}\");", upper(&f.name), f.name));
    }
    for m in &methods {
        o.line(&format!("    pub const KEY_{}: Key = Key::new(\"{}\");", upper(&m.name), m.name));
        if !m.halves.is_empty() {
            o.line(&format!(
                "    pub const HALVES_{}: &[spec::Half] = {};",
                upper(&m.name),
                halves_expr(&m.halves, "spec::Half")
            ));
        }
    }
    o.blank();
    o.line(&format!("    /// Typed host implementation trait for `{}`.", s.name));
    o.line("    pub trait Service: 'static {");

    struct ParsedMethod<'a> {
        member: &'a Member,
        rs_name: String,
        params: Vec<(String, ParamCodec)>,
        sync_ret: Option<SyncReturn>,
        async_ret: Option<String>,
    }

    let mut parsed_methods = Vec::with_capacity(methods.len());
    for m in &methods {
        let owner = format!("{}.{}", s.name, m.name);
        let raw_sig = m.sig.as_deref().ok_or_else(|| format!("{owner}: missing sig"))?;
        let parsed = sig::parse_sig(raw_sig).map_err(|e| format!("{owner}: {e}"))?;
        let mut params = Vec::with_capacity(parsed.params.len());
        for (i, p) in parsed.params.iter().enumerate() {
            let pname = p.name.as_deref().map(snake).unwrap_or_else(|| format!("arg{i}"));
            let codec = map_param(c, &owner, i, p)?;
            params.push((pname, codec));
        }
        let rs_name = snake(&m.name);
        let mut sig_args = vec!["&self".to_owned(), "ctx: &mut HostCtx<'_>".to_owned()];
        for (pname, codec) in &params {
            sig_args.push(format!("{pname}: {}", codec.rust_ty));
        }
        o.line(&format!("        /// {}", m.doc));
        if m.yields {
            let async_ty = map_async_return(c, &owner, &parsed.ret)?;
            sig_args.push(format!("done: TypedCompleter<{async_ty}>"));
            o.line(&format!("        fn {rs_name}({}) -> JsResult<()>;", sig_args.join(", ")));
            parsed_methods.push(ParsedMethod {
                member: m,
                rs_name,
                params,
                sync_ret: None,
                async_ret: Some(async_ty),
            });
        } else {
            let sync_ret = map_sync_return(c, &owner, &parsed.ret)?;
            o.line(&format!("        fn {rs_name}({}) -> JsResult<{}>;", sig_args.join(", "), sync_ret.rust_ty));
            parsed_methods.push(ParsedMethod {
                member: m,
                rs_name,
                params,
                sync_ret: Some(sync_ret),
                async_ret: None,
            });
        }
    }
    o.line("    }");
    o.blank();
    o.line(&format!(
        "    /// Registers all `{}` methods on `obj` using static keys after checking `half`.",
        s.name
    ));
    o.line("    pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {");
    o.line("        check_service_half(SERVICE, HALVES, half)?;");
    let count = parsed_methods.len();
    for (idx, pm) in parsed_methods.iter().enumerate() {
        let is_last = idx + 1 == count;
        let handle = if is_last {
            "svc".to_owned()
        } else {
            let name = format!("svc_{idx}");
            o.line(&format!("        let {name} = Rc::clone(&svc);"));
            name
        };
        let key = format!("KEY_{}", upper(&pm.member.name));
        let args_ident = if pm.params.is_empty() { "_args" } else { "args" };
        let locals: Vec<String> = (0..pm.params.len()).map(|i| format!("p{i}")).collect();
        let call_args: Vec<&str> = std::iter::once("ctx")
            .chain(locals.iter().map(String::as_str))
            .collect();
        if pm.async_ret.is_some() {
            o.line(&format!("        async_method(ctx, obj, {key}.as_str(), move |ctx, {args_ident}, done| {{"));
            if !pm.member.halves.is_empty() {
                let mh = format!("HALVES_{}", upper(&pm.member.name));
                o.line(&format!("            check_method_half(SERVICE, {key}.as_str(), HALVES, {mh}, half)?;"));
            }
            for (i, (_, codec)) in pm.params.iter().enumerate() {
                o.line(&format!("            let p{i} = {};", codec.decode_expr));
            }
            o.line(&format!(
                "            {handle}.{}({}, TypedCompleter::new(done))",
                pm.rs_name,
                call_args.join(", ")
            ));
            o.line("        })?;");
        } else if let Some(sr) = &pm.sync_ret {
            o.line(&format!("        method(ctx, obj, {key}.as_str(), move |ctx, {args_ident}| {{"));
            if !pm.member.halves.is_empty() {
                let mh = format!("HALVES_{}", upper(&pm.member.name));
                o.line(&format!("            check_method_half(SERVICE, {key}.as_str(), HALVES, {mh}, half)?;"));
            }
            for (i, (_, codec)) in pm.params.iter().enumerate() {
                o.line(&format!("            let p{i} = {};", codec.decode_expr));
            }
            let call = format!("{handle}.{}({})?", pm.rs_name, call_args.join(", "));
            if sr.uses_encoded {
                o.line(&format!("            Ok({call}.into_val(ctx))"));
            } else {
                o.line(&format!("            Ok({call}.encode_val(ctx))"));
            }
            o.line("        });");
        }
    }
    o.line("        Ok(())");
    o.line("    }");
    o.line("}");
    Ok(())
}
