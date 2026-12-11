//! Canonical JSON comparison, first-unused pool selection, and structured diff reporting
//! matching `packages/http-recorder/src/http/matching.ts` and `replay/comparison.ts`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use serde_json::{Map, Number, Value};

use crate::model::{HttpInteraction, RequestSnapshot};
use crate::redactor::{REDACTED, contains_secret};

pub type RequestMatcher = Arc<dyn Fn(&RequestSnapshot, &RequestSnapshot) -> bool + Send + Sync>;

/// Canonicalize a JSON value: recursively sort all object keys lexicographically and
/// normalize integral floats (`0.0` == `0`, `-0.0` == `0`) to match JS `JSON.stringify`.
pub fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.clone(), canonicalize_json(v));
            }
            Value::Object(out)
        }
        Value::Number(n) => normalize_number(n),
        other => other.clone(),
    }
}

fn normalize_number(n: &Number) -> Value {
    if let Some(i) = n.as_i64() {
        return Value::Number(Number::from(i));
    }
    if let Some(u) = n.as_u64() {
        return Value::Number(Number::from(u));
    }
    if let Some(f) = n.as_f64() {
        if f == 0.0 {
            return Value::Number(Number::from(0));
        }
        if f.fract() == 0.0 && f >= (i64::MIN as f64) && f <= (i64::MAX as f64) {
            return Value::Number(Number::from(f as i64));
        }
    }
    Value::Number(n.clone())
}

/// Canonical JSON string for a [`RequestSnapshot`] (`canonicalSnapshot` in TS).
pub fn canonical_snapshot(snapshot: &RequestSnapshot) -> String {
    let headers: Map<String, Value> = snapshot
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let body = match serde_json::from_str::<Value>(&snapshot.body) {
        Ok(parsed) => canonicalize_json(&parsed),
        Err(_) => Value::String(snapshot.body.clone()),
    };
    let mut root = Map::new();
    root.insert("method".into(), Value::String(snapshot.method.clone()));
    root.insert("url".into(), Value::String(snapshot.url.clone()));
    root.insert("headers".into(), Value::Object(headers));
    root.insert("body".into(), body);
    serde_json::to_string(&Value::Object(root)).expect("canonical snapshot serializes")
}

/// Default exact request matcher (`defaultMatcher` in TS).
pub fn default_matcher(incoming: &RequestSnapshot, recorded: &RequestSnapshot) -> bool {
    canonical_snapshot(incoming) == canonical_snapshot(recorded)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchSelection {
    Matched(usize),
    Unmatched(String),
}

/// Select the first unused HTTP interaction matching `incoming` (`selectFirstMatching` in TS).
pub fn select_first_matching(
    interactions: &[HttpInteraction],
    incoming: &RequestSnapshot,
    matcher: &dyn Fn(&RequestSnapshot, &RequestSnapshot) -> bool,
    used: &HashSet<usize>,
) -> MatchSelection {
    let mut first_unused: Option<&HttpInteraction> = None;
    for (index, interaction) in interactions.iter().enumerate() {
        if used.contains(&index) {
            continue;
        }
        if first_unused.is_none() {
            first_unused = Some(interaction);
        }
        if matcher(incoming, &interaction.request) {
            return MatchSelection::Matched(index);
        }
    }
    match first_unused {
        None => MatchSelection::Unmatched(format!(
            "all {} recorded interactions have already been consumed",
            interactions.len()
        )),
        Some(expected) => {
            MatchSelection::Unmatched(request_diff(&expected.request, incoming).join("\n"))
        }
    }
}

pub fn safe_text(value: Option<&Value>) -> String {
    let Some(v) = value else {
        return "undefined".into();
    };
    let text = serde_json::to_string(v).unwrap_or_else(|_| format!("{v:?}"));
    if contains_secret(&text) {
        return format!("\"{REDACTED}\"");
    }
    if text.chars().count() > 300 {
        let head: String = text.chars().take(300).collect();
        format!("{head}...")
    } else {
        text
    }
}

fn safe_str(text: &str) -> String {
    safe_text(Some(&Value::String(text.to_owned())))
}

/// Structured diff lines between expected (recorded) and received (incoming) snapshots.
pub fn request_diff(expected: &RequestSnapshot, received: &RequestSnapshot) -> Vec<String> {
    let mut lines = Vec::new();
    if expected.method != received.method {
        lines.push("method:".into());
        lines.push(format!(
            "  expected {}, received {}",
            expected.method, received.method
        ));
    }
    if expected.url != received.url {
        lines.push("url:".into());
        lines.push(format!("  expected {}", expected.url));
        lines.push(format!("  received {}", received.url));
    }
    let headers = header_diffs(&expected.headers, &received.headers);
    if !headers.is_empty() {
        lines.push("headers:".into());
        lines.extend(headers.into_iter().take(8));
    }
    let body = match (
        serde_json::from_str::<Value>(&expected.body),
        serde_json::from_str::<Value>(&received.body),
    ) {
        (Ok(exp), Ok(rec)) => {
            let mut diffs = Vec::new();
            value_diffs(
                &canonicalize_json(&exp),
                &canonicalize_json(&rec),
                "$",
                8,
                &mut diffs,
            );
            diffs.into_iter().map(|l| format!("  {l}")).collect()
        }
        _ if expected.body == received.body => Vec::new(),
        _ => vec![format!(
            "  expected {}, received {}",
            safe_str(&expected.body),
            safe_str(&received.body)
        )],
    };
    if !body.is_empty() {
        lines.push("body:".into());
        lines.extend(body);
    }
    lines
}

fn header_diffs(
    expected: &BTreeMap<String, String>,
    received: &BTreeMap<String, String>,
) -> Vec<String> {
    let keys: BTreeSet<&String> = expected.keys().chain(received.keys()).collect();
    let mut out = Vec::new();
    for key in keys {
        match (expected.get(key), received.get(key)) {
            (Some(a), Some(b)) if a == b => {}
            (None, Some(b)) => out.push(format!("  {key} unexpected {}", safe_str(b))),
            (Some(a), None) => out.push(format!("  {key} missing expected {}", safe_str(a))),
            (Some(a), Some(b)) => out.push(format!(
                "  {key} expected {}, received {}",
                safe_str(a),
                safe_str(b)
            )),
            (None, None) => {}
        }
    }
    out
}

fn value_diffs(
    expected: &Value,
    received: &Value,
    base: &str,
    limit: usize,
    out: &mut Vec<String>,
) {
    if out.len() >= limit || expected == received {
        return;
    }
    match (expected, received) {
        (Value::Object(exp), Value::Object(rec)) => {
            let keys: BTreeSet<&String> = exp.keys().chain(rec.keys()).collect();
            for key in keys {
                if out.len() >= limit {
                    break;
                }
                let path = format!("{base}.{key}");
                match (exp.get(key), rec.get(key)) {
                    (Some(a), Some(b)) => value_diffs(a, b, &path, limit, out),
                    (a, b) => out.push(format!(
                        "{path} expected {}, received {}",
                        safe_text(a),
                        safe_text(b)
                    )),
                }
            }
        }
        (Value::Array(exp), Value::Array(rec)) => {
            let len = exp.len().max(rec.len());
            for i in 0..len {
                if out.len() >= limit {
                    break;
                }
                let path = format!("{base}[{i}]");
                match (exp.get(i), rec.get(i)) {
                    (Some(a), Some(b)) => value_diffs(a, b, &path, limit, out),
                    (a, b) => out.push(format!(
                        "{path} expected {}, received {}",
                        safe_text(a),
                        safe_text(b)
                    )),
                }
            }
        }
        _ => out.push(format!(
            "{base} expected {}, received {}",
            safe_text(Some(expected)),
            safe_text(Some(received))
        )),
    }
}
