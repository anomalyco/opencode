//! Experimental automation endpoints (`packages/app/src/automations/source.ts`,
//! `packages/app/e2e/utils/mock-api.ts`):
//! `GET /api/experimental/automation`, `POST /api/experimental/automation/:id/{pause,resume,run}`,
//! `PATCH` and `DELETE /api/experimental/automation/:id`, and `GET /api/command?location[directory]=…`.

use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

use super::{Server, encode_component};
use crate::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientStr, lenient_arms, strict_drain_map, strict_drain_seq,
};
use crate::model::{self, AutomationInfo, AutomationUpdate};
use crate::wire_error::{WireError, WireKind};

/// Outcome of calling an experimental automation route that older servers may not implement.
#[derive(Clone, Debug, PartialEq)]
pub enum AutomationEndpoint<T> {
    Supported(T),
    Unsupported,
}

/// Whether `err` indicates the server does not expose `/api/experimental/automation*`.
pub fn is_automation_endpoint_unsupported(err: &WireError) -> bool {
    matches!(err.kind, WireKind::Status { status: 404 | 405 | 501, .. })
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn automation_path(id: &str, suffix: &str) -> String {
    format!("/api/experimental/automation/{}{suffix}", encode_component(id))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn prepare_automation_update(id: &str, update: &AutomationUpdate) -> (String, Value) {
    (automation_path(id, ""), update.to_json())
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn command_list_path(directory: &str) -> String {
    format!(
        "/api/command{}",
        crate::integration::location_query((!directory.is_empty()).then_some(directory))
    )
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_list_automations(
    res: Result<Vec<AutomationInfo>, WireError>,
) -> Result<AutomationEndpoint<Vec<AutomationInfo>>, WireError> {
    match res {
        Ok(items) => Ok(AutomationEndpoint::Supported(items)),
        Err(e) if is_automation_endpoint_unsupported(&e) => Ok(AutomationEndpoint::Unsupported),
        Err(e) => Err(e),
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_automation(res: Result<Value, WireError>) -> Result<Option<AutomationInfo>, WireError> {
    res.map(|v| model::parse_automation(&v))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_unit(res: Result<Value, WireError>) -> Result<(), WireError> {
    res.map(|_| ())
}

impl Server {
    async fn post_automation(&self, id: &str, suffix: &str) -> Result<Option<AutomationInfo>, WireError> {
        let path = automation_path(id, suffix);
        let res = self.write("POST", &path, None).await;
        drop(path);
        finish_automation(res)
    }

    /// `GET /api/experimental/automation` (`experimental.automation.list`).
    pub async fn list_automations(&self) -> Result<AutomationEndpoint<Vec<AutomationInfo>>, WireError> {
        finish_list_automations(
            self.get_json_with("/api/experimental/automation", AutomationInfo::parse_list_bytes).await,
        )
    }

    /// `POST /api/experimental/automation/:id/pause` (`experimental.automation.pause`).
    pub async fn pause_automation(&self, id: &str) -> Result<Option<AutomationInfo>, WireError> {
        self.post_automation(id, "/pause").await
    }

    /// `POST /api/experimental/automation/:id/resume` (`experimental.automation.resume`).
    pub async fn resume_automation(&self, id: &str) -> Result<Option<AutomationInfo>, WireError> {
        self.post_automation(id, "/resume").await
    }

    /// `POST /api/experimental/automation/:id/run` (`experimental.automation.run`): runs an active
    /// automation once now without moving its schedule.
    pub async fn run_automation(&self, id: &str) -> Result<Option<AutomationInfo>, WireError> {
        self.post_automation(id, "/run").await
    }

    /// `PATCH /api/experimental/automation/:id` (`experimental.automation.update`): changes an
    /// automation in place, keeping its id, session and run count.
    pub async fn update_automation(&self, id: &str, update: &AutomationUpdate) -> Result<Option<AutomationInfo>, WireError> {
        let (path, body) = prepare_automation_update(id, update);
        let res = self.write("PATCH", &path, Some(body)).await;
        drop(path);
        finish_automation(res)
    }

    /// `DELETE /api/experimental/automation/:id` (`experimental.automation.delete`, 204).
    pub async fn delete_automation(&self, id: &str) -> Result<(), WireError> {
        let path = automation_path(id, "");
        let res = self.write("DELETE", &path, None).await;
        drop(path);
        finish_unit(res)
    }

    /// Whether `GET /api/command` (scoped to `directory` when non-empty) lists a command named
    /// `name` (used by Automations to check whether `/automation` is enabled without booting cold
    /// project locations when `directory` is empty).
    pub async fn has_slash_command(&self, directory: &str, name: &str) -> Result<bool, WireError> {
        let path = command_list_path(directory);
        let res = self.get_json_with(&path, |bytes| parse_has_command_bytes(bytes, name)).await;
        drop(path);
        res
    }
}

struct CommandNameMatch<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for CommandNameMatch<'_> {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        struct V<'a>(&'a str);
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!(bool, false);
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<bool, A::Error> {
                strict_drain_seq(seq)?;
                Ok(false)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
                let mut matched = false;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "name" {
                        matched =
                            map.next_value::<StrictLenientStr<'de>>()?.0.as_deref() == Some(self.0);
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(matched)
            }
        }
        d.deserialize_any(V(self.0))
    }
}

struct CommandSeqMatch<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for CommandSeqMatch<'_> {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        struct V<'a>(&'a str);
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!(bool, false);
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<bool, A::Error> {
                strict_drain_map(map)?;
                Ok(false)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
                let mut found = false;
                while let Some(hit) = seq.next_element_seed(CommandNameMatch(self.0))? {
                    if hit {
                        found = true;
                        strict_drain_seq(seq)?;
                        break;
                    }
                }
                Ok(found)
            }
        }
        d.deserialize_any(V(self.0))
    }
}

struct CommandListMatch<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for CommandListMatch<'_> {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        struct V<'a>(&'a str);
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!(bool, false);
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
                let mut found = false;
                while let Some(hit) = seq.next_element_seed(CommandNameMatch(self.0))? {
                    if hit {
                        found = true;
                        strict_drain_seq(seq)?;
                        break;
                    }
                }
                Ok(found)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
                let mut found = false;
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        found = map.next_value_seed(CommandSeqMatch(self.0))?;
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(found)
            }
        }
        d.deserialize_any(V(self.0))
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn parse_has_command_bytes(bytes: &[u8], name: &str) -> Result<bool, String> {
    crate::json::parse_utf8_with(bytes, |s| {
        let mut de = serde_json::Deserializer::from_str(s);
        let found = CommandListMatch(name).deserialize(&mut de)?;
        de.end()?;
        Ok(found)
    })
    .map_err(|e| e.to_string())
}
