//! Rules contract.json must keep before anything is generated from it.

use std::collections::HashSet;

use super::model::{Contract, Gate, Member, MemberKind, TypeKind};
use super::sig::{BUILTINS, identifiers, parse_sig};

pub fn validate(c: &Contract) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let known: HashSet<String> = c
        .types
        .iter()
        .map(|t| t.name.clone())
        .chain(c.enums.iter().map(|e| e.name.clone()))
        .chain(c.services.iter().map(|s| s.type_name()))
        .chain(["WindowContext", "AppContext", "UiLibrary", "PluginLibrary"].map(String::from))
        .chain(BUILTINS.iter().map(|b| (*b).to_owned()))
        .collect();

    let base_tokens = c.tokens.iter().filter(|t| t.since.is_none()).count();
    if base_tokens != 45 {
        errors.push(format!("contract {} has {base_tokens} 1.0 semantic tokens; 1.0 fixes 45", c.contract));
    }
    unique(&mut errors, "token", c.tokens.iter().map(|t| t.name.as_str()));
    unique(&mut errors, "type", c.types.iter().map(|t| t.name.as_str()).chain(c.enums.iter().map(|e| e.name.as_str())));
    unique(&mut errors, "node", c.nodes.iter().map(|n| n.name.as_str()));
    unique(&mut errors, "service", c.services.iter().map(|s| s.name.as_str()));
    unique(&mut errors, "contribution", c.contributions.iter().map(|k| k.kind.as_str()));
    for t in &c.tokens {
        if !t.name.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-') {
            errors.push(format!("token `{}` is not kebab-case", t.name));
        }
        if let Some(f) = &t.fallback
            && !c.tokens.iter().any(|o| &o.name == f && o.since.is_none())
        {
            errors.push(format!("token `{}` falls back to `{f}`, which is not a 1.0 token", t.name));
        }
        if t.since.is_some() && t.fallback.is_none() {
            errors.push(format!("token `{}` is newer than 1.0 and needs a fallback", t.name));
        }
    }
    let mut refer = |owner: &str, ty: &str, generics: &[String]| {
        for name in identifiers(ty) {
            if !known.contains(&name) && !generics.contains(&name) {
                errors.push(format!("{owner}: unknown type `{name}` in `{ty}`"));
            }
        }
    };
    for t in &c.types {
        let generics = generic_names(t.generics.as_deref());
        if t.kind == TypeKind::Alias {
            refer(&t.name, t.ty.as_deref().unwrap_or(""), &generics);
        }
        for base in &t.extends {
            refer(&t.name, base, &generics);
        }
        for f in &t.fields {
            refer(&format!("{}.{}", t.name, f.name), &f.ty, &generics);
        }
        for m in &t.members {
            member_types(m, &t.name, &generics, &mut refer);
        }
    }
    for m in &c.context.members {
        member_types(m, "context", &[], &mut refer);
    }
    for s in &c.services {
        for m in &s.members {
            member_types(m, &s.name, &[], &mut refer);
        }
    }
    for k in &c.contributions {
        refer(&k.method, &k.spec, &[]);
        refer(&k.method, k.returns(), &[]);
    }
    for n in &c.nodes {
        refer(&format!("ui.{}", n.name), &n.sig.replace("->", ","), &[]);
        refer(&format!("ui.{}", n.name), &n.props, &[]);
    }
    for e in &c.events {
        refer(&e.name, &e.payload, &[]);
    }
    for g in &c.globals {
        for m in &g.members {
            member_types(m, &g.name, &[], &mut refer);
        }
    }
    for m in c.plugin_module.iter().chain(&c.ui_extras) {
        member_types(m, "module", &[], &mut refer);
    }
    for t in &c.types {
        for m in &t.members {
            forbid_member_rust(m, &t.name, &mut errors);
        }
        super::rust::validate_handle_type(t, &mut errors);
        super::rust::validate_field_decode(c, t, &mut errors);
    }
    for m in &c.context.members {
        forbid_member_rust(m, "context", &mut errors);
    }
    for g in &c.globals {
        for m in &g.members {
            forbid_member_rust(m, &g.name, &mut errors);
        }
    }
    for m in c.plugin_module.iter().chain(&c.ui_extras) {
        forbid_member_rust(m, "module", &mut errors);
    }
    super::rust::validate_service_bindings(c, &mut errors);
    validate_gates(c, &mut errors);

    let members = c.types.iter().flat_map(|t| t.members.iter()).chain(c.services.iter().flat_map(|s| s.members.iter())).chain(&c.context.members);
    for m in members.chain(c.globals.iter().flat_map(|g| g.members.iter())) {
        if m.kind != MemberKind::Method && m.kind != MemberKind::Function {
            continue;
        }
        let asynchronous = m.name.ends_with("Async") || m.name == "Wait" || m.name == "wait";
        if m.yields != asynchronous {
            errors.push(format!("`{}`: only methods named `…Async` (and `Wait`) may yield, and they must say `yields`", m.name));
        }
        if let Some(sig) = &m.sig
            && let Err(e) = parse_sig(sig)
        {
            errors.push(format!("`{}`: {e}", m.name));
        }
    }
    for k in &c.contributions {
        if c.type_def(&k.spec).is_none() {
            errors.push(format!("contribution `{}` names a missing spec `{}`", k.kind, k.spec));
        }
    }
    if let Some(entry) = c.manifest.fields.iter().find(|f| f.name == "entry")
        && entry.default.as_deref() != Some("init.js")
    {
        errors.push(format!("manifest `entry` default must be `init.js`, found {:?}", entry.default));
    }
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

fn validate_gates(c: &Contract, errors: &mut Vec<String>) {
    let caps: HashSet<&str> = c
        .enum_def("Capability")
        .map(|e| e.values.iter().map(|v| v.value.as_str()).collect())
        .unwrap_or_default();
    let channels: HashSet<&str> = c
        .enum_def("Channel")
        .map(|e| e.values.iter().map(|v| v.value.as_str()).collect())
        .unwrap_or_default();
    let mut check = |owner: &str, g: Gate<'_>| {
        if let Some(cap) = g.capability
            && !caps.contains(cap)
        {
            errors.push(format!("{owner}: unknown capability `{cap}`"));
        }
        if let Some(tier) = g.tier
            && !matches!(tier, "bundled" | "privileged")
        {
            errors.push(format!("{owner}: unknown tier `{tier}` (expected `bundled` or `privileged`)"));
        }
        for ch in g.channels {
            if !channels.contains(ch.as_str()) {
                errors.push(format!("{owner}: unknown channel `{ch}`"));
            }
        }
        for plat in g.platforms {
            if !matches!(plat.as_str(), "desktop" | "web") {
                errors.push(format!("{owner}: unknown platform `{plat}` (expected `desktop` or `web`)"));
            }
        }
    };
    for s in &c.services {
        check(&s.name, s.gate());
        for m in &s.members {
            check(&format!("{}.{}", s.name, m.name), m.gate());
        }
    }
    for t in &c.types {
        for m in &t.members {
            check(&format!("{}.{}", t.name, m.name), m.gate());
        }
    }
    for k in &c.contributions {
        check(&k.method, k.gate());
    }
    for m in &c.context.members {
        check(&format!("context.{}", m.name), m.gate());
    }
}

fn forbid_member_rust(m: &Member, owner: &str, errors: &mut Vec<String>) {
    if m.rust.is_some() || m.rust_reason.is_some() {
        errors.push(format!(
            "{owner}.{}: `rust` and `rustReason` are only allowed on methods of `rust: true` services",
            m.name
        ));
    }
}

fn member_types(m: &Member, owner: &str, outer: &[String], refer: &mut impl FnMut(&str, &str, &[String])) {
    let mut generics = outer.to_vec();
    generics.extend(generic_names(m.generics.as_deref()));
    let label = format!("{owner}.{}", m.name);
    for ty in [m.ty.as_deref(), m.payload.as_deref()].into_iter().flatten() {
        refer(&label, ty, &generics);
    }
    if let Some(sig) = &m.sig {
        refer(&label, &sig.replace("->", ","), &generics);
    }
}

pub fn generic_names(generics: Option<&str>) -> Vec<String> {
    generics.map(|g| g.split(',').map(|n| n.trim().trim_end_matches("...").to_owned()).collect()).unwrap_or_default()
}

fn unique<'a>(errors: &mut Vec<String>, what: &str, names: impl Iterator<Item = &'a str>) {
    let mut seen = HashSet::new();
    for n in names {
        if !seen.insert(n) {
            errors.push(format!("duplicate {what} `{n}`"));
        }
    }
}
