//! Markdown transcript export, matching the cli-rs TUI's full format
//! (`packages/cli-rs/crates/tui/src/routes/session/actions.rs:709-788`) with thinking and tools
//! enabled.

use std::fmt::Write as _;

use serde_json::Value;

/// The year range `opencode_util::time::Date` accepts: outside it the TUI shows `Invalid Date`
/// and falls back to epoch 0 for a missing title.
const MIN_YEAR: i32 = (i32::MIN >> 13) + 1;
const MAX_YEAR: i32 = (i32::MAX >> 13) - 1;

/// Renders an export's `{ info, messages }` as the TUI's full Markdown transcript.
pub fn render(info: &Value, messages: &[Value]) -> String {
    let mut out = String::new();
    let time = |key: &str| locale_string(info["time"][key].as_f64().unwrap_or(f64::NAN));
    write!(
        out,
        "# {}\n\n**Session ID:** {}\n**Created:** {}\n**Updated:** {}\n\n---\n\n",
        title(info),
        info["id"].as_str().unwrap_or_default(),
        time("created"),
        time("updated"),
    )
    .ok();
    for (index, body) in messages.iter().filter_map(message_markdown).enumerate() {
        if index > 0 {
            out.push_str("\n\n---\n\n");
        }
        out.push_str(&body);
    }
    out.push('\n');
    out
}

fn title(info: &Value) -> String {
    if let Some(title) = info["title"].as_str().filter(|title| !title.is_empty()) {
        return title.to_owned();
    }
    let kind = if info["parentID"].as_str().is_some_and(|id| !id.is_empty()) { "Child" } else { "New" };
    let created = info["time"]["created"].as_f64().map(|ms| ms as i64);
    let iso = created.and_then(iso_utc).or_else(|| iso_utc(0)).unwrap_or_default();
    format!("{kind} session - {iso}")
}

fn year_label(year: i32) -> String {
    match year {
        0..=9999 => format!("{year:04}"),
        year => format!("{year:+05}"),
    }
}

/// UTC ISO-8601 (`%Y-%m-%dT%H:%M:%S%.3fZ`), the TUI's fallback timestamp.
fn iso_utc(ms: i64) -> Option<String> {
    let time = rune::LocalTime::at_offset(ms, 0);
    if !(MIN_YEAR..=MAX_YEAR).contains(&time.year) {
        return None;
    }
    Some(format!(
        "{}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year_label(time.year),
        time.month,
        time.day,
        time.hour,
        time.minute,
        time.second,
        ms.rem_euclid(1000)
    ))
}

/// The TUI's `locale_string`: local time as `M/D/YYYY, H:MM:SS AM/PM`; `Invalid Date` when
/// missing or out of range.
fn locale_string(ms: f64) -> String {
    if !ms.is_finite() {
        return "Invalid Date".to_owned();
    }
    let ms = ms as i64;
    let utc = rune::LocalTime::at_offset(ms, 0);
    if !(MIN_YEAR..=MAX_YEAR).contains(&utc.year) {
        return "Invalid Date".to_owned();
    }
    let time = rune::LocalTime::at(ms);
    let hour = (time.hour + 11) % 12 + 1;
    let meridiem = if time.hour < 12 { "AM" } else { "PM" };
    format!(
        "{}/{}/{}, {hour}:{:02}:{:02} {meridiem}",
        time.month,
        time.day,
        year_label(time.year),
        time.minute,
        time.second
    )
}

fn message_markdown(message: &Value) -> Option<String> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    match message["type"].as_str()? {
        "user" => Some(format!("## User\n\n{}", text(&message["text"]))),
        "shell" => Some(format!(
            "## Shell\n\n```\n$ {}\n{}\n```",
            text(&message["command"]),
            text(&message["output"]["output"]),
        )),
        "assistant" => {
            let content: Vec<String> = message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| match item["type"].as_str() {
                    Some("text") => text(&item["text"]),
                    Some("reasoning") => format!("_Thinking:_\n\n{}", text(&item["text"])),
                    _ => tool_markdown(item),
                })
                .collect();
            (!content.is_empty()).then(|| format!("## Assistant\n\n{}", content.join("\n\n")))
        }
        _ => None,
    }
}

fn tool_markdown(item: &Value) -> String {
    let state = &item["state"];
    let input = match &state["input"] {
        Value::String(input) => input.clone(),
        Value::Null if state.get("input").is_none() => "undefined".to_owned(),
        input => serde_json::to_string_pretty(input).unwrap_or_default(),
    };
    let output = match state["status"].as_str() {
        Some("error") => state["error"]["message"].as_str().unwrap_or_default().to_owned(),
        Some("streaming" | "running") => String::new(),
        _ => state["content"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|entry| match entry["type"].as_str() {
                Some("text") => entry["text"].as_str().unwrap_or_default().to_owned(),
                _ => entry["name"].as_str().or_else(|| entry["uri"].as_str()).unwrap_or_default().to_owned(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
    };
    format!("**Tool: {}**\n\n**Input:**\n```json\n{input}\n```\n\n{output}", item["name"].as_str().unwrap_or_default())
}
