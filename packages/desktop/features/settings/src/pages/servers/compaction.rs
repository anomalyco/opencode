//! A server's Auto-compaction threshold: its global config's `compaction.buffer`, the room kept
//! free below the context window, offered as how full the window gets.

use opencode_i18n::t;
use opencode_kit::json::__serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use opencode_kit::json::lenient::{KeyStr, StrictIgnored, strict_drain_map, strict_drain_seq, strict_map};
use serde_json::Value;

/// Room kept free for compacting at 50% to 95% full.
const LISTED: [&str; 8] = ["50%", "40%", "30%", "25%", "20%", "15%", "10%", "5%"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Buffer {
    /// None set, so the server's default applies.
    #[default]
    Default,
    /// A share of the window, as config writes it (`"20%"`).
    Percent(String),
    Tokens(u64),
}

impl Buffer {
    /// `compaction.buffer` in `PATCH /api/experimental/config`, where `null` removes it.
    pub fn wire(&self) -> Value {
        match self {
            Buffer::Default => Value::Null,
            Buffer::Percent(share) => Value::from(share.as_str()),
            Buffer::Tokens(n) => Value::from(*n),
        }
    }

    pub fn id(&self) -> String {
        match self {
            Buffer::Default => "default".to_owned(),
            Buffer::Percent(share) => share.clone(),
            Buffer::Tokens(n) => n.to_string(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Buffer::Default => t!("rune.settings.server.row.compaction.default").to_owned(),
            Buffer::Tokens(n) => opencode_i18n::plural!("rune.settings.server.row.compaction.tokens", *n, tokens = opencode_i18n::integer(*n as i64)),
            Buffer::Percent(share) => share
                .strip_suffix('%')
                .and_then(|free| free.parse::<f64>().ok())
                .map_or_else(|| share.clone(), |free| t!("intl.percent", value = opencode_i18n::decimal(100.0 - free, 2))),
        }
    }
}

struct WireBuffer(Option<Buffer>);

impl<'de> Deserialize<'de> for WireBuffer {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireBuffer;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireBuffer(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(WireBuffer(None)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(WireBuffer(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(WireBuffer(None)) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(WireBuffer(Some(Buffer::Tokens(v)))) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(WireBuffer(u64::try_from(v).ok().map(Buffer::Tokens)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(WireBuffer(Some(Buffer::Percent(v.to_owned()))))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireBuffer(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(WireBuffer(None))
            }
        }
        d.deserialize_any(V)
    }
}

pub(super) struct WireCompaction(pub Option<Buffer>);

strict_map!('de, WireCompaction, WireCompaction(None), |map| {
    let mut buffer = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "buffer" {
            buffer = map.next_value::<WireBuffer>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(WireCompaction(buffer))
});

/// Default, the listed buffers, and the configured one when it isn't listed.
pub fn options(current: &Buffer) -> Vec<Buffer> {
    let mut out: Vec<Buffer> = std::iter::once(Buffer::Default).chain(LISTED.map(|share| Buffer::Percent(share.to_owned()))).collect();
    if !out.contains(current) {
        out.push(current.clone());
    }
    out
}
