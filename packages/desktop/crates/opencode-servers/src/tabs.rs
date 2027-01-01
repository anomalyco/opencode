//! A window's tabs from every server, in the shape Desktop keeps them in its window file
//! (`shell/tabs/schema.ts`, `tabs.tsx:104-112`, `desktop/src/renderer/window/route-storage.ts`):
//! one flat, mixed-server list whose tabs each carry their server, beside the saved titles
//! (`tabs.info`), the closed tabs (`tabs.closed`), the last tab (`tabs.recent`) and the page
//! (`lastActiveUrl`). Rune also keeps the composer drafts and side panes there.

use opencode_kit::json::__serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientBool, StrictLenientString, StrictLenientU64, lenient_arms,
    strict_drain_map, strict_drain_seq,
};
use opencode_kit::servers::key::{Route, ServerKey, TabKey};
use serde_json::{Map, Value, json, value::RawValue};

fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && !id.contains(['/', '?'])
}

fn valid_session_tab_ids(server: &str, session_id: &str, route_session_id: Option<&str>) -> bool {
    !server.is_empty()
        && !server.contains('\n')
        && !server.starts_with("draft:")
        && valid_session_id(session_id)
        && route_session_id.is_none_or(|r| r.is_empty() || valid_session_id(r))
}

fn valid_draft_tab_ids(draft_id: &str, server: &str) -> bool {
    !draft_id.is_empty() && !server.is_empty() && !server.contains('\n')
}

/// A session tab (`TabStorage.Session`, `schema.ts:9-15`). The route is kept only when it
/// shows another session than the tab's own (a subagent), and its parent only with it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionTab {
    pub server: ServerKey,
    pub session_id: String,
    pub route_session_id: Option<String>,
    pub route_parent_id: Option<String>,
}

impl SessionTab {
    pub fn new(server: ServerKey, session_id: impl Into<String>) -> SessionTab {
        SessionTab { server, session_id: session_id.into(), route_session_id: None, route_parent_id: None }
    }

    /// `withRoute` (`schema.ts:72-81`).
    pub fn with_route(mut self, route_session_id: Option<String>, route_parent_id: Option<String>) -> SessionTab {
        match route_session_id.filter(|r| valid_session_id(r) && *r != self.session_id) {
            Some(r) => {
                self.route_session_id = Some(r);
                self.route_parent_id = route_parent_id.filter(|p| !p.is_empty());
            }
            None => {
                self.route_session_id = None;
                self.route_parent_id = None;
            }
        }
        self
    }

    pub fn key(&self) -> TabKey {
        TabKey::session(self.server.clone(), self.session_id.clone())
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({ "type": "session", "server": self.server, "sessionId": self.session_id });
        if let Some(r) = &self.route_session_id {
            v["routeSessionId"] = json!(r);
            if let Some(p) = &self.route_parent_id {
                v["routeParentId"] = json!(p);
            }
        }
        v
    }

    pub fn from_json(v: &Value) -> Option<SessionTab> {
        if v["type"] != "session" {
            return None;
        }
        let server = v["server"].as_str()?;
        let session_id = v["sessionId"].as_str()?;
        let route_session_id = v["routeSessionId"].as_str();
        if !valid_session_tab_ids(server, session_id, route_session_id) {
            return None;
        }
        Some(SessionTab::new(ServerKey::new(server), session_id).with_route(
            route_session_id.map(str::to_owned),
            v["routeParentId"].as_str().map(str::to_owned),
        ))
    }
}

/// A new session's draft tab (`TabStorage.Draft`, `schema.ts:17-25`): where its session will start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftTab {
    pub draft_id: String,
    pub server: ServerKey,
    pub directory: String,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    /// The MCP toggles chosen for it, as Desktop keeps them (`{ target, states }`).
    pub mcp: Option<Value>,
}

impl DraftTab {
    pub fn new(draft_id: impl Into<String>, server: ServerKey, directory: impl Into<String>) -> DraftTab {
        DraftTab { draft_id: draft_id.into(), server, directory: directory.into(), worktree: None, branch: None, mcp: None }
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({ "type": "draft", "draftID": self.draft_id, "server": self.server, "directory": self.directory });
        for (k, val) in [("worktree", &self.worktree), ("branch", &self.branch)] {
            if let Some(x) = val {
                v[k] = json!(x);
            }
        }
        if let Some(m) = &self.mcp {
            v["mcp"] = m.clone();
        }
        v
    }

    pub fn from_json(v: &Value) -> Option<DraftTab> {
        if v["type"] != "draft" {
            return None;
        }
        let draft_id = v["draftID"].as_str()?;
        let server = v["server"].as_str()?;
        if !valid_draft_tab_ids(draft_id, server) {
            return None;
        }
        let text = |k: &str| v[k].as_str().map(str::to_owned);
        Some(DraftTab {
            draft_id: draft_id.to_owned(),
            server: ServerKey::new(server),
            directory: text("directory")?,
            worktree: text("worktree"),
            branch: text("branch"),
            mcp: v.get("mcp").filter(|m| m.is_object()).cloned(),
        })
    }
}

/// One tab of a window (`TabStorage.Tab`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tab {
    Session(SessionTab),
    Draft(DraftTab),
}

impl Tab {
    pub fn key(&self) -> TabKey {
        match self {
            Tab::Session(t) => t.key(),
            Tab::Draft(d) => TabKey::draft(&d.draft_id),
        }
    }

    pub fn server(&self) -> &ServerKey {
        match self {
            Tab::Session(t) => &t.server,
            Tab::Draft(d) => &d.server,
        }
    }

    /// `tabHref` (`tabs.tsx:67-68`): the page it shows.
    pub fn route(&self) -> Route {
        match self {
            Tab::Session(t) => Route::Session { server: t.server.clone(), session_id: t.route_session_id.clone().unwrap_or_else(|| t.session_id.clone()) },
            Tab::Draft(d) => Route::Draft(d.draft_id.clone()),
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Tab::Session(t) => t.to_json(),
            Tab::Draft(d) => d.to_json(),
        }
    }

    pub fn from_json(v: &Value) -> Option<Tab> {
        SessionTab::from_json(v).map(Tab::Session).or_else(|| DraftTab::from_json(v).map(Tab::Draft))
    }
}

/// What a window saved of a tab, so it paints before its server answers (`TabStorage.Info`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TabInfo {
    pub title: Option<String>,
    pub directory: Option<String>,
    pub prompted: Option<bool>,
    pub archived: Option<bool>,
}

impl TabInfo {
    pub fn is_empty(&self) -> bool {
        *self == TabInfo::default()
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({});
        if let Some(t) = &self.title {
            v["title"] = json!(t);
        }
        if let Some(d) = &self.directory {
            v["directory"] = json!(d);
        }
        if let Some(p) = self.prompted {
            v["prompted"] = json!(p);
        }
        if let Some(a) = self.archived {
            v["archived"] = json!(a);
        }
        v
    }

    pub fn from_json(v: &Value) -> TabInfo {
        TabInfo { title: v["title"].as_str().map(str::to_owned), directory: v["directory"].as_str().map(str::to_owned), prompted: v["prompted"].as_bool(), archived: v["archived"].as_bool() }
    }
}

/// A closed session tab and the place it had (`TabStorage.ClosedTab`, `schema.ts:64-68`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClosedTab {
    pub tab: SessionTab,
    pub index: u64,
    pub info: Option<TabInfo>,
}

impl ClosedTab {
    pub fn to_json(&self) -> Value {
        let mut v = json!({ "tab": self.tab.to_json(), "index": self.index });
        if let Some(i) = &self.info {
            v["info"] = i.to_json();
        }
        v
    }

    pub fn from_json(v: &Value) -> Option<ClosedTab> {
        Some(ClosedTab { tab: SessionTab::from_json(&v["tab"])?, index: v["index"].as_u64()?, info: v.get("info").filter(|i| i.is_object()).map(TabInfo::from_json) })
    }
}

/// How many closed tabs a window keeps (`CLOSED_TAB_LIMIT`, `shell/tabs/closed.ts`).
pub const CLOSED_LIMIT: usize = 100;

/// A window file in the mixed-server shape. `rest` keeps every key this doesn't know, and
/// `legacy` what a migration kept of the per-server shape that has no place here.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowDoc {
    /// None when the window never saved a list (it then opens on recent sessions).
    pub tabs: Option<Vec<Tab>>,
    pub info: Vec<(TabKey, TabInfo)>,
    pub closed: Vec<ClosedTab>,
    pub recent: Option<TabKey>,
    pub last_active_url: Option<String>,
    /// Composer text per tab key: a string, or `{ text, mode }` for one in shell mode.
    pub drafts: Vec<(TabKey, Value)>,
    pub side: Option<Value>,
    pub legacy: Map<String, Value>,
    pub rest: Map<String, Value>,
    /// Entries of `tabs` and `tabs.closed` that don't decode (another build's tab type, a
    /// damaged entry), as they were, so a save writes them back.
    pub unread_tabs: Vec<Value>,
    pub unread_closed: Vec<Value>,
}

const DOC_KEYS: [&str; 8] = ["tabs", "tabs.info", "tabs.closed", "tabs.recent", "lastActiveUrl", "drafts", "side", "legacy"];

impl WindowDoc {
    pub fn info(&self, key: &TabKey) -> Option<&TabInfo> {
        self.info.iter().find(|(k, _)| k == key).map(|(_, i)| i)
    }

    pub fn route(&self) -> Option<Route> {
        Route::parse(self.last_active_url.as_deref()?)
    }

    pub fn to_json(&self) -> Value {
        let mut v = Map::new();
        if self.tabs.is_some() || !self.unread_tabs.is_empty() {
            v.insert("tabs".into(), self.tabs.iter().flatten().map(Tab::to_json).chain(self.unread_tabs.iter().cloned()).collect());
        }
        if !self.info.is_empty() {
            v.insert("tabs.info".into(), Value::Object(self.info.iter().map(|(k, i)| (k.encode(), i.to_json())).collect()));
        }
        if !self.closed.is_empty() || !self.unread_closed.is_empty() {
            v.insert("tabs.closed".into(), self.closed.iter().map(ClosedTab::to_json).chain(self.unread_closed.iter().cloned()).collect());
        }
        if let Some(r) = &self.recent {
            v.insert("tabs.recent".into(), json!({ "key": r.encode() }));
        }
        if let Some(u) = &self.last_active_url {
            v.insert("lastActiveUrl".into(), json!(u));
        }
        if !self.drafts.is_empty() {
            v.insert("drafts".into(), Value::Object(self.drafts.iter().map(|(k, d)| (k.encode(), d.clone())).collect()));
        }
        if let Some(s) = &self.side {
            v.insert("side".into(), s.clone());
        }
        v.extend(self.rest.iter().map(|(k, x)| (k.clone(), x.clone())));
        if !self.legacy.is_empty() {
            v.insert("legacy".into(), Value::Object(self.legacy.clone()));
        }
        Value::Object(v)
    }

    /// Reads a window file in this shape. Entries that don't decode are left out of the window,
    /// as Desktop's schema leaves them out (`persistence/schema.ts` `array`), but kept: Desktop's
    /// next save drops them for good, Rune's writes them back.
    pub fn from_json(v: &Value) -> WindowDoc {
        let obj = |k: &str| v[k].as_object().into_iter().flatten();
        // Each entry decodes once: what decodes joins the list, what doesn't is kept as it was.
        let (mut unread_tabs, mut unread_closed) = (Vec::new(), Vec::new());
        let tabs = v["tabs"].as_array().map(|a| a.iter().filter_map(|x| decoded(Tab::from_json(x), x, &mut unread_tabs)).collect());
        let closed = v["tabs.closed"].as_array().into_iter().flatten().filter_map(|x| decoded(ClosedTab::from_json(x), x, &mut unread_closed)).collect();
        WindowDoc {
            unread_tabs,
            unread_closed,
            tabs,
            info: obj("tabs.info").filter_map(|(k, i)| Some((TabKey::parse(k)?, TabInfo::from_json(i)))).collect(),
            closed,
            recent: v["tabs.recent"]["key"].as_str().and_then(TabKey::parse),
            last_active_url: v["lastActiveUrl"].as_str().map(str::to_owned),
            drafts: obj("drafts").filter_map(|(k, d)| Some((TabKey::parse(k)?, d.clone()))).collect(),
            side: v.get("side").filter(|s| !s.is_null()).cloned(),
            legacy: v["legacy"].as_object().cloned().unwrap_or_default(),
            rest: v.as_object().into_iter().flatten().filter(|(k, _)| !DOC_KEYS.contains(&k.as_str())).map(|(k, x)| (k.clone(), x.clone())).collect(),
        }
    }
}

/// `entry` decoded, or kept in `unread` as it was when it doesn't decode.
fn decoded<T>(entry: Option<T>, raw: &Value, unread: &mut Vec<Value>) -> Option<T> {
    if entry.is_none() {
        unread.push(raw.clone());
    }
    entry
}

struct StrictObjectValue(Option<Value>);

impl<'de> Deserialize<'de> for StrictObjectValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictObjectValue, StrictObjectValue(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(StrictObjectValue(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = Map::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((k, v)) = map.next_entry::<String, Value>()? {
                    out.insert(k, v);
                }
                Ok(StrictObjectValue(Some(Value::Object(out))))
            }
        }
        d.deserialize_any(V)
    }
}

struct StrictOptTabInfo(Option<TabInfo>);

impl<'de> Deserialize<'de> for StrictOptTabInfo {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictOptTabInfo, StrictOptTabInfo(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(StrictOptTabInfo(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut info = TabInfo::default();
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "title" => info.title = map.next_value::<StrictLenientString>()?.0,
                        "directory" => info.directory = map.next_value::<StrictLenientString>()?.0,
                        "prompted" => info.prompted = map.next_value::<StrictLenientBool>()?.0,
                        "archived" => info.archived = map.next_value::<StrictLenientBool>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                Ok(StrictOptTabInfo(Some(info)))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabKindTag {
    Session,
    Draft,
    Other,
}

struct StrictTabKindTag(TabKindTag);

impl<'de> Deserialize<'de> for StrictTabKindTag {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictTabKindTag;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictTabKindTag(TabKindTag::Other)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictTabKindTag(TabKindTag::Other)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(StrictTabKindTag(TabKindTag::Other)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(StrictTabKindTag(TabKindTag::Other)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(StrictTabKindTag(TabKindTag::Other)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(StrictTabKindTag(TabKindTag::Other)) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                let tag = match v {
                    "session" => TabKindTag::Session,
                    "draft" => TabKindTag::Draft,
                    _ => TabKindTag::Other,
                };
                Ok(StrictTabKindTag(tag))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(StrictTabKindTag(TabKindTag::Other))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(StrictTabKindTag(TabKindTag::Other))
            }
        }
        d.deserialize_any(V)
    }
}
#[inline(never)]
fn build_session_tab(
    server: Option<String>,
    session_id: Option<String>,
    route_session_id: Option<String>,
    route_parent_id: Option<String>,
) -> Option<SessionTab> {
    let (Some(server), Some(session_id)) = (server, session_id) else {
        return None;
    };
    if !valid_session_tab_ids(&server, &session_id, route_session_id.as_deref()) {
        return None;
    }
    Some(
        SessionTab::new(ServerKey::new(&server), session_id)
            .with_route(route_session_id, route_parent_id),
    )
}

#[inline(never)]
fn finish_session_tab(
    kind: Option<TabKindTag>,
    server: Option<String>,
    session_id: Option<String>,
    route_session_id: Option<String>,
    route_parent_id: Option<String>,
) -> WireSessionTab {
    WireSessionTab(if kind == Some(TabKindTag::Session) {
        build_session_tab(server, session_id, route_session_id, route_parent_id)
    } else {
        None
    })
}

struct WireSessionTab(Option<SessionTab>);

impl<'de> Deserialize<'de> for WireSessionTab {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireSessionTab, WireSessionTab(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireSessionTab(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut kind = None;
                let mut server = None;
                let mut session_id = None;
                let mut route_session_id = None;
                let mut route_parent_id = None;
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "type" => kind = Some(map.next_value::<StrictTabKindTag>()?.0),
                        "server" => server = map.next_value::<StrictLenientString>()?.0,
                        "sessionId" => session_id = map.next_value::<StrictLenientString>()?.0,
                        "routeSessionId" => route_session_id = map.next_value::<StrictLenientString>()?.0,
                        "routeParentId" => route_parent_id = map.next_value::<StrictLenientString>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                Ok(finish_session_tab(kind, server, session_id, route_session_id, route_parent_id))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Default)]
struct WireTabFields<'de> {
    kind: Option<TabKindTag>,
    server: Option<String>,
    session_id: Option<String>,
    route_session_id: Option<String>,
    route_parent_id: Option<String>,
    draft_id: Option<String>,
    directory: Option<String>,
    worktree: Option<String>,
    branch: Option<String>,
    mcp_raw: Option<&'de RawValue>,
}

#[inline(never)]
fn is_wire_tab_str_key(key: &str) -> bool {
    matches!(
        key,
        "server" | "sessionId" | "routeSessionId" | "routeParentId" | "draftID" | "directory"
            | "worktree" | "branch"
    )
}

#[inline(never)]
fn apply_wire_tab_str(f: &mut WireTabFields<'_>, key: &str, val: Option<String>) {
    match key {
        "server" => f.server = val,
        "sessionId" => f.session_id = val,
        "routeSessionId" => f.route_session_id = val,
        "routeParentId" => f.route_parent_id = val,
        "draftID" => f.draft_id = val,
        "directory" => f.directory = val,
        "worktree" => f.worktree = val,
        "branch" => f.branch = val,
        _ => {}
    }
}

#[inline(never)]
fn replace_wire_tab_mcp<'de>(
    slot: &mut Option<&'de RawValue>,
    next: &'de RawValue,
) -> Result<(), serde_json::Error> {
    if let Some(prev) = slot.replace(next) {
        serde_json::from_str::<StrictIgnored>(prev.get())?;
    }
    Ok(())
}

#[inline(never)]
fn finish_wire_tab(f: WireTabFields<'_>) -> Result<WireTab, serde_json::Error> {
    let tab = match f.kind {
        Some(TabKindTag::Session) => {
            if let Some(raw_mcp) = f.mcp_raw {
                serde_json::from_str::<StrictIgnored>(raw_mcp.get())?;
            }
            build_session_tab(f.server, f.session_id, f.route_session_id, f.route_parent_id)
                .map(Tab::Session)
        }
        Some(TabKindTag::Draft) => {
            if let (Some(draft_id), Some(server), Some(directory)) =
                (f.draft_id, f.server, f.directory)
                && valid_draft_tab_ids(&draft_id, &server)
            {
                let mcp = match f.mcp_raw {
                    Some(raw_mcp) => serde_json::from_str::<StrictObjectValue>(raw_mcp.get())?.0,
                    None => None,
                };
                Some(Tab::Draft(DraftTab {
                    draft_id,
                    server: ServerKey::new(&server),
                    directory,
                    worktree: f.worktree,
                    branch: f.branch,
                    mcp,
                }))
            } else {
                None
            }
        }
        _ => None,
    };
    Ok(WireTab(tab))
}

struct WireTab(Option<Tab>);

impl<'de> Deserialize<'de> for WireTab {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireTab, WireTab(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireTab(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut f = WireTabFields::default();
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "type" => f.kind = Some(map.next_value::<StrictTabKindTag>()?.0),
                        "mcp" => {
                            let raw = map.next_value::<&'de RawValue>()?;
                            replace_wire_tab_mcp(&mut f.mcp_raw, raw).map_err(de::Error::custom)?;
                        }
                        k if is_wire_tab_str_key(k) => {
                            apply_wire_tab_str(&mut f, k, map.next_value::<StrictLenientString>()?.0);
                        }
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                finish_wire_tab(f).map_err(de::Error::custom)
            }
        }
        d.deserialize_any(V)
    }
}

struct WireClosedTab(Option<ClosedTab>);

impl<'de> Deserialize<'de> for WireClosedTab {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireClosedTab, WireClosedTab(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireClosedTab(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut tab = None;
                let mut index = None;
                let mut info = None;
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "tab" => tab = map.next_value::<WireSessionTab>()?.0,
                        "index" => index = map.next_value::<StrictLenientU64>()?.0,
                        "info" => info = map.next_value::<StrictOptTabInfo>()?.0,
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                Ok(WireClosedTab(match (tab, index) {
                    (Some(tab), Some(index)) => Some(ClosedTab { tab, index, info }),
                    _ => None,
                }))
            }
        }
        d.deserialize_any(V)
    }
}

/// Streams a persisted `"tabs"` JSON array directly into [`Tab`] entries with zero `Value` DOM
/// allocations for known session/draft tabs, preserving unknown or damaged entries verbatim in
/// `unread` so the next save writes them back.
pub fn parse_tabs_str(raw: &str) -> (Option<Vec<Tab>>, Vec<Value>) {
    struct V;
    impl<'de> Visitor<'de> for V {
        lenient_arms!((Option<Vec<Tab>>, Vec<Value>), (None, Vec::new()));
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            strict_drain_map(map)?;
            Ok((None, Vec::new()))
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut tabs = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            let mut unread = Vec::new();
            while let Some(raw_item) = seq.next_element::<&'de RawValue>()? {
                let WireTab(parsed) =
                    serde_json::from_str::<WireTab>(raw_item.get()).map_err(de::Error::custom)?;
                match parsed {
                    Some(tab) => tabs.push(tab),
                    None => {
                        let raw_val = serde_json::from_str::<Value>(raw_item.get())
                            .map_err(de::Error::custom)?;
                        unread.push(raw_val);
                    }
                }
            }
            Ok((Some(tabs), unread))
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(V) {
        Ok(res) if de.end().is_ok() => res,
        _ => (None, Vec::new()),
    }
}

/// Streams a persisted `"tabs.closed"` JSON array directly into [`ClosedTab`] entries with zero
/// `Value` DOM allocations for known entries, preserving unreadable entries verbatim in `unread`.
pub fn parse_closed_tabs_str(raw: &str) -> (Vec<ClosedTab>, Vec<Value>) {
    struct V;
    impl<'de> Visitor<'de> for V {
        lenient_arms!((Vec<ClosedTab>, Vec<Value>), (Vec::new(), Vec::new()));
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            strict_drain_map(map)?;
            Ok((Vec::new(), Vec::new()))
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut closed = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            let mut unread = Vec::new();
            while let Some(raw_item) = seq.next_element::<&'de RawValue>()? {
                let WireClosedTab(parsed) = serde_json::from_str::<WireClosedTab>(raw_item.get())
                    .map_err(de::Error::custom)?;
                match parsed {
                    Some(tab) => closed.push(tab),
                    None => {
                        let raw_val = serde_json::from_str::<Value>(raw_item.get())
                            .map_err(de::Error::custom)?;
                        unread.push(raw_val);
                    }
                }
            }
            Ok((closed, unread))
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(V) {
        Ok(res) if de.end().is_ok() => res,
        _ => (Vec::new(), Vec::new()),
    }
}

/// Streams only valid [`SessionTab`] entries from a persisted `"tabs"` JSON array without
/// allocating any `Value` DOM nodes (returns `None` on invalid JSON or non-array input).
pub fn parse_session_tabs_str(raw: &str) -> Option<Vec<SessionTab>> {
    struct V;
    impl<'de> Visitor<'de> for V {
        lenient_arms!(Option<Vec<SessionTab>>, None);
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            strict_drain_map(map)?;
            Ok(None)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            while let Some(WireSessionTab(tab)) = seq.next_element::<WireSessionTab>()? {
                if let Some(tab) = tab {
                    out.push(tab);
                }
            }
            Ok(Some(out))
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(V) {
        Ok(tabs) if de.end().is_ok() => tabs,
        _ => None,
    }
}
