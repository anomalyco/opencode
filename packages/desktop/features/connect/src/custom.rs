//! Custom provider 2-step form validation, models.dev autocomplete state, and submit state machine.
//! Step 1 ([`Step::Endpoint`]) collects the adapter format, display name, ID, base URL, optional
//! API key, and optional headers. Step 2 ([`Step::Models`]) configures optional gateway discovery
//! and/or manual models with live `models.dev` autocomplete and editable limits/capabilities.

use opencode_kit::integration::{CatalogModel, CustomDiscoveryInput, CustomProviderInput, CustomProviderModel};
use rune::TextEdit;
use rustc_hash::{FxHashMap, FxHashSet};

/// Synthetic picker row identifier for opening the custom provider form.
pub const ROW_ID: &str = "__custom__";

/// How long to wait for the server's reloaded models after saving before closing the dialog.
pub const MODELS_TIMEOUT_MS: u64 = 10_000;

/// Debounce before firing `GET /api/experimental/model/catalog` as the user types.
pub const SEARCH_DEBOUNCE_MS: u64 = 120;

/// Default context window shown as placeholder when no limit is set (`Model.Info.default`).
pub const DEFAULT_CONTEXT_PLACEHOLDER: &str = "200000";

/// Default max output shown as placeholder when no limit is set (`Model.Info.default`).
pub const DEFAULT_OUTPUT_PLACEHOLDER: &str = "32000";

/// Boxed payload for `ConnectRequest::CreateCustomProvider`.
#[derive(Clone, Debug)]
pub struct CreateRequest {
    pub session: u32,
    pub attempt: u32,
    pub dir: Option<String>,
    pub input: CustomProviderInput,
}

/// Active step of the custom provider wizard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Endpoint,
    Models,
}

/// Bundled adapter packages accepted by `POST /api/experimental/provider/custom`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Package {
    #[default]
    OpenAiCompatible,
    AnthropicCompatible,
}

impl Package {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "@opencode/ai/providers/openai-compatible",
            Self::AnthropicCompatible => "@opencode/ai/providers/anthropic-compatible",
        }
    }
}

/// Gateway model-list formats supported by `GatewayDiscoveryPlugin`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiscoveryFormat {
    #[default]
    OpenAi,
    OpenRouter,
    LiteLlm,
}

impl DiscoveryFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::OpenRouter => "openrouter",
            Self::LiteLlm => "litellm",
        }
    }

    pub const fn default_path(self) -> &'static str {
        match self {
            Self::OpenAi | Self::OpenRouter => "/v1/models",
            Self::LiteLlm => "/v1/model/info",
        }
    }
}

/// Explicit gateway discovery toggle state.
#[derive(Default)]
pub enum Discovery {
    #[default]
    Off,
    On { format: DiscoveryFormat, path: Box<TextEdit> },
}

impl Discovery {
    pub fn is_on(&self) -> bool {
        matches!(self, Self::On { .. })
    }

    pub fn toggle(&mut self, on: bool) {
        *self = if on {
            match std::mem::take(self) {
                Self::On { format, path } => Self::On { format, path },
                Self::Off => Self::On { format: DiscoveryFormat::default(), path: Box::new(TextEdit::new("")) },
            }
        } else {
            Self::Off
        };
    }
}

/// Explicit models.dev autocomplete dropdown state (no `bool` + `Option` flags).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Suggestions {
    #[default]
    Closed,
    /// Keeping previous `items` while fetching avoids flashing an empty dropdown between keystrokes.
    Loading { generation: u32, items: Box<[CatalogModel]> },
    Ready { generation: u32, items: Box<[CatalogModel]>, active: Option<usize> },
}

impl Suggestions {
    pub fn is_open(&self) -> bool {
        !matches!(self, Self::Closed)
    }

    pub fn items(&self) -> &[CatalogModel] {
        match self {
            Self::Closed => &[],
            Self::Loading { items, .. } | Self::Ready { items, .. } => items,
        }
    }

    pub fn active(&self) -> Option<usize> {
        match self {
            Self::Ready { active, .. } => *active,
            _ => None,
        }
    }

    pub fn begin(&mut self, generation: u32) {
        let items = match std::mem::take(self) {
            Self::Closed => Box::from([]),
            Self::Loading { items, .. } | Self::Ready { items, .. } => items,
        };
        *self = Self::Loading { generation, items };
    }

    pub fn apply(&mut self, generation: u32, items: Box<[CatalogModel]>) {
        let matches_gen = match self {
            Self::Loading { generation: cur, .. } | Self::Ready { generation: cur, .. } => *cur == generation,
            Self::Closed => false,
        };
        if !matches_gen {
            return;
        }
        let active = (!items.is_empty()).then_some(0);
        *self = Self::Ready { generation, items, active };
    }

    pub fn close(&mut self) {
        *self = Self::Closed;
    }

    pub fn move_active(&mut self, down: bool, total: usize) {
        if total == 0 {
            return;
        }
        let Self::Ready { active, .. } = self else { return };
        *active = Some(match (*active, down) {
            (None, true) => 0,
            (None, false) => total - 1,
            (Some(i), true) => (i + 1) % total,
            (Some(i), false) => (i + total - 1) % total,
        });
    }

    pub fn set_active(&mut self, index: Option<usize>) {
        if let Self::Ready { active, .. } = self {
            *active = index;
        }
    }
}

/// Whether the provider ID tracks the display name or was edited by hand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IdMode {
    #[default]
    FollowName,
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorKey {
    Name,
    Id,
    BaseUrl,
    Header(u32),
    DiscoveryPath,
    Models,
    ModelId(u32),
    ModelContext(u32),
    ModelOutput(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldError {
    Required,
    IdInvalid,
    IdTaken,
    UrlInvalid,
    PathInvalid,
    ModelsRequired,
    ModelDuplicate,
    PositiveInt,
    HeaderIncomplete,
}

impl FieldError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Required => opencode_i18n::t!("rune.connect.custom.error.required"),
            Self::IdInvalid => opencode_i18n::t!("rune.connect.custom.error.idInvalid"),
            Self::IdTaken => opencode_i18n::t!("rune.connect.custom.error.idTaken"),
            Self::UrlInvalid => opencode_i18n::t!("rune.connect.custom.error.urlInvalid"),
            Self::PathInvalid => opencode_i18n::t!("rune.connect.custom.error.pathInvalid"),
            Self::ModelsRequired => opencode_i18n::t!("rune.connect.custom.error.modelsRequired"),
            Self::ModelDuplicate => opencode_i18n::t!("rune.connect.custom.error.modelDuplicate"),
            Self::PositiveInt => opencode_i18n::t!("rune.connect.custom.error.positiveInt"),
            Self::HeaderIncomplete => opencode_i18n::t!("rune.connect.custom.error.headerIncomplete"),
        }
    }
}

pub struct ModelRow {
    pub id: u32,
    pub model_id: TextEdit,
    pub name: TextEdit,
    pub context: TextEdit,
    pub output: TextEdit,
    pub tools: bool,
    pub images: bool,
    pub reasoning: bool,
    /// True once limits/capabilities came from models.dev or the user toggled/edited them.
    pub custom_caps: bool,
}

impl ModelRow {
    pub fn from_catalog(id: u32, entry: &CatalogModel) -> Self {
        Self {
            id,
            model_id: TextEdit::new(&entry.id),
            name: TextEdit::new(&entry.name),
            context: TextEdit::new(entry.context.to_string()),
            output: TextEdit::new(entry.output.to_string()),
            tools: entry.tools,
            images: entry.images,
            reasoning: entry.reasoning,
            custom_caps: true,
        }
    }

    pub fn blank(id: u32, initial_id: &str) -> Self {
        Self {
            id,
            model_id: TextEdit::new(initial_id),
            name: TextEdit::new(""),
            context: TextEdit::new(""),
            output: TextEdit::new(""),
            tools: true,
            images: true,
            reasoning: false,
            custom_caps: false,
        }
    }

    pub fn has_error(&self, errors: &FxHashMap<ErrorKey, FieldError>) -> bool {
        errors.contains_key(&ErrorKey::ModelId(self.id))
            || errors.contains_key(&ErrorKey::ModelContext(self.id))
            || errors.contains_key(&ErrorKey::ModelOutput(self.id))
    }

    /// Compact summary shown on a collapsed model card (e.g. `200k ctx · 64k out · Tools · Reasoning`).
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(5);
        match (parse_positive_int(&self.context.text), parse_positive_int(&self.output.text)) {
            (Ok(Some(c)), Ok(Some(o))) => {
                parts.push(format!("{} ctx", format_tokens(c)));
                parts.push(format!("{} out", format_tokens(o)));
            }
            (Ok(Some(c)), _) => parts.push(format!("{} ctx", format_tokens(c))),
            (_, Ok(Some(o))) => parts.push(format!("{} out", format_tokens(o))),
            _ => parts.push(opencode_i18n::t!("rune.connect.custom.models.defaultLimits").to_owned()),
        }
        if self.tools {
            parts.push(opencode_i18n::t!("rune.connect.custom.models.cap.tools").to_owned());
        }
        if self.images {
            parts.push(opencode_i18n::t!("rune.connect.custom.models.cap.images").to_owned());
        }
        if self.reasoning {
            parts.push(opencode_i18n::t!("rune.connect.custom.models.cap.reasoning").to_owned());
        }
        parts.join(" · ")
    }
}

pub struct HeaderRow {
    pub id: u32,
    pub name: TextEdit,
    pub value: TextEdit,
}

/// Transient input state owned by the open Connect dialog while on the Custom provider step.
pub struct Form {
    pub package: Package,
    pub name: TextEdit,
    pub id: TextEdit,
    pub id_mode: IdMode,
    pub base_url: TextEdit,
    pub api_key: TextEdit,
    pub headers: Vec<HeaderRow>,
    pub discovery: Discovery,
    pub model_search: TextEdit,
    pub suggestions: Suggestions,
    pub next_search: u32,
    pub models: Vec<ModelRow>,
    pub expanded_model: Option<u32>,
    next_row: u32,
    pub errors: FxHashMap<ErrorKey, FieldError>,
}

impl Default for Form {
    fn default() -> Self {
        let mut name = TextEdit::new("");
        name.focused = true;
        Self {
            package: Package::OpenAiCompatible,
            name,
            id: TextEdit::new(""),
            id_mode: IdMode::FollowName,
            base_url: TextEdit::new(""),
            api_key: TextEdit::new(""),
            headers: Vec::new(),
            discovery: Discovery::Off,
            model_search: TextEdit::new(""),
            suggestions: Suggestions::Closed,
            next_search: 0,
            models: Vec::new(),
            expanded_model: None,
            next_row: 1,
            errors: FxHashMap::default(),
        }
    }
}

impl Drop for Form {
    fn drop(&mut self) {
        self.clear_secret();
    }
}

impl Form {
    fn alloc_row(&mut self) -> u32 {
        let id = self.next_row;
        self.next_row = self.next_row.wrapping_add(1);
        id
    }

    pub fn next_search_generation(&mut self) -> u32 {
        self.next_search = self.next_search.wrapping_add(1);
        self.suggestions.begin(self.next_search);
        self.next_search
    }

    /// Adds a model from models.dev (or expands it if already listed) and clears the search box.
    pub fn add_catalog_model(&mut self, entry: &CatalogModel) -> (u32, bool) {
        self.model_search = TextEdit::new("");
        self.suggestions.close();
        self.errors.remove(&ErrorKey::Models);
        if let Some(existing) = self.models.iter().find(|r| r.model_id.text.trim().eq_ignore_ascii_case(&entry.id)) {
            let id = existing.id;
            self.expanded_model = Some(id);
            return (id, true);
        }
        let id = self.alloc_row();
        self.models.push(ModelRow::from_catalog(id, entry));
        self.expanded_model = None;
        (id, false)
    }

    /// Adds an editable model card (expanded) seeded with `initial_id`.
    pub fn add_blank_model(&mut self, initial_id: &str) -> u32 {
        let id = self.alloc_row();
        self.models.push(ModelRow::blank(id, initial_id.trim()));
        self.expanded_model = Some(id);
        self.suggestions.close();
        self.errors.remove(&ErrorKey::Models);
        id
    }

    pub fn remove_model(&mut self, id: u32) {
        self.models.retain(|row| row.id != id);
        if self.expanded_model == Some(id) {
            self.expanded_model = None;
        }
        self.errors.remove(&ErrorKey::ModelId(id));
        self.errors.remove(&ErrorKey::ModelContext(id));
        self.errors.remove(&ErrorKey::ModelOutput(id));
    }

    pub fn add_header(&mut self) -> u32 {
        let id = self.alloc_row();
        self.headers.push(HeaderRow { id, name: TextEdit::new(""), value: TextEdit::new("") });
        id
    }

    pub fn remove_header(&mut self, id: u32) {
        self.headers.retain(|row| row.id != id);
        self.errors.remove(&ErrorKey::Header(id));
    }

    pub fn clear_secret(&mut self) {
        self.api_key.text.clear();
    }

    pub fn show_add_query_row(&self) -> bool {
        let q = self.model_search.text.trim();
        !q.is_empty() && !self.suggestions.items().iter().any(|item| item.id.eq_ignore_ascii_case(q))
    }

    pub fn suggestion_row_count(&self) -> usize {
        self.suggestions.items().len() + usize::from(self.show_add_query_row())
    }

    fn collect_endpoint_errors(&self, taken: &FxHashSet<String>, errors: &mut FxHashMap<ErrorKey, FieldError>) -> Vec<(String, String)> {
        if self.name.text.trim().is_empty() {
            errors.insert(ErrorKey::Name, FieldError::Required);
        }
        let id = self.id.text.trim();
        if id.is_empty() {
            errors.insert(ErrorKey::Id, FieldError::Required);
        } else if !is_valid_id(id) {
            errors.insert(ErrorKey::Id, FieldError::IdInvalid);
        } else if taken.contains(id) {
            errors.insert(ErrorKey::Id, FieldError::IdTaken);
        }
        let base_url = self.base_url.text.trim();
        if base_url.is_empty() {
            errors.insert(ErrorKey::BaseUrl, FieldError::Required);
        } else if !is_http_url(base_url) {
            errors.insert(ErrorKey::BaseUrl, FieldError::UrlInvalid);
        }
        let mut headers = Vec::new();
        for row in &self.headers {
            let hname = row.name.text.trim();
            let hvalue = row.value.text.trim();
            if hname.is_empty() && hvalue.is_empty() {
                continue;
            }
            if hname.is_empty() || hvalue.is_empty() {
                errors.insert(ErrorKey::Header(row.id), FieldError::HeaderIncomplete);
                continue;
            }
            headers.push((hname.to_owned(), hvalue.to_owned()));
        }
        headers
    }

    pub fn validate_endpoint(&self, taken: &FxHashSet<String>) -> Result<(), FxHashMap<ErrorKey, FieldError>> {
        let mut errors = FxHashMap::default();
        self.collect_endpoint_errors(taken, &mut errors);
        if errors.is_empty() { Ok(()) } else { Err(errors) }
    }

    pub fn validate(&self, taken: &FxHashSet<String>) -> Result<CustomProviderInput, FxHashMap<ErrorKey, FieldError>> {
        let mut errors = FxHashMap::default();
        let headers = self.collect_endpoint_errors(taken, &mut errors);

        let discovery = match &self.discovery {
            Discovery::Off => None,
            Discovery::On { format, path } => {
                let raw = path.text.trim();
                let parsed_path = if raw.is_empty() {
                    None
                } else if is_valid_path(raw) {
                    Some(raw.to_owned())
                } else {
                    errors.insert(ErrorKey::DiscoveryPath, FieldError::PathInvalid);
                    None
                };
                Some(CustomDiscoveryInput { format: format.as_str(), path: parsed_path })
            }
        };

        let mut models = Vec::with_capacity(self.models.len());
        let mut seen = FxHashSet::default();
        for row in &self.models {
            let mid = row.model_id.text.trim();
            let mut row_ok = true;
            if mid.is_empty() {
                errors.insert(ErrorKey::ModelId(row.id), FieldError::Required);
                row_ok = false;
            } else if !seen.insert(mid) {
                errors.insert(ErrorKey::ModelId(row.id), FieldError::ModelDuplicate);
                row_ok = false;
            }
            let context = match parse_positive_int(&row.context.text) {
                Ok(v) => v,
                Err(()) => {
                    errors.insert(ErrorKey::ModelContext(row.id), FieldError::PositiveInt);
                    row_ok = false;
                    None
                }
            };
            let output = match parse_positive_int(&row.output.text) {
                Ok(v) => v,
                Err(()) => {
                    errors.insert(ErrorKey::ModelOutput(row.id), FieldError::PositiveInt);
                    row_ok = false;
                    None
                }
            };
            if !row_ok {
                continue;
            }
            let mname = row.name.text.trim();
            let emit_caps = row.custom_caps || !row.tools || !row.images || row.reasoning;
            models.push(CustomProviderModel {
                id: mid.to_owned(),
                name: (!mname.is_empty()).then(|| mname.to_owned()),
                context,
                output,
                tools: emit_caps.then_some(row.tools),
                images: emit_caps.then_some(row.images),
                reasoning: emit_caps.then_some(row.reasoning),
            });
        }

        if discovery.is_none() && self.models.is_empty() {
            errors.insert(ErrorKey::Models, FieldError::ModelsRequired);
        }

        if !errors.is_empty() {
            return Err(errors);
        }
        let api_key = self.api_key.text.trim();
        Ok(CustomProviderInput {
            id: self.id.text.trim().to_owned(),
            name: self.name.text.trim().to_owned(),
            package: self.package.as_str(),
            base_url: self.base_url.text.trim().to_owned(),
            api_key: (!api_key.is_empty()).then(|| api_key.to_owned()),
            headers,
            discovery,
            models,
        })
    }

    pub fn has_endpoint_errors(&self) -> bool {
        self.errors.keys().any(|k| matches!(k, ErrorKey::Name | ErrorKey::Id | ErrorKey::BaseUrl | ErrorKey::Header(_)))
    }

    pub fn first_endpoint_error_key(&self) -> Option<String> {
        if self.errors.contains_key(&ErrorKey::Name) { return Some("connect-custom-name".into()); }
        if self.errors.contains_key(&ErrorKey::Id) { return Some("connect-custom-id".into()); }
        if self.errors.contains_key(&ErrorKey::BaseUrl) { return Some("connect-custom-url".into()); }
        for row in &self.headers {
            if self.errors.contains_key(&ErrorKey::Header(row.id)) {
                return Some(if row.name.text.trim().is_empty() {
                    format!("connect-custom-header-name-{}", row.id)
                } else {
                    format!("connect-custom-header-value-{}", row.id)
                });
            }
        }
        None
    }

    /// Expands the first invalid model card (if any) and returns its focusable input key.
    pub fn first_models_error_key(&mut self) -> Option<String> {
        if self.errors.contains_key(&ErrorKey::DiscoveryPath) {
            return Some("connect-custom-discovery-path".into());
        }
        if self.errors.contains_key(&ErrorKey::Models) {
            return Some("connect-custom-model-search".into());
        }
        for row in &self.models {
            if self.errors.contains_key(&ErrorKey::ModelId(row.id)) {
                self.expanded_model = Some(row.id);
                return Some(format!("connect-custom-model-id-{}", row.id));
            }
            if self.errors.contains_key(&ErrorKey::ModelContext(row.id)) {
                self.expanded_model = Some(row.id);
                return Some(format!("connect-custom-model-ctx-{}", row.id));
            }
            if self.errors.contains_key(&ErrorKey::ModelOutput(row.id)) {
                self.expanded_model = Some(row.id);
                return Some(format!("connect-custom-model-out-{}", row.id));
            }
        }
        None
    }
}

/// Formats a token count compactly (`1_000_000` -> `1M`, `200_000` -> `200k`, `131_072` -> `128k`).
pub fn format_tokens(n: u32) -> String {
    if n >= 1_000_000 && n.is_multiple_of(1_000_000) {
        format!("{}M", n / 1_000_000)
    } else if n >= 1_048_576 && n.is_multiple_of(1_048_576) {
        format!("{}M", n / 1_048_576)
    } else if n >= 1_000 && n.is_multiple_of(1_000) {
        format!("{}k", n / 1_000)
    } else if n >= 1_024 && n.is_multiple_of(1_024) {
        format!("{}k", n / 1_024)
    } else {
        n.to_string()
    }
}

fn parse_positive_int(raw: &str) -> Result<Option<u32>, ()> {
    let cleaned: String = raw.chars().filter(|c| !matches!(c, ',' | '_' | ' ')).collect();
    if cleaned.is_empty() {
        return Ok(None);
    }
    cleaned.parse::<u32>().ok().filter(|&n| n > 0).map(Some).ok_or(())
}

/// Derives a plain config/model-reference slug from a display name.
pub fn provider_id(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_start_matches(['-', '_']).trim_end_matches('-').to_owned()
}

fn is_valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    let Some(first) = bytes.next() else { return false };
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn is_valid_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else { return false };
    !rest.starts_with(['/', '\\']) && !path.chars().any(|c| c == '\\' || c.is_whitespace())
}

fn is_http_url(url: &str) -> bool {
    if url.chars().any(char::is_whitespace) {
        return false;
    }
    let Some(rest) = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.starts_with([':', '@']) || authority.ends_with('@') {
        return false;
    }
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if let Some(bracketed) = host_port.strip_prefix('[') {
        let Some((inside, after)) = bracketed.split_once(']') else { return false };
        !inside.is_empty() && (after.is_empty() || after.strip_prefix(':').is_some_and(|p| p.parse::<u16>().is_ok()))
    } else if let Some((host, port)) = host_port.rsplit_once(':') {
        !host.is_empty() && port.parse::<u16>().is_ok()
    } else {
        !host_port.is_empty()
    }
}

/// Active busy phase shown beside the submit button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Saving,
    Loading,
}

/// Explicit submit lifecycle for the custom provider form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Submit {
    Editing { attempt: u32, error: Option<Box<str>> },
    Saving { attempt: u32, provider_id: Box<str> },
    /// Saved; waiting for the server to load the provider's models.
    Loading { attempt: u32, provider_id: Box<str> },
    Done { attempt: u32 },
    Disposed { attempt: u32 },
}

impl Default for Submit {
    fn default() -> Self {
        Self::Editing { attempt: 0, error: None }
    }
}

impl Submit {
    pub fn attempt(&self) -> u32 {
        match *self {
            Self::Editing { attempt, .. }
            | Self::Saving { attempt, .. }
            | Self::Loading { attempt, .. }
            | Self::Done { attempt }
            | Self::Disposed { attempt } => attempt,
        }
    }

    pub fn busy(&self) -> bool {
        !matches!(self, Self::Editing { .. })
    }

    pub fn phase(&self) -> Option<Phase> {
        match self {
            Self::Editing { .. } => None,
            Self::Loading { .. } => Some(Phase::Loading),
            Self::Saving { .. } | Self::Done { .. } | Self::Disposed { .. } => Some(Phase::Saving),
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Editing { error, .. } => error.as_deref(),
            _ => None,
        }
    }

    pub fn loading_provider(&self) -> Option<(u32, &str)> {
        match self {
            Self::Loading { attempt, provider_id } => Some((*attempt, provider_id.as_ref())),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Submitted(Box<CustomProviderInput>),
    SaveSucceeded { attempt: u32 },
    SaveFailed { attempt: u32, error: Box<str> },
    ModelsLoaded { attempt: u32 },
    TimedOut { attempt: u32 },
    Disposed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Save { attempt: u32, input: Box<CustomProviderInput> },
    StartTimer { attempt: u32 },
    Sync,
    Created { provider_id: String, has_models: bool },
}

pub fn transition(state: &Submit, event: Event) -> (Submit, Vec<Effect>) {
    // A save that finished after the dialog moved on still wrote to the server; refresh catalogs.
    if let Event::SaveSucceeded { attempt } = event
        && !matches!(state, Submit::Saving { attempt: cur, .. } if *cur == attempt)
    {
        return (state.clone(), vec![Effect::Sync]);
    }
    if matches!(state, Submit::Disposed { .. }) {
        return (state.clone(), Vec::new());
    }
    if matches!(event, Event::Disposed) {
        return (Submit::Disposed { attempt: state.attempt() }, Vec::new());
    }
    match (state, event) {
        (Submit::Editing { attempt, .. }, Event::Submitted(input)) => {
            let next = attempt.wrapping_add(1);
            let provider_id = input.id.clone().into_boxed_str();
            (Submit::Saving { attempt: next, provider_id }, vec![Effect::Save { attempt: next, input }])
        }
        (Submit::Saving { attempt, .. }, Event::SaveFailed { attempt: ev, error }) if *attempt == ev => {
            (Submit::Editing { attempt: *attempt, error: Some(error) }, Vec::new())
        }
        (Submit::Saving { attempt, provider_id }, Event::SaveSucceeded { attempt: ev }) if *attempt == ev => (
            Submit::Loading { attempt: *attempt, provider_id: provider_id.clone() },
            vec![Effect::Sync, Effect::StartTimer { attempt: *attempt }],
        ),
        (Submit::Loading { attempt, provider_id }, Event::ModelsLoaded { attempt: ev }) if *attempt == ev => (
            Submit::Done { attempt: *attempt },
            vec![Effect::Created { provider_id: provider_id.to_string(), has_models: true }],
        ),
        (Submit::Loading { attempt, provider_id }, Event::TimedOut { attempt: ev }) if *attempt == ev => (
            Submit::Done { attempt: *attempt },
            vec![Effect::Created { provider_id: provider_id.to_string(), has_models: false }],
        ),
        _ => (state.clone(), Vec::new()),
    }
}