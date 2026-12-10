//! Generates concrete, `App`-independent PsychoScript record codecs and typed service
//! traits/registrars (`crates/opencode-plugin-runtime/src/generated/`) from `contract.json`.

use std::collections::HashSet;

use super::super::Out;
use super::super::check::generic_names;
use super::super::model::{Contract, Member, MemberKind, Service, TypeDef, TypeKind};
use super::super::sig::{self, Param};
use super::record_codecs::runtime_record_files;
use super::service_meta::{halves_expr, head, quote_list, signal_names_for, upper};
use super::types::{self, RustField, snake};

/// Validates `rust: true` / `rustRepr` metadata on opaque handle types.
pub fn validate_handle_type(t: &TypeDef, errors: &mut Vec<String>) {
    if t.rust_repr.is_some() && (t.kind != TypeKind::Opaque || !t.rust) {
        errors.push(format!("`{}`: `rustRepr` is only allowed on `kind: \"opaque\"` types with `rust: true`", t.name));
        return;
    }
    if t.kind == TypeKind::Opaque && t.rust && t.rust_repr.as_deref() != Some("u32") {
        errors.push(format!(
            "`{}`: `kind: \"opaque\"` with `rust: true` requires `rustRepr: \"u32\"`",
            t.name
        ));
    }
}

/// Returns `true` when `ty` is a `buffer | string` or `string | buffer` union.
pub(super) fn is_bytes_or_str_union(ty: &str) -> bool {
    let arms = sig::split_top(sig::unwrap_parens(ty), '|');
    matches!(
        arms.as_slice(),
        [a, b] if matches!((a.trim(), b.trim()), ("buffer", "string") | ("string", "buffer"))
    )
}

/// Strips trailing generic arguments from a contract type name (`StoreValue<T>` -> `StoreValue`).
pub(super) fn strip_generic_args(ty: &str) -> &str {
    ty.split_once('<').map_or(ty, |(base, _)| base.trim())
}

/// Returns `true` when `name` is a `u32` opaque handle marked `rust: true`.
pub(super) fn is_rust_u32_opaque(c: &Contract, name: &str) -> bool {
    c.type_def(name).is_some_and(|t| t.rust && t.kind == TypeKind::Opaque && t.rust_repr.as_deref() == Some("u32"))
}

/// Returns `true` when `name` is a contract record that directly or transitively holds any
/// callback, data-or-callback, or handle/buffer field (so input decoding must pair `T` with its raw `Val`).
pub(super) fn record_has_non_data<'a>(c: &'a Contract, name: &'a str, seen: &mut HashSet<&'a str>) -> bool {
    if !seen.insert(name) {
        return false;
    }
    let Some(t) = c.type_def(name) else { return false };
    if t.kind != TypeKind::Record {
        return false;
    }
    c.fields_of(t).iter().any(|f| match types::field(c, &f.ty) {
        Ok(RustField::Callback | RustField::DataOrCallback(_) | RustField::Handle) => true,
        Ok(RustField::Data(_)) => type_refs_non_data_record(c, &f.ty, seen),
        Err(_) => false,
    })
}

fn type_refs_non_data_record<'a>(c: &'a Contract, ty: &str, seen: &mut HashSet<&'a str>) -> bool {
    let (inner, _) = sig::strip_optional(sig::unwrap_parens(ty));
    if let Some(body) = inner.strip_prefix('{').and_then(|t| t.strip_suffix('}')) {
        let body = body.trim();
        let elem = body.strip_prefix("[string]:").map(str::trim).unwrap_or(body);
        return type_refs_non_data_record(c, elem, seen);
    }
    c.type_def(inner).is_some_and(|sub| record_has_non_data(c, sub.name.as_str(), seen))
}

/// Validates `"fieldDecode": true` records in `contract.json`.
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

/// Validates `rust: true` services, per-method `rust: false` opt-outs (rejecting stale, redundant,
/// or misplaced entries), and `fieldDecode` optionality on bound methods.
pub fn validate_service_bindings(c: &Contract, errors: &mut Vec<String>) {
    for s in &c.services {
        if let Some(reason) = s.rust_reason.as_deref() {
            if s.rust {
                errors.push(format!("{}: `rustReason` on a service requires `rust: false`", s.name));
            } else if reason.trim().is_empty() {
                errors.push(format!("{}: `rustReason` must not be empty", s.name));
            }
        }
        for m in &s.members {
            let has_opt = m.rust.is_some() || m.rust_reason.is_some();
            if has_opt && m.kind != MemberKind::Method {
                errors.push(format!(
                    "{}.{}: `rust` and `rustReason` are only allowed on service methods",
                    s.name, m.name
                ));
                continue;
            }
            if has_opt && !s.rust {
                errors.push(format!(
                    "{}.{}: `rust` and `rustReason` are only allowed when service `{}` has `rust: true`",
                    s.name, m.name, s.name
                ));
            }
        }
        if !s.rust {
            continue;
        }
        let mut bound_count = 0usize;
        for m in s.members.iter().filter(|m| m.kind == MemberKind::Method) {
            match m.rust {
                Some(true) => {
                    errors.push(format!(
                        "{}.{}: redundant `rust: true` (methods inherit `rust: true` from `{}`; omit it or set `rust: false`)",
                        s.name, m.name, s.name
                    ));
                    bound_count += 1;
                }
                Some(false) => {
                    let reason = m.rust_reason.as_deref().map(str::trim);
                    if let Some("") = reason {
                        errors.push(format!("{}.{}: `rustReason` must not be empty", s.name, m.name));
                        continue;
                    }
                    let bindable = can_bind_method(c, s, m).is_ok();
                    match (bindable, reason) {
                        (true, None) => errors.push(format!(
                            "{}.{}: stale `rust: false` opt-out (signature is supported by codegen); remove `rust: false` or document the legacy quirk in `rustReason`",
                            s.name, m.name
                        )),
                        (false, Some(_)) => errors.push(format!(
                            "{}.{}: remove redundant `rustReason` because the signature is already unsupported by codegen (keeps opt-out auto-checkable)",
                            s.name, m.name
                        )),
                        _ => {}
                    }
                }
                None => {
                    if m.rust_reason.is_some() {
                        errors.push(format!(
                            "{}.{}: `rustReason` requires `rust: false`",
                            s.name, m.name
                        ));
                    }
                    bound_count += 1;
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
        if bound_count == 0 {
            errors.push(format!(
                "{}: `rust: true` service has no generated methods (every method is opted out with `rust: false`)",
                s.name
            ));
        }
    }
}

fn can_bind_method(c: &Contract, s: &Service, m: &Member) -> Result<(), String> {
    let owner = format!("{}.{}", s.name, m.name);
    let raw = m.sig.as_deref().ok_or_else(|| format!("{owner}: missing sig"))?;
    let parsed = sig::parse_sig(raw).map_err(|e| format!("{owner}: {e}"))?;
    let generics = generic_names(m.generics.as_deref());
    for (i, p) in parsed.params.iter().enumerate() {
        let _ = map_param(c, &owner, &generics, i, p)?;
    }
    if m.yields {
        let _ = map_async_return(c, &owner, &parsed.ret)?;
    } else {
        let _ = map_sync_return(c, &owner, &parsed.ret)?;
    }
    Ok(())
}

/// Concrete PsychoScript record codecs and per-service typed bindings for `opencode-plugin-runtime`.
pub fn runtime_files(c: &Contract) -> Result<Vec<(String, String)>, String> {
    let services: Vec<&Service> = c.services.iter().filter(|s| s.rust).collect();
    let mut mod_rs = Out::default();
    head(&mut mod_rs, "Generated PsychoScript record codecs and typed host service bindings.");
    mod_rs.line("#![forbid(unsafe_code)]");
    mod_rs.blank();
    mod_rs.line("pub mod records;");
    mod_rs.line("pub mod services;");

    let mut files = vec![("mod.rs".to_owned(), mod_rs.finish())];
    files.extend(runtime_record_files(c, &services)?);
    files.extend(runtime_service_files(c, &services)?);
    Ok(files)
}

struct ParamCodec {
    rust_ty: String,
    decode_expr: String,
}

fn map_param(c: &Contract, owner: &str, generics: &[String], index: usize, p: &Param) -> Result<ParamCodec, String> {
    if p.name.is_none() && (p.ty.starts_with("...") || p.ty.ends_with("...")) {
        if p.ty.trim() == "...any" {
            return Ok(ParamCodec {
                rust_ty: "Vec<Val>".to_owned(),
                decode_expr: format!("arg_rest_vals(args, {index})"),
            });
        }
        return Err(format!("{owner}: variadic rest param `{}` is not supported", p.ty));
    }
    let (inner, optional) = sig::strip_optional(sig::unwrap_parens(&p.ty));
    if generics.iter().any(|g| g == inner) || inner == "any" {
        return Ok(if optional {
            ParamCodec { rust_ty: "Option<Val>".to_owned(), decode_expr: format!("arg_opt_val(args, {index})") }
        } else {
            ParamCodec { rust_ty: "Val".to_owned(), decode_expr: format!("arg_val(args, {index})") }
        });
    }
    if is_bytes_or_str_union(inner) {
        return Ok(if optional {
            ParamCodec { rust_ty: "Option<Vec<u8>>".to_owned(), decode_expr: format!("arg_opt_bytes(ctx, args, {index})?") }
        } else {
            ParamCodec { rust_ty: "Vec<u8>".to_owned(), decode_expr: format!("arg_bytes(ctx, args, {index})?") }
        });
    }
    if let Some(body) = inner.strip_prefix('{').and_then(|t| t.strip_suffix('}')) {
        let body = body.trim();
        if body == "[string]: any" && optional {
            return Ok(ParamCodec {
                rust_ty: "Option<Val>".to_owned(),
                decode_expr: format!("arg_opt_val(args, {index})"),
            });
        }
        if body == "string" {
            return Ok(if optional {
                ParamCodec {
                    rust_ty: "Option<Vec<String>>".to_owned(),
                    decode_expr: format!("arg_opt_str_vec(ctx, args, {index})?"),
                }
            } else {
                ParamCodec {
                    rust_ty: "Vec<String>".to_owned(),
                    decode_expr: format!("arg_str_vec(ctx, args, {index})?"),
                }
            });
        }
        if !optional
            && let Some(t) = c.type_def(body)
            && t.rust
            && t.kind == TypeKind::Record
            && !t.field_decode
            && !record_has_non_data(c, body, &mut HashSet::new())
        {
            return Ok(ParamCodec {
                rust_ty: format!("Vec<spec::{body}>"),
                decode_expr: format!("arg_record_vec::<spec::{body}>(ctx, args, {index}, \"{body}\")?"),
            });
        }
        return Err(format!("{owner}: unsupported collection param type `{}`", p.ty));
    }
    let (rust_ty, decode_expr) = match (inner, optional) {
        ("string" | "IconName" | "Color", false) => ("String".to_owned(), format!("arg_str(ctx, args, {index})?")),
        ("string" | "IconName" | "Color", true) => ("Option<String>".to_owned(), format!("arg_opt_str(ctx, args, {index})?")),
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
            } else if is_rust_u32_opaque(c, name) {
                if opt {
                    (
                        format!("Option<spec::{name}>"),
                        format!("arg_opt_u64(args, {index})?.map(|n| spec::{name}(n as u32))"),
                    )
                } else {
                    (
                        format!("spec::{name}"),
                        format!("spec::{name}(arg_u64(args, {index})? as u32)"),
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
                } else if record_has_non_data(c, name, &mut HashSet::new()) {
                    if opt {
                        (
                            format!("Option<RecordWithRaw<spec::{name}>>"),
                            format!("arg_opt_record_with_raw::<spec::{name}>(ctx, args, {index}, \"{name}\")?"),
                        )
                    } else {
                        (
                            format!("RecordWithRaw<spec::{name}>"),
                            format!("arg_record_with_raw::<spec::{name}>(ctx, args, {index}, \"{name}\")?"),
                        )
                    }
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
        let base = if let Some(val_ty) = body.strip_prefix("[string]:").map(str::trim) {
            let elem = if val_ty == "any" {
                "serde_json::Value".to_owned()
            } else {
                map_plain_value_type(c, owner, val_ty)?
            };
            if optional {
                format!("Option<BTreeMap<String, {elem}>>")
            } else {
                format!("BTreeMap<String, {elem}>")
            }
        } else {
            let base_name = strip_generic_args(body);
            let elem = if let Some(t) = c.type_def(base_name)
                && t.rust
                && t.kind == TypeKind::Object
            {
                format!("HostHandle<spec::{base_name}>")
            } else {
                map_plain_value_type(c, owner, body)?
            };
            if optional { format!("Option<Vec<{elem}>>") } else { format!("Vec<{elem}>") }
        };
        return Ok(SyncReturn { rust_ty: format!("Encoded<{base}>"), uses_encoded: true });
    }
    match (inner, optional) {
        ("any", false) => Ok(SyncReturn { rust_ty: "Val".to_owned(), uses_encoded: false }),
        ("boolean", false) => Ok(SyncReturn { rust_ty: "bool".to_owned(), uses_encoded: false }),
        ("boolean", true) => Ok(SyncReturn { rust_ty: "Option<bool>".to_owned(), uses_encoded: false }),
        ("number", false) => Ok(SyncReturn { rust_ty: "f64".to_owned(), uses_encoded: false }),
        ("number", true) => Ok(SyncReturn { rust_ty: "Option<f64>".to_owned(), uses_encoded: false }),
        ("integer", false) => Ok(SyncReturn { rust_ty: "i64".to_owned(), uses_encoded: false }),
        ("integer", true) => Ok(SyncReturn { rust_ty: "Option<i64>".to_owned(), uses_encoded: false }),
        ("string" | "IconName", false) => Ok(SyncReturn { rust_ty: "Encoded<String>".to_owned(), uses_encoded: true }),
        ("string" | "IconName", true) => Ok(SyncReturn { rust_ty: "Option<String>".to_owned(), uses_encoded: false }),
        (name, opt) => {
            let base_name = strip_generic_args(name);
            if let Some(e) = c.enum_def(base_name)
                && e.rust
            {
                let rust_ty = if opt { format!("Option<spec::{base_name}>") } else { format!("spec::{base_name}") };
                Ok(SyncReturn { rust_ty, uses_encoded: false })
            } else if is_rust_u32_opaque(c, base_name) {
                let rust_ty = if opt { format!("Option<spec::{base_name}>") } else { format!("spec::{base_name}") };
                Ok(SyncReturn { rust_ty, uses_encoded: false })
            } else if let Some(t) = c.type_def(base_name)
                && t.rust
                && t.kind == TypeKind::Object
            {
                let rust_ty = if opt {
                    format!("Option<HostHandle<spec::{base_name}>>")
                } else {
                    format!("HostHandle<spec::{base_name}>")
                };
                Ok(SyncReturn { rust_ty, uses_encoded: false })
            } else if let Some(t) = c.type_def(base_name)
                && t.rust
                && t.kind == TypeKind::Record
            {
                let base = if opt { format!("Option<spec::{base_name}>") } else { format!("spec::{base_name}") };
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
    if inner == "any" {
        return Ok("Data".to_owned());
    }
    if inner == "buffer" {
        return Ok(if optional { "Option<Bytes>".to_owned() } else { "Bytes".to_owned() });
    }
    if let Some(body) = inner.strip_prefix('{').and_then(|t| t.strip_suffix('}')) {
        let body = body.trim();
        if let Some(val_ty) = body.strip_prefix("[string]:").map(str::trim) {
            let elem = map_plain_value_type(c, owner, val_ty)?;
            return Ok(if optional {
                format!("Option<BTreeMap<String, {elem}>>")
            } else {
                format!("BTreeMap<String, {elem}>")
            });
        }
        let elem = map_plain_value_type(c, owner, body)?;
        return Ok(if optional { format!("Option<Vec<{elem}>>") } else { format!("Vec<{elem}>") });
    }
    if !is_rust_u32_opaque(c, inner) && contains_opaque_handle(c, inner, &mut HashSet::new()) {
        return Ok("Data".to_owned());
    }
    let ty = map_plain_value_type(c, owner, inner)?;
    Ok(if optional { format!("Option<{ty}>") } else { ty })
}

fn map_plain_value_type(c: &Contract, owner: &str, ty: &str) -> Result<String, String> {
    match ty {
        "string" | "IconName" => Ok("String".to_owned()),
        "number" => Ok("f64".to_owned()),
        "integer" => Ok("i64".to_owned()),
        "boolean" => Ok("bool".to_owned()),
        name if c.enum_def(name).is_some_and(|e| e.rust) => Ok(format!("spec::{name}")),
        name if is_rust_u32_opaque(c, name) => Ok(format!("spec::{name}")),
        name if c.type_def(name).is_some_and(|t| t.rust && t.kind == TypeKind::Record) => Ok(format!("spec::{name}")),
        other => Err(format!("{owner}: unsupported value type `{other}` (mark it `rust: true`)")),
    }
}

fn runtime_service_files(c: &Contract, services: &[&Service]) -> Result<Vec<(String, String)>, String> {
    let mut mod_rs = Out::default();
    head(&mut mod_rs, "Typed PsychoScript host service traits, static key tables, and registrars.");
    mod_rs.line("#![forbid(unsafe_code)]");
    mod_rs.blank();

    let mut files = Vec::with_capacity(services.len() + 1);
    for s in services {
        let mod_name = snake(&s.name);
        let file_stem = mod_name.trim_start_matches("r#");
        mod_rs.line(&format!("pub mod {mod_name};"));
        files.push((format!("services/{file_stem}.rs"), emit_service_file(c, s)?));
    }
    files.insert(0, ("services/mod.rs".to_owned(), mod_rs.finish()));
    Ok(files)
}

fn emit_service_file(c: &Contract, s: &Service) -> Result<String, String> {
    let all_methods: Vec<&Member> = s.members.iter().filter(|m| m.kind == MemberKind::Method).collect();
    let bound_methods: Vec<&Member> = all_methods.iter().copied().filter(|m| m.is_rust_bound()).collect();
    let handwritten: Vec<&str> = all_methods
        .iter()
        .filter(|m| !m.is_rust_bound())
        .map(|m| m.name.as_str())
        .collect();
    let fields: Vec<&Member> = s.members.iter().filter(|m| m.kind == MemberKind::Field).collect();
    let per_half: Vec<Vec<&str>> = s.halves.iter().map(|h| signal_names_for(s, h)).collect();
    let uniform_signals = per_half.windows(2).all(|w| w[0] == w[1]);

    let mut o = Out::default();
    head(&mut o, &format!("Typed host bindings for the `{}` service.", s.name));
    o.line("#![forbid(unsafe_code)]");
    o.line("#![allow(dead_code, unused_imports)]");
    o.blank();
    o.line("use std::collections::BTreeMap;");
    o.line("use std::rc::Rc;");
    o.blank();
    o.line("use opencode_plugin_spec as spec;");
    o.line("use rune_psychoscript::bridge::{HostCtx, Key, Val};");
    o.line("use rune_psychoscript::{Data, JsResult};");
    o.blank();
    o.line("use crate::bindings::{");
    o.line("    Bytes, EncodeVal, Encoded, HostHandle, RecordWithRaw, TypedCompleter, arg_enum, arg_opt_enum,");
    o.line("    arg_opt_record, arg_opt_record_with_raw, arg_opt_str_vec, arg_opt_val, arg_record_vec,");
    o.line("    arg_record_with_raw, arg_rest_vals, check_method_half, check_service_half,");
    o.line("};");
    o.line("use crate::generated::records;");
    o.line("use crate::js::{");
    o.line("    arg_bool, arg_bytes, arg_decode, arg_f64, arg_i64, arg_opt_bool, arg_opt_bytes,");
    o.line("    arg_opt_f64, arg_opt_i64, arg_opt_str, arg_opt_u64, arg_str, arg_str_vec, arg_u64,");
    o.line("    arg_val, async_method, method,");
    o.line("};");
    o.blank();
    o.line(&format!("pub const SERVICE: &str = \"{}\";", s.name));
    o.line(&format!("pub const HALVES: &[spec::Half] = {};", halves_expr(&s.halves, "spec::Half")));
    if uniform_signals {
        let sigs = per_half.first().map(Vec::as_slice).unwrap_or(&[]);
        o.line(&format!("pub const SIGNALS: &[&str] = &[{}];", quote_list(sigs)));
    } else {
        o.line("pub const fn signals(half: spec::Half) -> &'static [&'static str] {");
        o.line("    match half {");
        o.line(&format!("        spec::Half::Window => &[{}],", quote_list(&signal_names_for(s, "window"))));
        o.line(&format!("        spec::Half::App => &[{}],", quote_list(&signal_names_for(s, "app"))));
        o.line("    }");
        o.line("}");
    }
    if !handwritten.is_empty() {
        o.line(
            "/// Methods opted out with `\"rust\": false` in `contract.json` (registered manually alongside [`register`]).",
        );
        o.line(&format!("pub const HANDWRITTEN: &[&str] = &[{}];", quote_list(&handwritten)));
    }
    for f in &fields {
        o.line(&format!("pub const KEY_{}: Key = Key::new(\"{}\");", upper(&f.name), f.name));
    }
    for m in &all_methods {
        o.line(&format!("pub const KEY_{}: Key = Key::new(\"{}\");", upper(&m.name), m.name));
        if !m.halves.is_empty() {
            o.line(&format!(
                "pub const HALVES_{}: &[spec::Half] = {};",
                upper(&m.name),
                halves_expr(&m.halves, "spec::Half")
            ));
        }
    }
    o.blank();
    o.line(&format!("/// Typed host implementation trait for `{}`.", s.name));
    o.line("pub trait Service: 'static {");

    struct ParsedMethod<'a> {
        member: &'a Member,
        rs_name: String,
        params: Vec<(String, ParamCodec)>,
        sync_ret: Option<SyncReturn>,
        async_ret: Option<String>,
    }

    let mut parsed_methods = Vec::with_capacity(bound_methods.len());
    for m in &bound_methods {
        let owner = format!("{}.{}", s.name, m.name);
        let raw_sig = m.sig.as_deref().ok_or_else(|| format!("{owner}: missing sig"))?;
        let parsed = sig::parse_sig(raw_sig).map_err(|e| format!("{owner}: {e}"))?;
        let generics = generic_names(m.generics.as_deref());
        let mut params = Vec::with_capacity(parsed.params.len());
        for (i, p) in parsed.params.iter().enumerate() {
            let pname = p.name.as_deref().map(snake).unwrap_or_else(|| format!("arg{i}"));
            let codec = map_param(c, &owner, &generics, i, p)?;
            params.push((pname, codec));
        }
        let rs_name = snake(&m.name);
        let mut sig_args = vec!["&self".to_owned(), "ctx: &mut HostCtx<'_>".to_owned()];
        for (pname, codec) in &params {
            sig_args.push(format!("{pname}: {}", codec.rust_ty));
        }
        o.line(&format!("    /// {}", m.doc));
        if rs_name == "new" {
            o.line("    #[allow(clippy::new_ret_no_self, clippy::wrong_self_convention)]");
        } else if rs_name.starts_with("from_") {
            o.line("    #[allow(clippy::wrong_self_convention)]");
        }
        if m.yields {
            let async_ty = map_async_return(c, &owner, &parsed.ret)?;
            sig_args.push(format!("done: TypedCompleter<{async_ty}>"));
            o.line(&format!("    fn {rs_name}({}) -> JsResult<()>;", sig_args.join(", ")));
            parsed_methods.push(ParsedMethod {
                member: m,
                rs_name,
                params,
                sync_ret: None,
                async_ret: Some(async_ty),
            });
        } else {
            let sync_ret = map_sync_return(c, &owner, &parsed.ret)?;
            o.line(&format!("    fn {rs_name}({}) -> JsResult<{}>;", sig_args.join(", "), sync_ret.rust_ty));
            parsed_methods.push(ParsedMethod {
                member: m,
                rs_name,
                params,
                sync_ret: Some(sync_ret),
                async_ret: None,
            });
        }
    }
    o.line("}");
    o.blank();
    if handwritten.is_empty() {
        o.line(&format!(
            "/// Registers all `{}` methods on `obj` using static keys after checking `half`.",
            s.name
        ));
    } else {
        o.line(&format!(
            "/// Registers the contract-bound `{}` methods on `obj` using static keys after checking `half`.",
            s.name
        ));
        o.line(&format!("/// Handwritten opt-outs (attach separately): {}.", quote_list(&handwritten)));
    }
    o.line("pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {");
    o.line("    check_service_half(SERVICE, HALVES, half)?;");
    let count = parsed_methods.len();
    for (idx, pm) in parsed_methods.iter().enumerate() {
        let is_last = idx + 1 == count;
        let handle = if is_last {
            "svc".to_owned()
        } else {
            let name = format!("svc_{idx}");
            o.line(&format!("    let {name} = Rc::clone(&svc);"));
            name
        };
        let key = format!("KEY_{}", upper(&pm.member.name));
        let args_ident = if pm.params.is_empty() { "_args" } else { "args" };
        let locals: Vec<String> = (0..pm.params.len()).map(|i| format!("p{i}")).collect();
        let call_args: Vec<&str> = std::iter::once("ctx")
            .chain(locals.iter().map(String::as_str))
            .collect();
        if pm.async_ret.is_some() {
            o.line(&format!("    async_method(ctx, obj, {key}.as_str(), move |ctx, {args_ident}, done| {{"));
            if !pm.member.halves.is_empty() {
                let mh = format!("HALVES_{}", upper(&pm.member.name));
                o.line(&format!("        check_method_half(SERVICE, {key}.as_str(), HALVES, {mh}, half)?;"));
            }
            for (i, (_, codec)) in pm.params.iter().enumerate() {
                o.line(&format!("        let p{i} = {};", codec.decode_expr));
            }
            o.line(&format!(
                "        {handle}.{}({}, TypedCompleter::new(done))",
                pm.rs_name,
                call_args.join(", ")
            ));
            o.line("    })?;");
        } else if let Some(sr) = &pm.sync_ret {
            o.line(&format!("    method(ctx, obj, {key}.as_str(), move |ctx, {args_ident}| {{"));
            if !pm.member.halves.is_empty() {
                let mh = format!("HALVES_{}", upper(&pm.member.name));
                o.line(&format!("        check_method_half(SERVICE, {key}.as_str(), HALVES, {mh}, half)?;"));
            }
            for (i, (_, codec)) in pm.params.iter().enumerate() {
                o.line(&format!("        let p{i} = {};", codec.decode_expr));
            }
            let call = format!("{handle}.{}({})?", pm.rs_name, call_args.join(", "));
            if sr.uses_encoded {
                o.line(&format!("        Ok({call}.into_val(ctx))"));
            } else {
                o.line(&format!("        Ok({call}.encode_val(ctx))"));
            }
            o.line("    });");
        }
    }
    o.line("    Ok(())");
    o.line("}");
    Ok(o.finish())
}
