//! Single-pass streaming lenient JSON byte decoders for `/api/session/:id/permission` and
//! `/api/session/:id/form`.
//!
//! Uses [`crate::json::lenient::StrictIgnored`] and `StrictLenient*` so unread fields drain
//! without building a `serde_json::Value` DOM while preserving strict RFC 8259 syntax,
//! duplicate-key last-wins semantics, and lone-surrogate sanitization identically to
//! [`crate::json::from_slice`].

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

use super::{Field, FieldKind, FieldOption, Pending, PermissionAutomation, PermissionDisplay};
use crate::json::lenient::{
    DataList, KeyStr, SeqItem, StrictIgnored, StrictLenientBool, StrictLenientString,
    StrictLenientU64, StrictSeq, StrictStringItem, lenient_arms, strict_drain_map,
    strict_drain_seq, strict_map,
};
use crate::model::{EnvSecretScope, SecretRequestMeta};

struct NonEmptySeq(bool);

impl<'de> Deserialize<'de> for NonEmptySeq {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(NonEmptySeq, NonEmptySeq(false));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<NonEmptySeq, A::Error> {
                strict_drain_map(map)?;
                Ok(NonEmptySeq(false))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<NonEmptySeq, A::Error> {
                let non_empty = seq.next_element::<StrictIgnored>()?.is_some();
                if non_empty {
                    strict_drain_seq(seq)?;
                }
                Ok(NonEmptySeq(non_empty))
            }
        }
        d.deserialize_any(V)
    }
}

// ---------------------------------------------------------------------------------------------
// `/api/session/:id/permission`

struct InputVal(String);

impl<'de> Deserialize<'de> for InputVal {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = InputVal;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("permission input value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(InputVal("null".to_owned()))
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(InputVal("null".to_owned()))
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(InputVal(if v { "true" } else { "false" }.to_owned()))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(InputVal(v.to_string()))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(InputVal(v.to_string()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(InputVal(serde_json::Value::from(v).to_string()))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(InputVal(v.to_owned()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(InputVal(v))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(v) = seq.next_element::<serde_json::Value>()? {
                    items.push(v);
                }
                Ok(InputVal(serde_json::Value::Array(items).to_string()))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut obj = serde_json::Map::new();
                while let Some((k, v)) = map.next_entry::<String, serde_json::Value>()? {
                    obj.insert(k, v);
                }
                Ok(InputVal(serde_json::Value::Object(obj).to_string()))
            }
        }
        d.deserialize_any(V)
    }
}

struct InputLines(Vec<(String, String)>);

strict_map!('de, InputLines, InputLines(Vec::new()), |map| {
    let mut entries: Vec<(String, String)> = Vec::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        let val = map.next_value::<InputVal>()?.0;
        if let Some(slot) = entries.iter_mut().find(|(existing, _)| existing.as_str() == &*k) {
            slot.1 = val;
        } else {
            entries.push((k.0.into_owned(), val));
        }
    }
    Ok(InputLines(entries))
});

strict_map!('de, PermissionDisplay, PermissionDisplay::default(), |map| {
    let mut out = PermissionDisplay::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "source" => out.source = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "title" => out.title = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "destination" => out.destination = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "labels" => out.labels = map.next_value::<InputLines>()?.0,
            _ => { map.next_value::<StrictIgnored>()?; }
        }
    }
    Ok(out)
});

#[derive(Default)]
struct PermissionMeta {
    automation: Option<String>,
    unattended: bool,
    trigger: Option<crate::model::AutomationTrigger>,
    code: String,
    command: String,
    prompt: String,
    input: Vec<(String, String)>,
    display: PermissionDisplay,
    title: String,
    visibility: String,
    required: bool,
}

strict_map!('de, PermissionMeta, PermissionMeta::default(), |map| {
    let mut out = PermissionMeta::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "automation" => out.automation = map.next_value::<StrictLenientString>()?.0,
            "unattended" => out.unattended = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            "trigger" => out.trigger = crate::model::automation::parse_trigger(&map.next_value::<serde_json::Value>()?),
            "code" => out.code = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "command" => out.command = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "prompt" => out.prompt = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "display" => out.display = map.next_value::<PermissionDisplay>()?,
            "title" => out.title = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "visibility" => out.visibility = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "input" => out.input = map.next_value::<InputLines>()?.0,
            "required" => out.required = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

struct WirePermission(Option<Pending>);

impl SeqItem for WirePermission {
    type Out = Pending;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WirePermission, WirePermission(None), |map| {
    let mut id = String::new();
    let mut session = String::new();
    let mut action = String::new();
    let mut legacy_permission = None;
    let mut resources = Vec::new();
    let mut message = String::new();
    let mut meta = PermissionMeta::default();
    let mut can_save = false;

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => id = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "sessionID" => session = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "action" => action = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "permission" => legacy_permission = map.next_value::<StrictLenientString>()?.0,
            "resources" => resources = map.next_value::<StrictSeq<StrictStringItem>>()?.0,
            "message" => message = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "metadata" => meta = map.next_value::<PermissionMeta>()?,
            "save" => can_save = map.next_value::<NonEmptySeq>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }

    if action.trim().is_empty()
        && let Some(permission) = legacy_permission
    {
        action = permission;
    }

    if id.is_empty() {
        return Ok(WirePermission(None));
    }
    if action == "artifact_publish" {
        meta.display.title = meta.title;
        meta.display.visibility = meta.visibility;
    }
    Ok(WirePermission(Some(Pending::Permission {
        id,
        session,
        action,
        resources,
        message,
        input: meta.input,
        display: (!meta.display.source.is_empty() && !meta.display.title.is_empty()).then(|| meta.display.into()),
        can_save,
        automation: meta.automation.filter(|_| meta.unattended).map(|name| {
            PermissionAutomation {
                name,
                trigger: meta.trigger,
                code: meta.code,
                command: meta.command,
                prompt: meta.prompt,
            }
            .into()
        }),
        required: meta.required,
    })))
});

/// Use the same fields for live permission.asked events and restored pending requests.
pub fn parse_permission(v: &serde_json::Value) -> Option<Pending> {
    WirePermission::deserialize(v).ok()?.0
}

pub(super) fn parse_permissions_bytes(bytes: &[u8]) -> Result<Vec<Pending>, String> {
    crate::json::from_slice::<DataList<WirePermission>>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// `/api/session/:id/form`

struct LocationDir(Option<String>);

strict_map!('de, LocationDir, LocationDir(None), |map| {
    let mut dir = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "directory" {
            dir = map.next_value::<StrictLenientString>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(LocationDir(dir))
});

struct FormStateStatus(Option<String>);

strict_map!('de, FormStateStatus, FormStateStatus(None), |map| {
    let mut status = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "status" {
            status = map.next_value::<StrictLenientString>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(FormStateStatus(status))
});

struct ToolId(Option<String>);

strict_map!('de, ToolId, ToolId(None), |map| {
    let mut id = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "id" {
            id = map.next_value::<StrictLenientString>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(ToolId(id))
});

#[derive(Default)]
struct FormMeta {
    kind: Option<String>,
    name: Option<String>,
    reason: Option<String>,
    project_id: Option<String>,
    default_scope: Option<String>,
    call_id: Option<String>,
}

impl FormMeta {
    fn into_secret_and_kind(self) -> (Option<SecretRequestMeta>, Option<String>) {
        let secret = if self.kind.as_deref() == Some("env-secret") {
            self.name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|name| {
                    let reason = self
                        .reason
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let project_id = self
                        .project_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let default_scope = match self.default_scope.as_deref() {
                        Some("global") => EnvSecretScope::Global,
                        Some("project") => EnvSecretScope::Project,
                        _ if project_id.is_some() => EnvSecretScope::Project,
                        _ => EnvSecretScope::Global,
                    };
                    let call_id = self
                        .call_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    SecretRequestMeta {
                        name: name.to_owned(),
                        reason,
                        project_id,
                        default_scope,
                        call_id,
                    }
                })
        } else {
            None
        };
        let kind = self.kind.filter(|k| !k.is_empty());
        (secret, kind)
    }
}

strict_map!('de, FormMeta, FormMeta::default(), |map| {
    let mut out = FormMeta::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "kind" => out.kind = map.next_value::<StrictLenientString>()?.0,
            "name" => out.name = map.next_value::<StrictLenientString>()?.0,
            "reason" => out.reason = map.next_value::<StrictLenientString>()?.0,
            "projectID" => out.project_id = map.next_value::<StrictLenientString>()?.0,
            "defaultScope" => out.default_scope = map.next_value::<StrictLenientString>()?.0,
            "tool" => out.call_id = map.next_value::<ToolId>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

struct WireFieldOption(FieldOption);

impl SeqItem for WireFieldOption {
    type Out = FieldOption;
    fn into_out(self) -> Option<Self::Out> {
        Some(self.0)
    }
}

fn empty_option() -> FieldOption {
    FieldOption {
        value: String::new(),
        label: String::new(),
        description: String::new(),
    }
}

strict_map!('de, WireFieldOption, WireFieldOption(empty_option()), |map| {
    let mut opt = empty_option();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "value" => opt.value = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "label" => opt.label = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "description" => {
                opt.description = map.next_value::<StrictLenientString>()?.0.unwrap_or_default();
            }
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(WireFieldOption(opt))
});

struct WireField(Option<Field>);

impl SeqItem for WireField {
    type Out = Field;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

fn empty_field() -> Field {
    Field {
        key: String::new(),
        title: String::new(),
        description: String::new(),
        kind: FieldKind::Text,
        options: Vec::new(),
        custom: false,
        required: false,
        min_items: None,
        max_items: None,
    }
}

strict_map!('de, WireField, WireField(Some(empty_field())), |map| {
    let mut hidden = false;
    let mut ty: Option<String> = None;
    let mut key = String::new();
    let mut title = String::new();
    let mut description = String::new();
    let mut options = Vec::new();
    let mut custom = false;
    let mut required = false;
    let mut min_items = None;
    let mut max_items = None;

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "hidden" => hidden = map.next_value::<StrictLenientBool>()?.0 == Some(true),
            "type" => ty = map.next_value::<StrictLenientString>()?.0,
            "key" => key = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "title" => title = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "description" => {
                description = map.next_value::<StrictLenientString>()?.0.unwrap_or_default();
            }
            "options" => options = map.next_value::<StrictSeq<WireFieldOption>>()?.0,
            "custom" => custom = map.next_value::<StrictLenientBool>()?.0.unwrap_or(false),
            "required" => required = map.next_value::<StrictLenientBool>()?.0.unwrap_or(false),
            "minItems" => {
                min_items = map.next_value::<StrictLenientU64>()?.0.and_then(|n| usize::try_from(n).ok());
            }
            "maxItems" => {
                max_items = map.next_value::<StrictLenientU64>()?.0.and_then(|n| usize::try_from(n).ok());
            }
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }

    if hidden || ty.as_deref() == Some("external") {
        return Ok(WireField(None));
    }
    let is_multi = ty.as_deref() == Some("multiselect");
    let kind = match ty.as_deref().unwrap_or("") {
        "boolean" => FieldKind::Boolean,
        "number" | "integer" => FieldKind::Number,
        "multiselect" => FieldKind::Multi,
        _ => FieldKind::Text,
    };
    Ok(WireField(Some(Field {
        key,
        title,
        description,
        kind,
        options,
        custom,
        required,
        min_items: if is_multi { min_items } else { None },
        max_items: if is_multi { max_items } else { None },
    })))
});

#[derive(Default)]
struct FormBody {
    id: String,
    session: String,
    location_dir: Option<String>,
    directory: Option<String>,
    title: String,
    state_status: Option<String>,
    fields: Vec<Field>,
    meta: FormMeta,
}

impl FormBody {
    fn into_pending(self, event_dir: Option<String>) -> Option<Pending> {
        if self.id.is_empty()
            || self
                .state_status
                .as_deref()
                .is_some_and(|st| st != "pending")
        {
            return None;
        }
        let directory = event_dir.or_else(|| {
            self.location_dir
                .or(self.directory)
                .filter(|d| !d.is_empty())
        });
        let (secret, kind) = self.meta.into_secret_and_kind();
        Some(Pending::Form {
            id: self.id,
            session: self.session,
            directory,
            title: self.title,
            fields: self.fields,
            secret,
            kind,
        })
    }
}

struct OptFormBody(Option<FormBody>);

strict_map!('de, OptFormBody, OptFormBody(None), |map| {
    let mut body = FormBody::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => body.id = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "sessionID" => {
                body.session = map.next_value::<StrictLenientString>()?.0.unwrap_or_default();
            }
            "location" => body.location_dir = map.next_value::<LocationDir>()?.0,
            "directory" => body.directory = map.next_value::<StrictLenientString>()?.0,
            "title" => body.title = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "state" => body.state_status = map.next_value::<FormStateStatus>()?.0,
            "fields" => body.fields = map.next_value::<StrictSeq<WireField>>()?.0,
            "metadata" => body.meta = map.next_value::<FormMeta>()?,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(OptFormBody(Some(body)))
});

struct WireForm(Option<Pending>);

impl SeqItem for WireForm {
    type Out = Pending;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WireForm, WireForm(None), |map| {
    let mut event_loc_dir: Option<String> = None;
    let mut outer_loc_dir: Option<String> = None;
    let mut inner_form: Option<FormBody> = None;
    let mut flat = FormBody::default();

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "eventLocation" => event_loc_dir = map.next_value::<LocationDir>()?.0,
            "location" => outer_loc_dir = map.next_value::<LocationDir>()?.0,
            "form" => inner_form = map.next_value::<OptFormBody>()?.0,
            "id" => flat.id = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "sessionID" => {
                flat.session = map.next_value::<StrictLenientString>()?.0.unwrap_or_default();
            }
            "directory" => flat.directory = map.next_value::<StrictLenientString>()?.0,
            "title" => flat.title = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "state" => flat.state_status = map.next_value::<FormStateStatus>()?.0,
            "fields" => flat.fields = map.next_value::<StrictSeq<WireField>>()?.0,
            "metadata" => flat.meta = map.next_value::<FormMeta>()?,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }

    let event_dir = event_loc_dir
        .or_else(|| outer_loc_dir.clone())
        .filter(|d| !d.is_empty());
    let body = match inner_form {
        Some(form) => form,
        None => {
            flat.location_dir = outer_loc_dir;
            flat
        }
    };
    Ok(WireForm(body.into_pending(event_dir)))
});

pub(super) fn parse_forms_bytes(bytes: &[u8]) -> Result<Vec<Pending>, String> {
    crate::json::from_slice::<DataList<WireForm>>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}
