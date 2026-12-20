//! Generates static `ServiceSpec` metadata (`crates/opencode-plugin-spec/src/generated/services.rs`)
//! for every service in `contract.json`, plus `ServiceName::{spec, check_half, signals_for, fields}`.

use super::super::model::{Contract, MemberKind, Service};
use super::super::sig;
use super::super::{GENERATED, Out};
use super::types::{pascal, snake};

pub(super) fn head(o: &mut Out, doc: &str) {
    o.line(&format!("//! {doc}"));
    o.line(&format!("//! {GENERATED}"));
    o.blank();
}

pub(super) fn upper(name: &str) -> String {
    snake(name).trim_start_matches("r#").to_ascii_uppercase()
}

pub(super) fn halves_expr(list: &[String], prefix: &str) -> String {
    let items: Vec<String> = list.iter().map(|h| format!("{prefix}::{}", pascal(h))).collect();
    format!("&[{}]", items.join(", "))
}

pub(super) fn signal_names_for<'a>(s: &'a Service, half: &str) -> Vec<&'a str> {
    s.members
        .iter()
        .filter(|m| m.kind == MemberKind::Signal)
        .filter(|m| {
            let allowed = if m.halves.is_empty() { &s.halves } else { &m.halves };
            allowed.iter().any(|h| h == half)
        })
        .map(|m| m.name.as_str())
        .collect()
}

pub(super) fn quote_list(items: &[&str]) -> String {
    let mut out = String::with_capacity(items.iter().map(|s| s.len() + 4).sum());
    for (i, s) in items.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push('"');
        out.push_str(s);
        out.push('"');
    }
    out
}

pub(super) enum CollectionTy<'a> {
    Map(&'a str),
    List(&'a str),
}

impl<'a> CollectionTy<'a> {
    pub(super) fn elem(self) -> &'a str {
        match self {
            Self::Map(e) | Self::List(e) => e,
        }
    }
}

pub(super) fn unwrap_collection_ty(ty: &str) -> Option<CollectionTy<'_>> {
    let body = ty.strip_prefix('{')?.strip_suffix('}')?.trim();
    Some(match body.strip_prefix("[string]:") {
        Some(val) => CollectionTy::Map(val.trim()),
        None => CollectionTy::List(body),
    })
}

fn escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// Static `ServiceSpec` tables for all services in `contract.json` (`opencode-plugin-spec`).
pub fn service_meta(c: &Contract) -> Result<String, String> {
    let mut o = Out::default();
    head(&mut o, "Static service, method, signal, and field descriptors for every contract service.");
    o.line("use crate::{Capability, FieldSpec, Half, MethodSpec, ParamSpec, ServiceName, ServiceSpec, SignalSpec};");
    o.blank();
    for s in &c.services {
        let fields: Vec<String> = s
            .members
            .iter()
            .filter(|m| m.kind == MemberKind::Field)
            .map(|m| {
                let ty = escape_str(m.ty.as_deref().unwrap_or("any"));
                format!("FieldSpec {{ name: \"{}\", ty: \"{ty}\" }}", m.name)
            })
            .collect();
        let signals: Vec<String> = s
            .members
            .iter()
            .filter(|m| m.kind == MemberKind::Signal)
            .map(|m| format!("SignalSpec {{ name: \"{}\", halves: {} }}", m.name, halves_expr(&m.halves, "Half")))
            .collect();
        let mut methods = Vec::new();
        for m in s.members.iter().filter(|m| m.kind == MemberKind::Method) {
            let raw_sig = m.sig.as_deref().ok_or_else(|| format!("{}.{}: method missing sig", s.name, m.name))?;
            let parsed = sig::parse_sig(raw_sig).map_err(|e| format!("{}.{}: {e}", s.name, m.name))?;
            let params: Vec<String> = parsed
                .params
                .iter()
                .map(|p| {
                    let (inner, optional) = sig::strip_optional(&p.ty);
                    let pname = p.name.as_deref().unwrap_or("");
                    format!("ParamSpec {{ name: \"{pname}\", ty: \"{}\", optional: {optional} }}", escape_str(inner))
                })
                .collect();
            methods.push(format!(
                "MethodSpec {{ name: \"{}\", yields: {}, halves: {}, params: &[{}], ret: \"{}\" }}",
                m.name,
                m.yields,
                halves_expr(&m.halves, "Half"),
                params.join(", "),
                escape_str(&parsed.ret),
            ));
        }
        o.line(&format!("/// Static contract descriptor for the `{}` service.", s.name));
        o.line(&format!("pub static {}_SERVICE: ServiceSpec = ServiceSpec {{", upper(&s.name)));
        o.line(&format!("    name: \"{}\",", s.name));
        o.line(&format!("    halves: {},", halves_expr(&s.halves, "Half")));
        o.line(&format!("    fields: &[{}],", fields.join(", ")));
        if methods.is_empty() {
            o.line("    methods: &[],");
        } else {
            o.line("    methods: &[");
            for line in methods {
                o.line(&format!("        {line},"));
            }
            o.line("    ],");
        }
        o.line(&format!("    signals: &[{}],", signals.join(", ")));
        o.line("};");
        o.blank();
    }
    o.line("impl ServiceName {");
    o.line("    /// Static contract descriptor for this service.");
    o.line("    pub fn spec(self) -> &'static ServiceSpec {");
    o.line("        match self {");
    for s in &c.services {
        o.line(&format!("            Self::{} => &{}_SERVICE,", s.name, upper(&s.name)));
    }
    o.line("        }");
    o.line("    }");
    o.blank();
    o.line("    /// Returns the canonical contract error when this service is requested in a disallowed `half`.");
    o.line("    /// Checks `ServiceName::halves()` directly so callers do not pull unused `*_SERVICE` tables into the binary.");
    o.line("    pub fn check_half(self, half: Half) -> Result<(), String> {");
    o.line("        if self.halves().contains(&half) {");
    o.line("            Ok(())");
    o.line("        } else {");
    o.line("            Err(crate::service_half_error(self.as_str(), half))");
    o.line("        }");
    o.line("    }");
    o.blank();
    o.line("    /// Static signal property names available on this service in `half`.");
    o.line("    pub fn signals_for(self, half: Half) -> &'static [&'static str] {");
    o.line("        match self {");
    for s in &c.services {
        let win = signal_names_for(s, "window");
        let app = signal_names_for(s, "app");
        if win == app {
            o.line(&format!("            Self::{} => &[{}],", s.name, quote_list(&win)));
        } else {
            o.line(&format!("            Self::{} => match half {{", s.name));
            o.line(&format!("                Half::Window => &[{}],", quote_list(&win)));
            o.line(&format!("                Half::App => &[{}],", quote_list(&app)));
            o.line("            },");
        }
    }
    o.line("        }");
    o.line("    }");
    o.blank();
    o.line("    /// Capability declared in `contract.json` for acquiring this service, if any.");
    o.line("    pub fn required_capability(self) -> Option<Capability> {");
    o.line("        match self {");
    for s in c.services.iter().filter(|s| s.capability.is_some()) {
        let cap = s.capability.as_deref().unwrap_or_default();
        o.line(&format!("            Self::{} => Some(Capability::{}),", s.name, pascal(cap)));
    }
    o.line("            _ => None,");
    o.line("        }");
    o.line("    }");
    o.blank();
    o.line("    /// Whether acquiring this service requires a built-in/privileged plugin tier.");
    o.line("    pub fn requires_builtin_tier(self) -> bool {");
    let tiered: Vec<String> = c
        .services
        .iter()
        .filter(|s| matches!(s.tier.as_deref(), Some("bundled" | "privileged")))
        .map(|s| format!("Self::{}", s.name))
        .collect();
    if tiered.is_empty() {
        o.line("        false");
    } else {
        o.line(&format!("        matches!(self, {})", tiered.join(" | ")));
    }
    o.line("    }");
    o.blank();
    o.line("    /// Static read-only field property names on this service.");
    o.line("    pub fn fields(self) -> &'static [&'static str] {");
    o.line("        match self {");
    for s in &c.services {
        let names: Vec<&str> = s.members.iter().filter(|m| m.kind == MemberKind::Field).map(|m| m.name.as_str()).collect();
        o.line(&format!("            Self::{} => &[{}],", s.name, quote_list(&names)));
    }
    o.line("        }");
    o.line("    }");
    o.line("}");
    Ok(o.finish())
}
