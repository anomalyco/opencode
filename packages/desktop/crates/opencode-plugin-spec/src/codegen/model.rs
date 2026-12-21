//! contract.json as data. Type strings use the canonical contract DSL; [`super::sig`] reads them.

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contract {
    #[serde(rename = "$comment")]
    pub _comment: Option<String>,
    pub contract: String,
    pub versioning: Versioning,
    pub tokens: Vec<Token>,
    pub enums: Vec<EnumDef>,
    pub types: Vec<TypeDef>,
    pub context: Context,
    pub contributions: Vec<ContributionDef>,
    pub services: Vec<Service>,
    pub events: Vec<Event>,
    pub nodes: Vec<Node>,
    #[serde(rename = "uiExtras")]
    pub ui_extras: Vec<Member>,
    #[serde(rename = "pluginModule")]
    pub plugin_module: Vec<Member>,
    pub globals: Vec<Global>,
    pub manifest: Manifest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Versioning {
    pub format: String,
    pub rules: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Token {
    pub name: String,
    pub group: String,
    pub doc: String,
    pub since: Option<String>,
    pub fallback: Option<String>,
    pub deprecated: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumDef {
    pub name: String,
    pub doc: String,
    #[serde(default)]
    pub rust: bool,
    pub values: Vec<EnumValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumValue {
    pub value: String,
    pub doc: String,
    pub since: Option<String>,
    pub deprecated: Option<String>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TypeKind {
    /// The semantic token union, filled from `tokens`.
    Tokens,
    /// A nominal type the host owns; plugin code sees no structure.
    Opaque,
    /// `type Name = <type>`.
    Alias,
    /// Plain data: fields only.
    Record,
    /// A host object: fields, methods and signals.
    Object,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeDef {
    pub name: String,
    pub kind: TypeKind,
    pub doc: String,
    #[serde(rename = "type")]
    pub ty: Option<String>,
    pub generics: Option<String>,
    #[serde(default)]
    pub rust: bool,
    /// Underlying Rust representation for `kind: "opaque"` types marked `rust: true` (e.g. `"u32"`).
    #[serde(default, rename = "rustRepr")]
    pub rust_repr: Option<String>,
    /// Emit a direct static-key JS object field decoder preserving `"{Type}: unknown {field} {val:?}"`.
    #[serde(default, rename = "fieldDecode")]
    pub field_decode: bool,
    /// The official Desktop plugin API's name for the same thing.
    pub official: Option<String>,
    #[serde(default)]
    pub extends: Vec<String>,
    #[serde(default)]
    pub fields: Vec<Field>,
    #[serde(default)]
    pub members: Vec<Member>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub doc: String,
    pub since: Option<String>,
    pub deprecated: Option<String>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MemberKind {
    Field,
    Method,
    Signal,
    Function,
    Library,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub name: String,
    pub kind: MemberKind,
    pub doc: String,
    /// A field's type.
    #[serde(rename = "type")]
    pub ty: Option<String>,
    /// A method's or function's `(params) -> returns`, without `this`/`self`.
    pub sig: Option<String>,
    /// A signal's payload types, comma-separated; `()` for none.
    pub payload: Option<String>,
    pub generics: Option<String>,
    #[serde(default)]
    pub yields: bool,
    #[serde(default)]
    pub halves: Vec<String>,
    /// Per-method Rust codegen opt-out for `rust: true` services (`Some(false)` keeps the method
    /// handwritten alongside `binding::register` while still emitting its static `KEY_*`).
    #[serde(default)]
    pub rust: Option<bool>,
    /// Required rationale when a `rust: false` service method has a signature codegen could bind.
    #[serde(default, rename = "rustReason")]
    pub rust_reason: Option<String>,
    #[serde(default)]
    pub capability: Option<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub channels: Vec<String>,
    #[serde(default)]
    pub platforms: Vec<String>,
    pub since: Option<String>,
    pub deprecated: Option<String>,
}

/// Borrowed access-gate metadata shared across services, members, and contributions.
#[derive(Clone, Copy, Default)]
pub struct Gate<'a> {
    pub capability: Option<&'a str>,
    pub tier: Option<&'a str>,
    pub channels: &'a [String],
    pub platforms: &'a [String],
}

impl Gate<'_> {
    pub fn is_empty(self) -> bool {
        self.capability.is_none()
            && self.tier.is_none()
            && self.channels.is_empty()
            && self.platforms.is_empty()
    }
}

impl Member {
    pub fn gate(&self) -> Gate<'_> {
        Gate {
            capability: self.capability.as_deref(),
            tier: self.tier.as_deref(),
            channels: &self.channels,
            platforms: &self.platforms,
        }
    }

    /// Whether this member participates in generated Rust service bindings on a `rust: true` service.
    pub fn is_rust_bound(&self) -> bool {
        self.rust != Some(false)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub doc: String,
    pub members: Vec<Member>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContributionDef {
    pub kind: String,
    pub method: String,
    pub spec: String,
    pub returns: Option<String>,
    pub halves: Vec<String>,
    pub doc: String,
    #[serde(default)]
    pub capability: Option<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub channels: Vec<String>,
    #[serde(default)]
    pub platforms: Vec<String>,
    pub since: Option<String>,
}

impl ContributionDef {
    pub fn gate(&self) -> Gate<'_> {
        Gate {
            capability: self.capability.as_deref(),
            tier: self.tier.as_deref(),
            channels: &self.channels,
            platforms: &self.platforms,
        }
    }

    pub fn returns(&self) -> &str {
        self.returns.as_deref().unwrap_or("Contribution")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub name: String,
    pub halves: Vec<String>,
    #[serde(default)]
    pub rust: bool,
    /// Documented rationale when an entire service remains `rust: false`.
    #[serde(default, rename = "rustReason")]
    pub rust_reason: Option<String>,
    pub doc: String,
    pub members: Vec<Member>,
    #[serde(default)]
    pub capability: Option<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub channels: Vec<String>,
    #[serde(default)]
    pub platforms: Vec<String>,
    pub since: Option<String>,
}

impl Service {
    pub fn gate(&self) -> Gate<'_> {
        Gate {
            capability: self.capability.as_deref(),
            tier: self.tier.as_deref(),
            channels: &self.channels,
            platforms: &self.platforms,
        }
    }

    /// Whether this service is only compiled and registered on native desktop targets.
    pub fn is_desktop_only(&self) -> bool {
        self.platforms.len() == 1 && self.platforms[0] == "desktop"
    }

    pub fn type_name(&self) -> String {
        format!("{}Service", self.name)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub name: String,
    pub halves: Vec<String>,
    pub payload: String,
    pub doc: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub name: String,
    pub category: String,
    pub sig: String,
    pub props: String,
    pub doc: String,
    pub native: Option<Native>,
    pub since: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Native {
    pub engine: String,
    pub native: String,
    pub js: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Global {
    pub name: String,
    pub kind: MemberKind,
    pub doc: String,
    pub sig: Option<String>,
    #[serde(default)]
    pub members: Vec<Member>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub doc: String,
    pub fields: Vec<ManifestField>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestField {
    pub name: String,
    /// `string`, `string[]`, `enum`, `enum[]` or `table[]`.
    #[serde(rename = "type")]
    pub ty: String,
    pub doc: String,
    #[serde(default)]
    pub required: bool,
    pub pattern: Option<String>,
    pub default: Option<String>,
    pub format: Option<String>,
    #[serde(rename = "enum")]
    pub enum_name: Option<String>,
    #[serde(default)]
    pub fields: Vec<ManifestField>,
}

impl Contract {
    pub fn type_def(&self, name: &str) -> Option<&TypeDef> {
        self.types.iter().find(|t| t.name == name)
    }

    pub fn enum_def(&self, name: &str) -> Option<&EnumDef> {
        self.enums.iter().find(|e| e.name == name)
    }

    /// A record's fields with its `extends` records' fields first, flattened.
    pub fn fields_of(&self, ty: &TypeDef) -> Vec<Field> {
        ty.extends
            .iter()
            .filter_map(|base| self.type_def(base))
            .flat_map(|base| self.fields_of(base))
            .chain(ty.fields.iter().cloned())
            .fold(Vec::new(), |mut all: Vec<Field>, f| {
                match all.iter_mut().find(|g| g.name == f.name) {
                    Some(g) => *g = f,
                    None => all.push(f),
                }
                all
            })
    }

    pub fn services_for(&self, half: &str) -> impl Iterator<Item = &Service> {
        self.services.iter().filter(move |s| s.halves.iter().any(|h| h == half))
    }

    pub fn contributions_for(&self, half: &str) -> impl Iterator<Item = &ContributionDef> {
        self.contributions.iter().filter(move |c| c.halves.iter().any(|h| h == half))
    }
}

pub const HALVES: [&str; 2] = ["window", "app"];

pub fn context_type(half: &str) -> &'static str {
    if half == "app" { "AppContext" } else { "WindowContext" }
}
