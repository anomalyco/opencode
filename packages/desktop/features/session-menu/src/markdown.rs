//! Converts an export's message list into a Markdown conversation transcript for Copy as
//! Markdown. Only visible user prompts and assistant text parts are kept, in order; reasoning,
//! tools, system and synthetic messages, attachment contents, and metadata stay out.

use opencode_kit::model::{Message, Part};
use serde_json::Value;

/// The visible user/assistant conversation of an export's `messages` as Markdown, or `None` when
/// nothing is visible yet.
pub fn conversation_markdown(messages: &[Value]) -> Option<String> {
    let mut out = String::new();
    for message in messages {
        if let Some((role, body)) = section(message) {
            push(&mut out, role, &body);
        }
    }
    finish(out)
}

/// The visible user/assistant conversation of a fixture transcript as Markdown, or `None` when
/// nothing is visible yet.
pub fn transcript_markdown(messages: &[Message]) -> Option<String> {
    let mut out = String::new();
    for message in messages {
        match message {
            Message::User { text, id } => {
                let files = opencode_kit::model::user_files(id);
                let body = prompt(&text.to_string(), files.iter().map(|file| file.name.as_str()));
                if !body.is_empty() {
                    push(&mut out, opencode_i18n::t!("rune.session.copyMarkdown.role.user"), &body);
                }
            }
            Message::Assistant(assistant) => {
                let body = assistant
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::Text { text } => Some(visible(&text.to_string())),
                        _ => None,
                    })
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if !body.is_empty() {
                    push(&mut out, opencode_i18n::t!("rune.session.copyMarkdown.role.assistant"), &body);
                }
            }
            _ => {}
        }
    }
    finish(out)
}

fn push(out: &mut String, role: &str, body: &str) {
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str("## ");
    out.push_str(role);
    out.push_str("\n\n");
    out.push_str(body);
}

fn finish(mut out: String) -> Option<String> {
    (!out.is_empty()).then(|| {
        out.push('\n');
        out
    })
}

fn section(message: &Value) -> Option<(&'static str, String)> {
    match message["type"].as_str()? {
        "user" => {
            let files = message["files"].as_array().into_iter().flatten().filter_map(|file| file["name"].as_str());
            let body = prompt(message["text"].as_str().unwrap_or_default(), files);
            (!body.is_empty()).then(|| (opencode_i18n::t!("rune.session.copyMarkdown.role.user"), body))
        }
        "assistant" => {
            let body = message["content"]
                .as_array()?
                .iter()
                .filter(|part| part["type"].as_str() == Some("text"))
                .filter_map(|part| part["text"].as_str())
                .map(visible)
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            (!body.is_empty()).then(|| (opencode_i18n::t!("rune.session.copyMarkdown.role.assistant"), body))
        }
        _ => None,
    }
}

/// Include attachment names only. A path or embedded URI must never become a Markdown link.
fn prompt<'a>(text: &str, names: impl Iterator<Item = &'a str>) -> String {
    let mut body = visible(text);
    for name in names.map(opencode_kit::path::basename).filter(|name| !name.is_empty()) {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str("📎 `");
        body.push_str(&name.replace(['`', '\r', '\n'], " "));
        body.push('`');
    }
    body
}

/// Text with surrounding blank lines trimmed, keeping Markdown and code indentation intact.
fn visible(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    text.trim_matches(|c| c == '\n' || c == '\r').to_owned()
}
