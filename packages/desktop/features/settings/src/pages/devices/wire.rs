//! Wire types and JSON decoders for `GET /api/experimental/device`, `POST /api/pair`,
//! and `POST /api/experimental/device/add`.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    Worker,
    Client,
    Legacy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CapabilityBadge {
    Desktop,
    Worker,
    Mobile,
    Client,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DeviceConnection {
    BloodP2p { path: Option<String>, rtt: Option<u32> },
    WebSocket,
    Http,
    P2p,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DeviceStatus {
    Online {
        version: Option<String>,
        os: Option<String>,
        arch: Option<String>,
        connection: Option<DeviceConnection>,
    },
    Offline,
    Unpaired,
    Incompatible {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DeviceInfo {
    pub id: String,
    pub name: Option<String>,
    pub role: String,
    pub kind: DeviceKind,
    pub capabilities: Vec<String>,
    pub platform: Option<String>,
    pub paired_at: Option<i64>,
    pub last_seen: Option<i64>,
    pub current: bool,
    pub running_processes: Option<u32>,
    pub status: DeviceStatus,
}

impl DeviceInfo {
    pub fn has_capability(&self, cap: &str) -> bool {
        self.capabilities.iter().any(|c| c.eq_ignore_ascii_case(cap))
    }

    pub fn is_worker(&self) -> bool {
        self.has_capability("worker")
            || self.kind == DeviceKind::Worker
            || self.role.eq_ignore_ascii_case("worker")
            || (self.capabilities.is_empty() && self.role.eq_ignore_ascii_case("desktop"))
    }

    pub fn badges(&self) -> Vec<CapabilityBadge> {
        capability_badges(&self.capabilities, &self.role, self.kind, self.platform.as_deref())
    }
}

pub fn capability_badges(
    capabilities: &[String],
    role: &str,
    kind: DeviceKind,
    platform: Option<&str>,
) -> Vec<CapabilityBadge> {
    let has_client = capabilities.iter().any(|c| c.eq_ignore_ascii_case("client"));
    let has_worker = capabilities.iter().any(|c| c.eq_ignore_ascii_case("worker"));
    if (has_client && has_worker) || (capabilities.is_empty() && role.eq_ignore_ascii_case("desktop")) {
        return vec![CapabilityBadge::Desktop, CapabilityBadge::Worker];
    }
    if role.eq_ignore_ascii_case("desktop") && has_client {
        return vec![CapabilityBadge::Desktop];
    }
    if has_worker || kind == DeviceKind::Worker || role.eq_ignore_ascii_case("worker") {
        return vec![CapabilityBadge::Worker];
    }
    if kind == DeviceKind::Legacy {
        return Vec::new();
    }
    if has_client || role.eq_ignore_ascii_case("client") {
        let mobile = platform.is_some_and(|p| {
            let lower = p.to_ascii_lowercase();
            lower.contains("ios") || lower.contains("android")
        });
        return vec![if mobile { CapabilityBadge::Mobile } else { CapabilityBadge::Client }];
    }
    Vec::new()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairIssued {
    pub id: Option<String>,
    pub code: String,
    pub expires_in: u64,
    pub words: bool,
    pub urls: Vec<String>,
    pub hostname: Option<String>,
    pub version: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ServerPairInfo {
    pub urls: Vec<String>,
    pub hostname: Option<String>,
    pub version: Option<String>,
}

#[derive(Clone, Debug)]
pub enum DevicesLoadOutcome {
    Loaded(Vec<DeviceInfo>),
    Disabled,
    PolicyDenied(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairPollOutcome {
    Pending,
    Paired {
        device_name: Option<String>,
        capabilities: Vec<String>,
        platform: Option<String>,
    },
    Ended {
        reason: String,
    },
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_capabilities(v: Option<&Value>) -> Vec<String> {
    let Some(arr) = v.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(raw) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let lower = raw.to_ascii_lowercase();
        if !out.contains(&lower) {
            out.push(lower);
        }
    }
    out
}

fn fallback_capabilities(role: &str, kind: DeviceKind) -> Vec<String> {
    if role.eq_ignore_ascii_case("desktop") {
        vec!["client".to_owned(), "worker".to_owned()]
    } else if role.eq_ignore_ascii_case("worker") || kind == DeviceKind::Worker {
        vec!["worker".to_owned()]
    } else {
        vec!["client".to_owned()]
    }
}

fn parse_connection(v: Option<&Value>) -> Option<DeviceConnection> {
    let obj = v?.as_object()?;
    match obj.get("type").and_then(Value::as_str)? {
        "blood-p2p" => {
            let route = obj.get("route").and_then(Value::as_object);
            let path = route.and_then(|r| non_empty_str(r.get("path")));
            let rtt = route
                .and_then(|r| r.get("rtt"))
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n.round() as u32);
            Some(DeviceConnection::BloodP2p { path, rtt })
        }
        "websocket" => Some(DeviceConnection::WebSocket),
        "http" => Some(DeviceConnection::Http),
        "p2p" => Some(DeviceConnection::P2p),
        _ => None,
    }
}

fn parse_status(v: Option<&Value>) -> DeviceStatus {
    let Some(obj) = v.and_then(Value::as_object) else {
        return DeviceStatus::Offline;
    };
    match obj.get("type").and_then(Value::as_str) {
        Some("online") => DeviceStatus::Online {
            version: non_empty_str(obj.get("version")),
            os: non_empty_str(obj.get("os")),
            arch: non_empty_str(obj.get("arch")),
            connection: parse_connection(obj.get("connection")),
        },
        Some("unpaired") => DeviceStatus::Unpaired,
        Some("incompatible") => {
            let reason = obj
                .get("reason")
                .and_then(|r| {
                    if let Some(s) = r.as_str() {
                        Some(s.to_owned())
                    } else if let Some(ro) = r.as_object() {
                        match ro.get("type").and_then(Value::as_str) {
                            Some("protocol-mismatch") => {
                                let w = ro.get("worker").and_then(Value::as_u64).unwrap_or(0);
                                let s = ro.get("server").and_then(Value::as_u64).unwrap_or(0);
                                Some(format!("protocol {w} vs {s}"))
                            }
                            Some(other) => Some(other.to_owned()),
                            None => None,
                        }
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "incompatible".to_owned());
            DeviceStatus::Incompatible { reason }
        }
        _ => DeviceStatus::Offline,
    }
}

pub fn parse_devices_response(value: &Value) -> Vec<DeviceInfo> {
    let items = value
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    let Some(items) = items else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else { continue };
        let Some(id) = non_empty_str(obj.get("id")) else { continue };
        let kind = match obj.get("kind").and_then(Value::as_str) {
            Some("worker") => DeviceKind::Worker,
            Some("legacy") => DeviceKind::Legacy,
            _ => DeviceKind::Client,
        };
        let role = non_empty_str(obj.get("role")).unwrap_or_else(|| match kind {
            DeviceKind::Worker => "worker".to_owned(),
            DeviceKind::Client | DeviceKind::Legacy => "client".to_owned(),
        });
        let parsed_caps = parse_capabilities(obj.get("capabilities"));
        let capabilities = if parsed_caps.is_empty() {
            fallback_capabilities(&role, kind)
        } else {
            parsed_caps
        };
        out.push(DeviceInfo {
            id,
            name: non_empty_str(obj.get("name")),
            role,
            kind,
            capabilities,
            platform: non_empty_str(obj.get("platform")),
            paired_at: obj.get("pairedAt").and_then(Value::as_i64),
            last_seen: obj.get("lastSeen").and_then(Value::as_i64),
            current: obj.get("current").and_then(Value::as_bool).unwrap_or(false),
            running_processes: obj
                .get("runningProcesses")
                .and_then(Value::as_u64)
                .map(|n| n.min(u32::MAX as u64) as u32),
            status: parse_status(obj.get("status")),
        });
    }
    out
}

pub fn parse_pair_response(value: &Value, info: ServerPairInfo) -> Option<PairIssued> {
    let obj = value.get("data").and_then(Value::as_object).or_else(|| value.as_object())?;
    let code = non_empty_str(obj.get("code"))?;
    let expires_in = obj.get("expires_in").and_then(Value::as_u64).unwrap_or(300);
    let id = non_empty_str(obj.get("id"));
    let words = obj.get("words").and_then(Value::as_bool).unwrap_or(false)
        || (code.split('-').count() == 4
            && code
                .split('-')
                .all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_lowercase())));
    Some(PairIssued {
        id,
        code,
        expires_in,
        words,
        urls: info.urls,
        hostname: info.hostname,
        version: info.version,
    })
}

pub fn parse_server_pair_info(value: &Value) -> ServerPairInfo {
    let urls = value
        .get("urls")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let hostname = non_empty_str(value.get("hostname"));
    let version = non_empty_str(value.get("version"));
    ServerPairInfo { urls, hostname, version }
}

pub fn parse_pair_status(value: &Value) -> PairPollOutcome {
    let obj = value.get("data").and_then(Value::as_object).or_else(|| value.as_object());
    let Some(obj) = obj else {
        return PairPollOutcome::Pending;
    };
    match obj.get("status").and_then(Value::as_str) {
        Some("paired") => {
            let dev = obj.get("device").and_then(Value::as_object);
            let device_name = dev.and_then(|d| non_empty_str(d.get("name")).or_else(|| non_empty_str(d.get("id"))));
            let platform = dev.and_then(|d| non_empty_str(d.get("platform")));
            let mut capabilities = dev.map(|d| parse_capabilities(d.get("capabilities"))).unwrap_or_default();
            if capabilities.is_empty()
                && let Some(role) = dev.and_then(|d| non_empty_str(d.get("role")))
            {
                capabilities = fallback_capabilities(&role, DeviceKind::Client);
            }
            PairPollOutcome::Paired { device_name, capabilities, platform }
        }
        Some("expired") => PairPollOutcome::Ended { reason: "Code expired.".to_owned() },
        Some("guess_limit") => PairPollOutcome::Ended { reason: "Code cancelled after too many invalid attempts.".to_owned() },
        Some("policy") => PairPollOutcome::Ended {
            reason: non_empty_str(obj.get("message")).unwrap_or_else(|| "Pairing was disabled by policy.".to_owned()),
        },
        Some("cancelled") => PairPollOutcome::Ended { reason: "Code cancelled.".to_owned() },
        _ => PairPollOutcome::Pending,
    }
}
