//! Emit the runtime module tree, typed service traits, and their registrars.

use super::super::record_codecs::runtime_record_files;
use super::super::service_meta::{halves_expr, head, quote_list, signal_names_for, upper};
use super::super::types::snake;
use super::{ParamCodec, SyncReturn, map_async_return, map_param, map_sync_return};
use crate::codegen::check::generic_names;
use crate::codegen::model::{Contract, Member, MemberKind, Service};
use crate::codegen::{Out, sig};

/// Host services omitted from `wasm32` browser builds (no local child processes, `SSH_ASKPASS`,
/// OS display-sleep blocker, native self-updater, QR pairing, embedded CEF browser/embeds, Office
/// sidecar, or auxiliary OS windows).
pub(in crate::codegen::rust) const DESKTOP_ONLY_SERVICES: &[&str] = &[
    "Askpass", "Browser", "Embeds", "Office", "Power", "Process", "Qr", "Updater", "Windows",
];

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

fn runtime_service_files(c: &Contract, services: &[&Service]) -> Result<Vec<(String, String)>, String> {
    let mut mod_rs = Out::default();
    head(&mut mod_rs, "Typed PsychoScript host service traits, static key tables, and registrars.");
    mod_rs.line("#![forbid(unsafe_code)]");
    mod_rs.blank();

    let mut files = Vec::with_capacity(services.len() + 1);
    for s in services {
        let mod_name = snake(&s.name);
        let file_stem = mod_name.trim_start_matches("r#");
        if DESKTOP_ONLY_SERVICES.contains(&s.name.as_str()) {
            mod_rs.line("#[cfg(not(target_arch = \"wasm32\"))]");
        }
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
        } else {
            o.line(&format!("    method(ctx, obj, {key}.as_str(), move |ctx, {args_ident}| {{"));
        }
        if !pm.member.halves.is_empty() {
            let mh = format!("HALVES_{}", upper(&pm.member.name));
            o.line(&format!("        check_method_half(SERVICE, {key}.as_str(), HALVES, {mh}, half)?;"));
        }
        for (i, (_, codec)) in pm.params.iter().enumerate() {
            o.line(&format!("        let p{i} = {};", codec.decode_expr));
        }
        if pm.async_ret.is_some() {
            o.line(&format!(
                "        {handle}.{}({}, TypedCompleter::new(done))",
                pm.rs_name,
                call_args.join(", ")
            ));
            o.line("    })?;");
        } else if let Some(sr) = &pm.sync_ret {
            let call = format!("{handle}.{}({})?", pm.rs_name, call_args.join(", "));
            let convert = if sr.uses_encoded { "into_val" } else { "encode_val" };
            o.line(&format!("        Ok({call}.{convert}(ctx))"));
            o.line("    });");
        }
    }
    o.line("    Ok(())");
    o.line("}");
    Ok(o.finish())
}
