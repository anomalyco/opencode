//! Generates concrete, `App`-independent PsychoScript record codecs and typed service
//! traits/registrars (`crates/opencode-plugin-runtime/src/generated/`) from `contract.json`.

mod emit;

use std::collections::HashSet;

use super::super::check::generic_names;
use super::super::model::{Contract, Member, MemberKind, Service, TypeDef, TypeKind};
use super::super::sig::{self, Param};
use super::service_meta::{CollectionTy, unwrap_collection_ty};
use super::types::{self, RustField, snake};

pub(super) use emit::DESKTOP_ONLY_SERVICES;
pub use emit::runtime_files;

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
    if let Some(col) = unwrap_collection_ty(inner) {
        return type_refs_non_data_record(c, col.elem(), seen);
    }
    c.type_def(inner).is_some_and(|sub| record_has_non_data(c, sub.name.as_str(), seen))
}

fn wrap_opt(ty: String, optional: bool) -> String {
    if optional { format!("Option<{ty}>") } else { ty }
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
    if let Some(col) = unwrap_collection_ty(inner) {
        match col {
            CollectionTy::Map("any") if optional => {
                return Ok(ParamCodec {
                    rust_ty: "Option<Val>".to_owned(),
                    decode_expr: format!("arg_opt_val(args, {index})"),
                });
            }
            CollectionTy::List("string") => {
                return Ok(ParamCodec {
                    rust_ty: wrap_opt("Vec<String>".to_owned(), optional),
                    decode_expr: if optional {
                        format!("arg_opt_str_vec(ctx, args, {index})?")
                    } else {
                        format!("arg_str_vec(ctx, args, {index})?")
                    },
                });
            }
            CollectionTy::List(body)
                if !optional
                    && c.type_def(body).is_some_and(|t| {
                        t.rust && t.kind == TypeKind::Record && !t.field_decode && !record_has_non_data(c, body, &mut HashSet::new())
                    }) =>
            {
                return Ok(ParamCodec {
                    rust_ty: format!("Vec<spec::{body}>"),
                    decode_expr: format!("arg_record_vec::<spec::{body}>(ctx, args, {index}, \"{body}\")?"),
                });
            }
            _ => return Err(format!("{owner}: unsupported collection param type `{}`", p.ty)),
        }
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
    if let Some(col) = unwrap_collection_ty(inner) {
        let container = match col {
            CollectionTy::Map(val_ty) => {
                let elem = if val_ty == "any" {
                    "serde_json::Value".to_owned()
                } else {
                    map_plain_value_type(c, owner, val_ty)?
                };
                format!("BTreeMap<String, {elem}>")
            }
            CollectionTy::List(body) => {
                let base_name = strip_generic_args(body);
                let elem = if c.type_def(base_name).is_some_and(|t| t.rust && t.kind == TypeKind::Object) {
                    format!("HostHandle<spec::{base_name}>")
                } else {
                    map_plain_value_type(c, owner, body)?
                };
                format!("Vec<{elem}>")
            }
        };
        let base = wrap_opt(container, optional);
        return Ok(SyncReturn { rust_ty: format!("Encoded<{base}>"), uses_encoded: true });
    }
    match (inner, optional) {
        ("any", false) => Ok(SyncReturn { rust_ty: "Val".to_owned(), uses_encoded: false }),
        ("boolean", opt) => Ok(SyncReturn { rust_ty: wrap_opt("bool".to_owned(), opt), uses_encoded: false }),
        ("number", opt) => Ok(SyncReturn { rust_ty: wrap_opt("f64".to_owned(), opt), uses_encoded: false }),
        ("integer", opt) => Ok(SyncReturn { rust_ty: wrap_opt("i64".to_owned(), opt), uses_encoded: false }),
        ("string" | "IconName", false) => Ok(SyncReturn { rust_ty: "Encoded<String>".to_owned(), uses_encoded: true }),
        ("string" | "IconName", true) => Ok(SyncReturn { rust_ty: "Option<String>".to_owned(), uses_encoded: false }),
        (name, opt) => {
            let base_name = strip_generic_args(name);
            if c.enum_def(base_name).is_some_and(|e| e.rust) || is_rust_u32_opaque(c, base_name) {
                Ok(SyncReturn { rust_ty: wrap_opt(format!("spec::{base_name}"), opt), uses_encoded: false })
            } else if c.type_def(base_name).is_some_and(|t| t.rust && t.kind == TypeKind::Object) {
                Ok(SyncReturn { rust_ty: wrap_opt(format!("HostHandle<spec::{base_name}>"), opt), uses_encoded: false })
            } else if c.type_def(base_name).is_some_and(|t| t.rust && t.kind == TypeKind::Record) {
                let base = wrap_opt(format!("spec::{base_name}"), opt);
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
        return Ok(wrap_opt("Bytes".to_owned(), optional));
    }
    if let Some(col) = unwrap_collection_ty(inner) {
        let container = match col {
            CollectionTy::Map(val_ty) => format!("BTreeMap<String, {}>", map_plain_value_type(c, owner, val_ty)?),
            CollectionTy::List(body) => format!("Vec<{}>", map_plain_value_type(c, owner, body)?),
        };
        return Ok(wrap_opt(container, optional));
    }
    if !is_rust_u32_opaque(c, inner) && contains_opaque_handle(c, inner, &mut HashSet::new()) {
        return Ok("Data".to_owned());
    }
    Ok(wrap_opt(map_plain_value_type(c, owner, inner)?, optional))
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
