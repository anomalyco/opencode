//! Shared helpers for Tier 2 regional multi-API providers:
//! - Thinking budget fitting (`fit_thinking_budget`)
//! - Boundary parsers for strict typed dialect options

use serde_json::{Map, Value};

use crate::error::{AiError, Result};

/// Cap an explicit thinking budget at half of `max_tokens` (matching TS `fitThinkingBudget`).
///
/// Smaller budgets, non-positive sentinel values, and requests without `max_tokens` pass through
/// unchanged.
pub fn fit_thinking_budget(budget: i64, max_tokens: Option<u64>, minimum: i64) -> i64 {
    let Some(max_tokens) = max_tokens else {
        return budget;
    };
    let half = (max_tokens / 2) as i64;
    if budget <= half {
        budget
    } else {
        half.max(minimum)
    }
}

// =============================================================================
// Boundary parsers for strict typed dialect options
// =============================================================================

pub fn parse_opt_bool(map: &Map<String, Value>, key: &str) -> Result<Option<bool>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(other) => Err(AiError::invalid_request(format!(
            "Invalid option `{key}`: expected boolean, got {other}"
        ))),
    }
}

pub fn parse_opt_i64(map: &Map<String, Value>, key: &str) -> Result<Option<i64>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_i64().map(Some).ok_or_else(|| {
            AiError::invalid_request(format!("Invalid option `{key}`: expected integer, got {n}"))
        }),
        Some(other) => Err(AiError::invalid_request(format!(
            "Invalid option `{key}`: expected integer, got {other}"
        ))),
    }
}

pub fn parse_opt_f64(map: &Map<String, Value>, key: &str) -> Result<Option<f64>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_f64().map(Some).ok_or_else(|| {
            AiError::invalid_request(format!("Invalid option `{key}`: expected number, got {n}"))
        }),
        Some(other) => Err(AiError::invalid_request(format!(
            "Invalid option `{key}`: expected number, got {other}"
        ))),
    }
}

pub fn parse_opt_str<'a>(map: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(other) => Err(AiError::invalid_request(format!(
            "Invalid option `{key}`: expected string, got {other}"
        ))),
    }
}

pub fn parse_opt_obj<'a>(
    map: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a Map<String, Value>>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(o)) => Ok(Some(o)),
        Some(other) => Err(AiError::invalid_request(format!(
            "Invalid option `{key}`: expected object, got {other}"
        ))),
    }
}
