//! `src/generated/*.rs`: the host's Rust view of the contract. Enums and records decode plugin
//! values through serde (any runtime's serde bridge), and the node
//! tables let the host read `ui.*` props by key without building intermediate values.

mod bindings;
mod record_codecs;
mod service_meta;
mod types;

pub use bindings::{runtime_files, validate_field_decode, validate_handle_type, validate_service_bindings};

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};

use super::Out;
use super::model::{Contract, TypeDef, TypeKind};
use super::sig;
use service_meta::{halves_expr, head, quote_list, upper};
use types::{RustField, pascal, snake};

pub fn files(c: &Contract) -> Result<Vec<(String, String)>, String> {
    let specs = spec_records(c);
    let (spec_types, data_types): (Vec<&TypeDef>, Vec<&TypeDef>) =
        c.types.iter().filter(|t| t.rust && t.kind == TypeKind::Record).partition(|t| specs.contains(t.name.as_str()));
    let mid = data_types.len().div_ceil(2);
    let (data_a, data_b) = data_types.split_at(mid);
    Ok(vec![
        ("mod.rs".to_owned(), module()),
        ("tokens.rs".to_owned(), tokens(c)),
        ("enums.rs".to_owned(), enums(c)),
        ("handles.rs".to_owned(), handles(c)),
        ("specs.rs".to_owned(), records(c, "Contribution specs and the records nested in them.", &spec_types, false)?),
        ("data.rs".to_owned(), records(c, "Data the host and plugins pass each other (part 1).", data_a, true)?),
        ("data_ext.rs".to_owned(), records(c, "Data the host and plugins pass each other (part 2).", data_b, true)?),
        ("nodes.rs".to_owned(), nodes(c)?),
        ("registry.rs".to_owned(), registry(c)),
        ("services.rs".to_owned(), service_meta::service_meta(c)?),
        ("manifest.rs".to_owned(), manifest(c)?),
    ])
}

fn module() -> String {
    const MODS: &[&str] = &["data", "data_ext", "enums", "handles", "manifest", "nodes", "registry", "services", "specs", "tokens"];
    let mut o = Out::default();
    head(&mut o, "The contract's generated Rust types.");
    for m in MODS {
        o.line(&format!("mod {m};"));
    }
    o.blank();
    for m in MODS {
        o.line(&format!("pub use {m}::*;"));
    }
    o.finish()
}

fn tokens(c: &Contract) -> String {
    let mut o = Out::default();
    head(&mut o, "The semantic token palette.");
    o.line("use crate::string_enum;");
    o.blank();
    o.line("string_enum! {");
    o.line("    /// A theme color by meaning. The host maps each token to its theme once per theme change,");
    o.line("    /// and decodes one with a single `match` (`SemanticToken::parse`).");
    o.line("    pub enum SemanticToken {");
    for t in &c.tokens {
        o.line(&format!("        /// {}", t.doc));
        o.line(&format!("        {} = \"{}\",", pascal(&t.name), t.name));
    }
    o.line("    }");
    o.line("}");
    o.blank();
    o.line("impl SemanticToken {");
    o.line("    /// The token's group, such as `surface` or `status`.");
    o.line("    pub fn group(self) -> &'static str {");
    o.line("        match self {");
    let groups: BTreeSet<&str> = c.tokens.iter().map(|t| t.group.as_str()).collect();
    for g in groups {
        let names: Vec<String> = c.tokens.iter().filter(|t| t.group == g).map(|t| format!("Self::{}", pascal(&t.name))).collect();
        o.line(&format!("            {} => \"{g}\",", names.join(" | ")));
    }
    o.line("        }");
    o.line("    }");
    o.line("}");
    o.finish()
}

fn enums(c: &Contract) -> String {
    let mut o = Out::default();
    head(&mut o, "The contract's string enums.");
    o.line("use crate::string_enum;");
    for e in c.enums.iter().filter(|e| e.rust) {
        o.blank();
        o.line("string_enum! {");
        o.line(&format!("    /// {}", e.doc));
        o.line(&format!("    pub enum {} {{", e.name));
        for v in &e.values {
            o.line(&format!("        /// {}", v.doc));
            o.line(&format!("        {} = \"{}\",", pascal(&v.value), v.value));
        }
        o.line("    }");
        o.line("}");
    }
    o.finish()
}

fn handles(c: &Contract) -> String {
    let mut o = Out::default();
    head(&mut o, "Opaque numeric handles and host-object marker types.");
    let has_opaque = c.types.iter().any(|t| t.rust && t.kind == TypeKind::Opaque);
    if has_opaque {
        o.line("use serde::{Deserialize, Serialize};");
    }
    for t in c.types.iter().filter(|t| t.rust && t.kind == TypeKind::Opaque) {
        if t.rust_repr.as_deref() == Some("u32") {
            o.blank();
            o.line(&format!("/// {}", t.doc));
            o.line("#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]");
            o.line("#[serde(transparent)]");
            o.line(&format!("pub struct {}(pub u32);", t.name));
        }
    }
    for t in c.types.iter().filter(|t| t.rust && t.kind == TypeKind::Object) {
        o.blank();
        o.line(&format!("/// {}", t.doc));
        o.line("#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]");
        o.line(&format!("pub struct {};", t.name));
    }
    o.finish()
}

/// Contribution specs, and the records only they hold.
fn spec_records(c: &Contract) -> HashSet<&str> {
    let mut set: HashSet<&str> = c.contributions.iter().map(|k| k.spec.as_str()).collect();
    let mut grew = true;
    while grew {
        grew = false;
        let nested: Vec<&str> = set
            .iter()
            .filter_map(|n| c.type_def(n))
            .flat_map(|t| t.fields.iter())
            .filter(|f| !sig::is_function(&f.ty))
            .flat_map(|f| sig::identifiers(&f.ty))
            .filter_map(|n| c.type_def(&n).filter(|t| t.kind == TypeKind::Record).map(|t| t.name.as_str()))
            .collect();
        for n in nested {
            grew |= set.insert(n);
        }
    }
    set
}

fn records(c: &Contract, doc: &str, list: &[&TypeDef], exhaustive: bool) -> Result<String, String> {
    let mut o = Out::default();
    head(&mut o, doc);
    o.line("#![allow(unused_imports)]");
    o.blank();
    o.line("use std::collections::BTreeMap;");
    o.blank();
    o.line("use serde::{Deserialize, Serialize};");
    o.line("use serde_json::Value;");
    o.blank();
    o.line("use super::*;");
    o.line("use crate::{ColorSpec, impl_record};");
    for t in list {
        o.blank();
        o.line(&format!("/// {}", t.doc));
        o.line("#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]");
        o.line("#[serde(rename_all = \"camelCase\")]");
        if !exhaustive {
            o.line("#[non_exhaustive]");
        }
        o.line(&format!("pub struct {} {{", t.name));
        let fields = c.fields_of(t);
        let (mut data, mut callbacks, mut handles) = (Vec::new(), Vec::new(), Vec::new());
        for f in &fields {
            match types::field(c, &f.ty).map_err(|e| format!("{}.{}: {e}", t.name, f.name))? {
                RustField::Data(ty) => {
                    o.line(&format!("    /// {}", f.doc));
                    // Accept either a JSON array or an empty object for list fields.
                    if ty.starts_with("Vec<") {
                        o.line("    #[serde(deserialize_with = \"crate::lenient::seq\")]");
                    } else if ty.starts_with("Option<Vec<") {
                        o.line("    #[serde(default, deserialize_with = \"crate::lenient::opt_seq\")]");
                    }
                    o.line(&format!("    pub {}: {ty},", snake(&f.name)));
                    data.push(f.name.as_str());
                }
                RustField::DataOrCallback(ty) => {
                    o.line(&format!("    /// {}", f.doc));
                    o.line(&format!("    pub {}: {ty},", snake(&f.name)));
                    data.push(f.name.as_str());
                    callbacks.push(f.name.as_str());
                }
                RustField::Callback => callbacks.push(f.name.as_str()),
                RustField::Handle => handles.push(f.name.as_str()),
            }
        }
        o.line("}");
        o.line(&format!(
            "impl_record!({}, [{}], [{}], [{}]);",
            t.name,
            quote_list(&data),
            quote_list(&callbacks),
            quote_list(&handles),
        ));
    }
    Ok(o.finish())
}

fn nodes(c: &Contract) -> Result<String, String> {
    let mut o = Out::default();
    head(&mut o, "The `ui.*` node vocabulary and each node's props, for decoding props tables by key.");
    o.line("use crate::props::PackedProps;");
    o.line("use crate::{PropsSpec, string_enum};");
    o.blank();
    o.line("string_enum! {");
    o.line("    /// A `ui.*` node constructor.");
    o.line("    pub enum NodeKind {");
    for n in &c.nodes {
        o.line(&format!("        /// {}", n.doc));
        o.line(&format!("        {} = \"{}\",", pascal(&n.name), n.name));
    }
    o.line("    }");
    o.line("}");
    o.blank();
    o.line("string_enum! {");
    o.line("    /// What a node is for.");
    o.line("    pub enum NodeCategory {");
    let categories = unique_order(c.nodes.iter().map(|n| n.category.as_str()));
    for cat in &categories {
        o.line(&format!("        /// `{cat}` nodes."));
        o.line(&format!("        {} = \"{cat}\",", pascal(cat)));
    }
    o.line("    }");
    o.line("}");
    o.blank();
    o.line("impl NodeKind {");
    o.line("    pub fn category(self) -> NodeCategory {");
    o.line("        match self {");
    for cat in &categories {
        let names: Vec<String> = c.nodes.iter().filter(|n| n.category == *cat).map(|n| format!("Self::{}", pascal(&n.name))).collect();
        o.line(&format!("            {} => NodeCategory::{},", names.join(" | "), pascal(cat)));
    }
    o.line("        }");
    o.line("    }");
    o.blank();
    o.line("    /// The host renders it with a native engine.");
    o.line("    pub fn is_native(self) -> bool {");
    o.line("        self.category() == NodeCategory::Native");
    o.line("    }");
    o.blank();
    o.line("    /// Its props, by key.");
    o.line("    pub fn props(self) -> &'static PropsSpec {");
    o.line("        match self {");
    let props = unique_order(c.nodes.iter().map(|n| n.props.as_str()));
    for p in &props {
        let names: Vec<String> = c.nodes.iter().filter(|n| n.props == *p).map(|n| format!("Self::{}", pascal(&n.name))).collect();
        o.line(&format!("            {} => &{},", names.join(" | "), upper(p)));
    }
    o.line("        }");
    o.line("    }");
    o.line("}");
    let mut emitted: Vec<&str> = Vec::new();
    let mut queue: Vec<&str> = props.clone();
    while let Some(p) = queue.pop() {
        if emitted.contains(&p) {
            continue;
        }
        emitted.push(p);
        if let Some(t) = c.type_def(p) {
            queue.extend(t.extends.iter().map(String::as_str));
        }
    }
    emitted.sort_unstable();
    let defs: Vec<&TypeDef> = emitted.into_iter().filter_map(|p| c.type_def(p)).collect();
    if defs.len() >= usize::from(u8::MAX) {
        return Err("node props table exceeds 254 entries".to_owned());
    }
    let index: HashMap<&str, u8> = defs.iter().enumerate().map(|(i, t)| (t.name.as_str(), i as u8)).collect();
    let mut pool = String::new();
    let mut pool_map: HashMap<String, (u16, u8)> = HashMap::new();
    let mut ty_off: Vec<u16> = Vec::new();
    let mut ty_len: Vec<u8> = Vec::new();
    let mut ty_map: HashMap<(u16, u8), u8> = HashMap::new();
    let mut prop_name_off: Vec<u16> = Vec::new();
    let mut prop_name_len: Vec<u8> = Vec::new();
    let mut prop_tag_req: Vec<u8> = Vec::new();
    let mut prop_ty_idx: Vec<u8> = Vec::new();
    let mut spec_name_off: Vec<u16> = Vec::new();
    let mut spec_name_len: Vec<u8> = Vec::new();
    let mut spec_base: Vec<u8> = Vec::new();
    let mut spec_start: Vec<u16> = Vec::new();
    for t in &defs {
        let (off, len) = intern_str(&mut pool, &mut pool_map, &t.name)?;
        spec_name_off.push(off);
        spec_name_len.push(len);
        let base = match t.extends.first() {
            Some(b) => *index.get(b.as_str()).ok_or_else(|| format!("missing base props `{b}` for `{}`", t.name))?,
            None => u8::MAX,
        };
        spec_base.push(base);
        spec_start.push(u16::try_from(prop_name_off.len()).map_err(|_| "node props count exceeds u16::MAX".to_owned())?);
        for f in &t.fields {
            let (poff, plen) = intern_str(&mut pool, &mut pool_map, &f.name)?;
            let expr = types::prop(c, &f.ty);
            let (tag, ty_arg) = encode_prop_type(&expr)?;
            let required = !f.ty.trim_end().ends_with('?');
            let ty_idx = match ty_arg {
                Some(arg) => {
                    let pos = intern_str(&mut pool, &mut pool_map, arg)?;
                    match ty_map.entry(pos) {
                        Entry::Occupied(entry) => *entry.get(),
                        Entry::Vacant(entry) => {
                            let idx = u8::try_from(ty_off.len()).map_err(|_| "node prop type-arg table exceeds 254 entries".to_owned())?;
                            if idx == u8::MAX {
                                return Err("node prop type-arg table exceeds 254 entries".to_owned());
                            }
                            ty_off.push(pos.0);
                            ty_len.push(pos.1);
                            *entry.insert(idx)
                        }
                    }
                }
                None => u8::MAX,
            };
            prop_name_off.push(poff);
            prop_name_len.push(plen);
            prop_tag_req.push(tag | if required { 0x80 } else { 0 });
            prop_ty_idx.push(ty_idx);
        }
    }
    spec_start.push(u16::try_from(prop_name_off.len()).map_err(|_| "node props count exceeds u16::MAX".to_owned())?);
    o.blank();
    o.line("static PACKED_PROPS: PackedProps = PackedProps {");
    o.line(&format!("    pool: {pool:?},"));
    emit_num_array(&mut o, "prop_name_off", &prop_name_off);
    emit_num_array(&mut o, "prop_name_len", &prop_name_len);
    emit_num_array(&mut o, "prop_tag_req", &prop_tag_req);
    emit_num_array(&mut o, "prop_ty_idx", &prop_ty_idx);
    emit_num_array(&mut o, "ty_off", &ty_off);
    emit_num_array(&mut o, "ty_len", &ty_len);
    emit_num_array(&mut o, "spec_name_off", &spec_name_off);
    emit_num_array(&mut o, "spec_name_len", &spec_name_len);
    emit_num_array(&mut o, "spec_base", &spec_base);
    emit_num_array(&mut o, "spec_start", &spec_start);
    o.line("    unpacked: std::sync::OnceLock::new(),");
    o.line("};");
    for (i, t) in defs.iter().enumerate() {
        o.blank();
        o.line(&format!("/// `{}`.", t.name));
        o.line(&format!("pub static {}: PropsSpec = PropsSpec::packed(&PACKED_PROPS, {i});", upper(&t.name)));
    }
    Ok(o.finish())
}

fn intern_str(pool: &mut String, map: &mut HashMap<String, (u16, u8)>, s: &str) -> Result<(u16, u8), String> {
    if let Some(&pos) = map.get(s) {
        return Ok(pos);
    }
    let off = u16::try_from(pool.len()).map_err(|_| "node props string pool exceeds u16::MAX".to_owned())?;
    let len = u8::try_from(s.len()).map_err(|_| format!("node prop string `{s}` exceeds u8::MAX"))?;
    pool.push_str(s);
    map.insert(s.to_owned(), (off, len));
    Ok((off, len))
}

fn encode_prop_type(expr: &str) -> Result<(u8, Option<&str>), String> {
    for (prefix, tag) in [
        ("PropType::Enum(\"", 7),
        ("PropType::Handle(\"", 12),
        ("PropType::Record(\"", 13),
        ("PropType::List(\"", 14),
    ] {
        if let Some(arg) = expr.strip_prefix(prefix).and_then(|s| s.strip_suffix("\")")) {
            return Ok((tag, Some(arg)));
        }
    }
    let tag = match expr {
        "PropType::Number" => 0,
        "PropType::Integer" => 1,
        "PropType::String" => 2,
        "PropType::Bool" => 3,
        "PropType::Color" => 4,
        "PropType::Size" => 5,
        "PropType::MemoVersion" => 6,
        "PropType::Handler" => 8,
        "PropType::Function" => 9,
        "PropType::Node" => 10,
        "PropType::Nodes" => 11,
        "PropType::Map" => 15,
        "PropType::Any" => 16,
        other => return Err(format!("unknown PropType expression `{other}`")),
    };
    Ok((tag, None))
}

fn emit_num_array(o: &mut Out, name: &str, items: &[impl std::fmt::Display]) {
    if items.is_empty() {
        o.line(&format!("    {name}: &[],"));
        return;
    }
    o.line(&format!("    {name}: &["));
    for chunk in items.chunks(20) {
        let row: Vec<String> = chunk.iter().map(ToString::to_string).collect();
        o.line(&format!("        {},", row.join(", ")));
    }
    o.line("    ],");
}

fn unique_order<'a>(iter: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut out = Vec::new();
    for item in iter {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

fn registry(c: &Contract) -> String {
    let mut o = Out::default();
    head(&mut o, "Contribution kinds, services and context events, with the halves that offer them.");
    o.line("use crate::{Half, string_enum};");
    o.blank();
    let (major, minor) = c.contract.split_once('.').unwrap_or((&c.contract, "0"));
    o.line("/// The contract version this crate describes.");
    o.line(&format!("pub const CONTRACT: &str = \"{}\";", c.contract));
    o.line(&format!("pub const CONTRACT_MAJOR: u16 = {major};"));
    o.line(&format!("pub const CONTRACT_MINOR: u16 = {minor};"));
    o.blank();
    o.line("string_enum! {");
    o.line("    /// A contribution kind, by its contract name.");
    o.line("    pub enum ContributionKind {");
    for k in &c.contributions {
        o.line(&format!("        /// {}", k.doc));
        o.line(&format!("        {} = \"{}\",", pascal(&k.kind), k.kind));
    }
    o.line("    }");
    o.line("}");
    o.blank();
    o.line("impl ContributionKind {");
    for (what, doc, value) in [
        ("method", "The context method that adds it, such as `AddCommand`.", 0),
        ("spec", "The spec record it takes.", 1),
    ] {
        o.line(&format!("    /// {doc}"));
        o.line(&format!("    pub fn {what}(self) -> &'static str {{"));
        o.line("        match self {");
        for k in &c.contributions {
            let v = if value == 0 { &k.method } else { &k.spec };
            o.line(&format!("            Self::{} => \"{v}\",", pascal(&k.kind)));
        }
        o.line("        }");
        o.line("    }");
        o.blank();
    }
    o.line("    /// The halves that may add it.");
    o.line("    pub fn halves(self) -> &'static [Half] {");
    o.line("        match self {");
    for k in &c.contributions {
        o.line(&format!("            Self::{} => {},", pascal(&k.kind), halves_expr(&k.halves, "Half")));
    }
    o.line("        }");
    o.line("    }");
    o.line("}");
    o.blank();
    o.line("string_enum! {");
    o.line("    /// A host service, by the name `ctx.GetService` takes.");
    o.line("    pub enum ServiceName {");
    for s in &c.services {
        o.line(&format!("        /// {}", s.doc));
        o.line(&format!("        {} = \"{}\",", s.name, s.name));
    }
    o.line("    }");
    o.line("}");
    o.blank();
    o.line("impl ServiceName {");
    o.line("    /// The halves that may get it.");
    o.line("    pub fn halves(self) -> &'static [Half] {");
    o.line("        match self {");
    for s in &c.services {
        o.line(&format!("            Self::{} => {},", s.name, halves_expr(&s.halves, "Half")));
    }
    o.line("        }");
    o.line("    }");
    o.blank();
    o.line("    /// Its methods, signals and fields, by name.");
    o.line("    pub fn members(self) -> &'static [&'static str] {");
    o.line("        match self {");
    for s in &c.services {
        let names: Vec<&str> = s.members.iter().map(|m| m.name.as_str()).collect();
        o.line(&format!("            Self::{} => &[{}],", s.name, quote_list(&names)));
    }
    o.line("        }");
    o.line("    }");
    o.line("}");
    o.blank();
    o.line("string_enum! {");
    o.line("    /// A signal on a plugin context.");
    o.line("    pub enum ContextEvent {");
    for e in &c.events {
        o.line(&format!("        /// {}", e.doc));
        o.line(&format!("        {} = \"{}\",", e.name, e.name));
    }
    o.line("    }");
    o.line("}");
    o.blank();
    o.line("impl ContextEvent {");
    o.line("    /// The halves whose context has it.");
    o.line("    pub fn halves(self) -> &'static [Half] {");
    o.line("        match self {");
    for e in &c.events {
        o.line(&format!("            Self::{} => {},", e.name, halves_expr(&e.halves, "Half")));
    }
    o.line("        }");
    o.line("    }");
    o.line("}");
    o.finish()
}

fn manifest(c: &Contract) -> Result<String, String> {
    let mut o = Out::default();
    head(&mut o, "plugin.toml, decoded with any serde TOML parser.");
    o.line("use serde::{Deserialize, Serialize};");
    o.blank();
    o.line("use super::*;");
    manifest_struct(&mut o, c, "Manifest", &c.manifest.doc, &c.manifest.fields)?;
    for f in c.manifest.fields.iter().filter(|f| f.ty == "table[]") {
        manifest_struct(&mut o, c, &manifest_table(&f.name), &f.doc, &f.fields)?;
    }
    Ok(o.finish())
}

fn manifest_struct(o: &mut Out, c: &Contract, name: &str, doc: &str, fields: &[super::model::ManifestField]) -> Result<(), String> {
    o.blank();
    o.line(&format!("/// {doc}"));
    o.line("#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]");
    o.line("#[non_exhaustive]");
    o.line(&format!("pub struct {name} {{"));
    let mut defaults = Vec::new();
    for f in fields {
        let ty = match (f.ty.as_str(), &f.enum_name) {
            ("string", _) => "String".to_owned(),
            ("string[]", _) => "Vec<String>".to_owned(),
            ("enum", Some(e)) => e.clone(),
            ("enum[]", Some(e)) => format!("Vec<{e}>"),
            ("table[]", _) => format!("Vec<{}>", manifest_table(&f.name)),
            (other, _) => return Err(format!("manifest field `{}`: no Rust type for `{other}`", f.name)),
        };
        o.line(&format!("    /// {}", f.doc));
        match (&f.default, f.required, f.ty.as_str()) {
            (Some(d), _, "enum") => {
                let first = f.enum_name.as_deref().and_then(|e| c.enum_def(e)).and_then(|e| e.values.first()).map(|v| v.value.as_str());
                if first != Some(d.as_str()) {
                    return Err(format!("manifest field `{}`: an enum default must be the enum's first value", f.name));
                }
                o.line("    #[serde(default)]");
                o.line(&format!("    pub {}: {ty},", snake(&f.name)));
            }
            (Some(d), _, _) => {
                let func = format!("default_{}_{}", snake(name), snake(&f.name));
                o.line(&format!("    #[serde(default = \"{func}\")]"));
                o.line(&format!("    pub {}: {ty},", snake(&f.name)));
                defaults.push((func, ty, d.clone()));
            }
            (None, true, _) => o.line(&format!("    pub {}: {ty},", snake(&f.name))),
            (None, false, t) if t.ends_with("[]") => {
                o.line("    #[serde(default, skip_serializing_if = \"Vec::is_empty\")]");
                o.line(&format!("    pub {}: {ty},", snake(&f.name)));
            }
            (None, false, _) => {
                o.line("    #[serde(default, skip_serializing_if = \"Option::is_none\")]");
                o.line(&format!("    pub {}: Option<{ty}>,", snake(&f.name)));
            }
        }
    }
    o.line("}");
    for (func, ty, value) in defaults {
        o.blank();
        o.line(&format!("fn {func}() -> {ty} {{"));
        o.line(&format!("    \"{value}\".to_owned()"));
        o.line("}");
    }
    Ok(())
}

/// The struct for one entry of a `[[table]]` key: `stores` is `ManifestStore`.
fn manifest_table(key: &str) -> String {
    let name = format!("Manifest{}", pascal(key));
    name.strip_suffix('s').map(str::to_owned).unwrap_or(name)
}
