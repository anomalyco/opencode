use serde::de::IgnoredAny;
use serde_json::{Map, Number, Value};

use super::super::lenient::{Atom, KeyStr, map_visitor, seq_visitor};
use super::{WireErrorResponse, WireRetryError, atom_f64};
use crate::model::{ModelRef, Retry, Tokens};

#[derive(Default)]
pub(super) struct WireEnvTime {
    pub(super) present: bool,
    pub(super) created: Option<i64>,
    created_f64: Option<f64>,
    pub(super) completed: Option<i64>,
    pub(super) first_token: Option<i64>,
    pub(super) streamed: Option<i64>,
}

impl WireEnvTime {
    #[inline]
    pub(super) fn created_i(&self) -> i64 {
        self.created.or_else(|| self.created_f64.map(|f| f as i64)).unwrap_or(0)
    }

    pub(super) fn into_value(self) -> Value {
        let mut m = Map::new();
        if let Some(c) = self.created { m.insert("created".into(), Value::from(c)); }
        else if let Some(f) = self.created_f64 { m.insert("created".into(), Number::from_f64(f).map_or(Value::Null, Value::Number)); }
        if let Some(c) = self.completed { m.insert("completed".into(), Value::from(c)); }
        if let Some(f) = self.first_token { m.insert("firstToken".into(), Value::from(f)); }
        if let Some(s) = self.streamed { m.insert("streamed".into(), Value::from(s)); }
        Value::Object(m)
    }
}

map_visitor!('de, WireEnvTime, WireEnvTime::default(), |map| {
    let mut out = WireEnvTime { present: true, ..WireEnvTime::default() };
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "created" => {
                let a = map.next_value::<Atom<'de>>()?;
                out.created = a.as_i64();
                out.created_f64 = if out.created.is_none() { atom_f64(&a) } else { None };
            }
            "completed" => out.completed = map.next_value::<Atom<'de>>()?.as_i64(),
            "firstToken" => out.first_token = map.next_value::<Atom<'de>>()?.as_i64(),
            "streamed" => out.streamed = map.next_value::<Atom<'de>>()?.as_i64(),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(out)
});

#[derive(Default)]
struct WireTokenCache { read: u64, write: u64 }

map_visitor!('de, WireTokenCache, WireTokenCache::default(), |map| {
    let mut out = WireTokenCache::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "read" => out.read = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            "write" => out.write = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(out)
});

#[derive(Default)]
pub(super) struct WireTokens(pub(super) Option<Tokens>);

map_visitor!('de, WireTokens, WireTokens(None), |map| {
    let mut out = Tokens::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "input" => out.input = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            "output" => out.output = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            "reasoning" => out.reasoning = map.next_value::<Atom<'de>>()?.as_u64().unwrap_or(0),
            "cache" => {
                let c = map.next_value::<WireTokenCache>()?;
                out.cache_read = c.read;
                out.cache_write = c.write;
            }
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(WireTokens(Some(out)))
});

#[derive(Default)]
pub(super) struct WireModel(pub(super) Option<ModelRef>);

map_visitor!('de, WireModel, WireModel(None), |map| {
    let mut out = ModelRef::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => out.id = map.next_value::<Atom<'de>>()?.into_string().unwrap_or_default(),
            "providerID" => out.provider = map.next_value::<Atom<'de>>()?.into_string().unwrap_or_default(),
            "variant" => out.variant = map.next_value::<Atom<'de>>()?.into_string().unwrap_or_default(),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(WireModel(Some(out)))
});

#[derive(Default)]
struct WireStringList(Vec<String>);

seq_visitor!('de, WireStringList, WireStringList(Vec::new()), |seq| {
    let mut out = Vec::new();
    while let Some(a) = seq.next_element::<Atom<'de>>()? {
        if let Some(s) = a.into_string() { out.push(s); }
    }
    out.shrink_to_fit();
    Ok(WireStringList(out))
});

#[derive(Default)]
pub(super) struct WireSnapshotFiles(pub(super) Vec<String>);

map_visitor!('de, WireSnapshotFiles, WireSnapshotFiles(Vec::new()), |map| {
    let mut files = Vec::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "files" { files = map.next_value::<WireStringList>()?.0; }
        else { map.next_value::<IgnoredAny>()?; }
    }
    Ok(WireSnapshotFiles(files))
});

#[derive(Default)]
pub(super) struct WireEnvError {
    pub(super) kind: String,
    pub(super) message: Option<String>,
    pub(super) status: Option<u16>,
    pub(super) retry_after_ms: Option<i64>,
    pub(super) body: Option<String>,
}

#[derive(Default)]
pub(super) struct WireOptEnvError(pub(super) Option<WireEnvError>);

map_visitor!('de, WireOptEnvError, WireOptEnvError(None), |map| {
    let mut out = WireEnvError::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "type" => out.kind = map.next_value::<Atom<'de>>()?.into_string().unwrap_or_default(),
            "message" => out.message = map.next_value::<Atom<'de>>()?.into_string(),
            "status" => out.status = map.next_value::<Atom<'de>>()?.as_u64().filter(|n| (100..=599).contains(n)).map(|n| n as u16),
            "retryAfterMs" => {
                let a = map.next_value::<Atom<'de>>()?;
                out.retry_after_ms = a.as_i64().or_else(|| atom_f64(&a).filter(|x| x.is_finite() && *x >= 0.0).map(|x| x as i64));
            }
            "response" => out.body = map.next_value::<WireErrorResponse>()?.0,
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(WireOptEnvError(Some(out)))
});

#[derive(Default)]
pub(super) struct WireRetry(pub(super) Option<Retry>);

map_visitor!('de, WireRetry, WireRetry(None), |map| {
    let mut attempt: Option<u64> = None;
    let mut at: i64 = 0;
    let mut message = String::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "attempt" => attempt = map.next_value::<Atom<'de>>()?.as_u64(),
            "at" => {
                let a = map.next_value::<Atom<'de>>()?;
                at = a.as_i64().or_else(|| atom_f64(&a).filter(|f| f.is_finite()).map(|f| f.round() as i64)).unwrap_or(0);
            }
            "error" => message = map.next_value::<WireRetryError>()?.0.unwrap_or_default(),
            _ => { map.next_value::<IgnoredAny>()?; }
        }
    }
    Ok(WireRetry(attempt.map(|n| Retry { attempt: n as u32, at, message })))
});
