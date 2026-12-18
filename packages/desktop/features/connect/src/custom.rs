//! Custom provider form validation and submit state machine (matching `providers/connect/custom-machine.ts`).
//! The form collects an OpenAI- or Anthropic-compatible endpoint, validates fields inline against
//! the server's rules and existing provider/integration IDs, saves via
//! `POST /api/experimental/provider/custom`, and waits for the reloaded provider's models before
//! advancing to the Models step (or closing with a connected toast after [`MODELS_TIMEOUT_MS`]).

use opencode_kit::integration::{CustomProviderInput, CustomProviderModel};
use rune::TextEdit;
use rustc_hash::{FxHashMap, FxHashSet};

/// Synthetic picker row identifier for opening the custom provider form.
pub const ROW_ID: &str = "__custom__";

/// Boxed payload for `ConnectRequest::CreateCustomProvider`.
#[derive(Clone, Debug)]
pub struct CreateRequest {
    pub session: u32,
    pub attempt: u32,
    pub dir: Option<String>,
    pub input: CustomProviderInput,
}

/// How long to wait for the server's reloaded models after saving before closing the dialog.
pub const MODELS_TIMEOUT_MS: u64 = 10_000;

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
    Models,
    Model(u32),
    Header(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldError {
    Required,
    IdInvalid,
    IdTaken,
    UrlInvalid,
    ModelsRequired,
    ModelDuplicate,
    HeaderIncomplete,
}

impl FieldError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Required => opencode_i18n::t!("rune.connect.custom.error.required"),
            Self::IdInvalid => opencode_i18n::t!("rune.connect.custom.error.idInvalid"),
            Self::IdTaken => opencode_i18n::t!("rune.connect.custom.error.idTaken"),
            Self::UrlInvalid => opencode_i18n::t!("rune.connect.custom.error.urlInvalid"),
            Self::ModelsRequired => opencode_i18n::t!("rune.connect.custom.error.modelsRequired"),
            Self::ModelDuplicate => opencode_i18n::t!("rune.connect.custom.error.modelDuplicate"),
            Self::HeaderIncomplete => opencode_i18n::t!("rune.connect.custom.error.headerIncomplete"),
        }
    }
}

pub struct ModelRow {
    pub id: u32,
    pub model_id: TextEdit,
    pub name: TextEdit,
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
    pub models: Vec<ModelRow>,
    pub headers: Vec<HeaderRow>,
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
            models: vec![ModelRow { id: 0, model_id: TextEdit::new(""), name: TextEdit::new("") }],
            headers: Vec::new(),
            next_row: 1,
            errors: FxHashMap::default(),
        }
    }
}

impl Form {
    pub fn add_model(&mut self) -> u32 {
        let id = self.next_row;
        self.next_row = self.next_row.wrapping_add(1);
        self.models.push(ModelRow { id, model_id: TextEdit::new(""), name: TextEdit::new("") });
        self.errors.remove(&ErrorKey::Models);
        id
    }

    pub fn remove_model(&mut self, id: u32) {
        if self.models.len() <= 1 {
            return;
        }
        self.models.retain(|row| row.id != id);
        self.errors.remove(&ErrorKey::Model(id));
    }

    pub fn add_header(&mut self) -> u32 {
        let id = self.next_row;
        self.next_row = self.next_row.wrapping_add(1);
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
}

impl Drop for Form {
    fn drop(&mut self) {
        self.clear_secret();
    }
}

impl Form {

    pub fn validate(&self, taken: &FxHashSet<String>) -> Result<CustomProviderInput, FxHashMap<ErrorKey, FieldError>> {
        let name = self.name.text.trim();
        let id = self.id.text.trim();
        let base_url = self.base_url.text.trim();
        let mut errors = FxHashMap::default();
        if name.is_empty() {
            errors.insert(ErrorKey::Name, FieldError::Required);
        }
        if id.is_empty() {
            errors.insert(ErrorKey::Id, FieldError::Required);
        } else if !is_valid_id(id) {
            errors.insert(ErrorKey::Id, FieldError::IdInvalid);
        } else if taken.contains(id) {
            errors.insert(ErrorKey::Id, FieldError::IdTaken);
        }
        if base_url.is_empty() {
            errors.insert(ErrorKey::BaseUrl, FieldError::Required);
        } else if !is_http_url(base_url) {
            errors.insert(ErrorKey::BaseUrl, FieldError::UrlInvalid);
        }

        let mut models = Vec::new();
        let mut seen = FxHashSet::default();
        for row in &self.models {
            let mid = row.model_id.text.trim();
            let mname = row.name.text.trim();
            if mid.is_empty() && mname.is_empty() {
                continue;
            }
            if mid.is_empty() {
                errors.insert(ErrorKey::Model(row.id), FieldError::Required);
                continue;
            }
            if !seen.insert(mid) {
                errors.insert(ErrorKey::Model(row.id), FieldError::ModelDuplicate);
                continue;
            }
            models.push(CustomProviderModel {
                id: mid.to_owned(),
                name: (!mname.is_empty()).then(|| mname.to_owned()),
            });
        }
        let any_model_row = self.models.iter().any(|r| !r.model_id.text.trim().is_empty() || !r.name.text.trim().is_empty());
        if !any_model_row {
            errors.insert(ErrorKey::Models, FieldError::ModelsRequired);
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

        if !errors.is_empty() {
            return Err(errors);
        }
        let api_key = self.api_key.text.trim();
        Ok(CustomProviderInput {
            id: id.to_owned(),
            name: name.to_owned(),
            package: self.package.as_str(),
            base_url: base_url.to_owned(),
            api_key: (!api_key.is_empty()).then(|| api_key.to_owned()),
            headers,
            models,
        })
    }

    /// Element key of the first invalid field in visual order, so submit can move focus to it.
    pub fn first_error_key(&self) -> Option<String> {
        if self.errors.contains_key(&ErrorKey::Name) {
            return Some("connect-custom-name".into());
        }
        if self.errors.contains_key(&ErrorKey::Id) {
            return Some("connect-custom-id".into());
        }
        if self.errors.contains_key(&ErrorKey::BaseUrl) {
            return Some("connect-custom-url".into());
        }
        if self.errors.contains_key(&ErrorKey::Models)
            && let Some(first) = self.models.first()
        {
            return Some(format!("connect-custom-model-id-{}", first.id));
        }
        for row in &self.models {
            if self.errors.contains_key(&ErrorKey::Model(row.id)) {
                return Some(format!("connect-custom-model-id-{}", row.id));
            }
        }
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