//! Streaming reads of `GET /api/config` and `GET /api/agent` for Settings › Orchestrator, without
//! a `serde_json::Value` DOM (agents carry their prompts and permissions).

use opencode_kit::json::__serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use opencode_kit::json::lenient::{
    DataList, KeyStr, SeqItem, StrictIgnored, StrictLenientBool, StrictLenientStr, StrictLenientString, lenient_arms,
    strict_drain_map, strict_drain_seq, strict_map,
};

use super::{AGENT, Agent, INHERIT, Snapshot, Worker};
use crate::pages::roles::WireModelValue;

/// An `experimental` object's `subagent_model`: `None` when absent, `Some("")` for `null`.
#[derive(Default)]
struct WireExperimental(Option<String>);

strict_map!('de, WireExperimental, WireExperimental::default(), |map| {
    let mut out = WireExperimental::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "subagent_model" {
            out.0 = Some(map.next_value::<WireModelValue>()?.0);
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(out)
});

struct WireAgent(Option<Agent>);

impl SeqItem for WireAgent {
    type Out = Agent;
    fn into_out(self) -> Option<Agent> {
        self.0
    }
}

strict_map!('de, WireAgent, WireAgent(None), |map| {
    let (mut id, mut model, mut worker, mut shown) = (None, String::new(), None, true);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => id = map.next_value::<StrictLenientString>()?.0,
            "hidden" => shown &= map.next_value::<StrictLenientBool>()?.0 != Some(true),
            "mode" => shown &= map.next_value::<StrictLenientStr<'de>>()?.0.as_deref() != Some("subagent"),
            "model" => model = map.next_value::<WireModelValue>()?.0,
            "experimental" => worker = map.next_value::<WireExperimental>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    // As the composer's agent list (`parse_stream.rs`) skips hidden agents and subagents.
    if !shown || id.as_deref() != Some(AGENT) {
        return Ok(WireAgent(None));
    }
    Ok(WireAgent(Some(Agent { model: non_empty(model), worker: worker.and_then(non_empty) })))
});

/// The `orchestrator` agent `/api/agent` lists (`{ location, data }`, or a bare array), if any.
pub fn parse_agent_bytes(bytes: &[u8]) -> Result<Option<Agent>, String> {
    opencode_kit::json::from_slice::<DataList<WireAgent>>(bytes).map(|r| r.0.into_iter().next()).map_err(|e| e.to_string())
}

/// A config document's `agents.orchestrator`, when it is an object.
#[derive(Default)]
struct WireOwn {
    present: bool,
    worker: Option<String>,
}

strict_map!('de, WireOwn, WireOwn::default(), |map| {
    let mut out = WireOwn { present: true, worker: None };
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "experimental" {
            out.worker = map.next_value::<WireExperimental>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(out)
});

struct WireAgents(WireOwn);

strict_map!('de, WireAgents, WireAgents(WireOwn::default()), |map| {
    let mut own = WireOwn::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == AGENT {
            own = map.next_value::<WireOwn>()?;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(WireAgents(own))
});

/// `experimental.orchestrator`.
struct WireFlags(Option<bool>);

strict_map!('de, WireFlags, WireFlags(None), |map| {
    let mut on = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == AGENT {
            on = map.next_value::<StrictLenientBool>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(WireFlags(on))
});

#[derive(Default)]
struct WireInfo {
    explicit: Option<bool>,
    own: WireOwn,
}

strict_map!('de, WireInfo, WireInfo::default(), |map| {
    let mut out = WireInfo::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "experimental" => out.explicit = map.next_value::<WireFlags>()?.0,
            "agents" => out.own = map.next_value::<WireAgents>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

enum WireEntry {
    Directory,
    Document(WireInfo),
    Other,
}

strict_map!('de, WireEntry, WireEntry::Other, |map| {
    let (mut ty, mut info) = (None, WireInfo::default());
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => ty = map.next_value::<StrictLenientStr<'de>>()?.0,
            "info" => info = map.next_value::<WireInfo>()?,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(match ty.as_deref() {
        Some("directory") => WireEntry::Directory,
        Some("document") => WireEntry::Document(info),
        _ => WireEntry::Other,
    })
});

struct WireConfig(Option<Snapshot>);

impl<'de> Deserialize<'de> for WireConfig {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireConfig, WireConfig(None));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<WireConfig, A::Error> {
                strict_drain_map(map)?;
                Ok(WireConfig(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<WireConfig, A::Error> {
                let mut snap = Snapshot::default();
                while let Some(entry) = seq.next_element::<WireEntry>()? {
                    match entry {
                        WireEntry::Directory => {
                            strict_drain_seq(seq)?;
                            break;
                        }
                        WireEntry::Document(info) => apply_document(&mut snap, info),
                        WireEntry::Other => {}
                    }
                }
                Ok(WireConfig(Some(snap)))
            }
        }
        d.deserialize_any(V)
    }
}

/// Later global documents win, as Core merges them; `null` unsets the worker.
fn apply_document(snap: &mut Snapshot, info: WireInfo) {
    if let Some(on) = info.explicit {
        snap.explicit = Some(on);
    }
    snap.configured |= info.own.present;
    match info.own.worker.as_deref() {
        None => {}
        Some("") => snap.worker = Worker::Automatic,
        Some(INHERIT) => snap.worker = Worker::Inherit,
        Some(v) => snap.worker = Worker::Model(v.to_owned()),
    }
}

/// The global config documents of `GET /api/config`, up to the first directory (as Roles reads
/// them); `None` when the answer isn't a list.
pub fn parse_config_bytes(bytes: &[u8]) -> Result<Option<Snapshot>, String> {
    opencode_kit::json::from_slice::<WireConfig>(bytes).map(|r| r.0).map_err(|e| e.to_string())
}

fn non_empty(v: String) -> Option<String> {
    (!v.is_empty()).then_some(v)
}
