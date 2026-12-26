use opencode_api::generated::{CommandInfo, PromptInputSkillAttachment};
use opencode_api::js::is_whitespace;
use serde_json::Value;

use crate::catalog::{Catalog, Start, builtin};
use crate::content::{PromptPart, link_reference, prompt_content_to_parts};
use crate::error::Failure;
use crate::translate::{StartKind, TurnStart};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub uri: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slash {
    pub name: String,
    pub args: String,
}

#[derive(Debug, Clone)]
pub struct Prepared {
    pub start: TurnStart,
    pub text: String,
    pub files: Vec<File>,
    pub synthetic: Vec<String>,
    pub slash: Option<Slash>,
    pub command: Option<CommandInfo>,
    /// A `/skill` prompt sends its text with the skill attached, as an `@skill` mention does elsewhere.
    pub skills: Vec<PromptInputSkillAttachment>,
}

pub async fn prepare(catalog: &Catalog, content: &[Value]) -> Result<Prepared, Failure> {
    let empty = |block: &Value, key: &str| block.get(key).and_then(Value::as_str).is_none_or(str::is_empty);
    if content.iter().any(|block| {
        block.get("type").and_then(Value::as_str) == Some("image") && empty(block, "data") && empty(block, "uri")
    }) {
        return Err(Failure::invalid_request("image content has no data or uri", Some("prompt")));
    }
    let parts =
        futures_util::future::join_all(prompt_content_to_parts(content).into_iter().map(reference_unreadable_file))
            .await;
    let visible: Vec<&PromptPart> = parts
        .iter()
        .filter(|part| {
            !matches!(part, PromptPart::Text { synthetic: true, .. } | PromptPart::Text { ignored: true, .. })
        })
        .collect();
    let text = visible
        .iter()
        .filter_map(|part| match part {
            PromptPart::Text { text, .. } => Some(text.as_str()),
            PromptPart::File { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let slash = detect_slash_command(&text);
    let id = opencode_api::id::message();
    let command =
        slash.as_ref().and_then(|slash| catalog.commands.iter().find(|command| command.name == slash.name).cloned());
    let kind = match slash.as_ref().and_then(|slash| builtin(&slash.name)) {
        Some(Start::Compaction) => StartKind::Compaction,
        None if command.is_some() => StartKind::Command,
        None => StartKind::Input,
    };
    Ok(Prepared {
        start: TurnStart { kind, id },
        files: visible
            .iter()
            .filter_map(|part| match part {
                PromptPart::File { url, filename, .. } => Some(File { uri: url.clone(), name: filename.clone() }),
                PromptPart::Text { .. } => None,
            })
            .collect(),
        synthetic: parts
            .iter()
            .filter_map(|part| match part {
                PromptPart::Text { text, synthetic: true, .. } => Some(text.clone()),
                _ => None,
            })
            .collect(),
        command,
        skills: catalog
            .skills
            .iter()
            .filter(|skill| slash.as_ref().is_some_and(|slash| slash.name == skill.id.0))
            .map(|skill| PromptInputSkillAttachment { id: skill.id.clone(), mention: None })
            .collect(),
        slash,
        text,
    })
}

/// A `file:` part that cannot be read becomes a text reference to its URI.
async fn reference_unreadable_file(part: PromptPart) -> PromptPart {
    let PromptPart::File { url, filename, .. } = &part else { return part };
    if !url.starts_with("file://") {
        return part;
    }
    let readable = match opencode_api::js::parse_url(url).ok().and_then(|url| url.to_file_path().ok()) {
        Some(path) => tokio::task::spawn_blocking(move || readable(&path)).await.unwrap_or(false),
        None => false,
    };
    if readable {
        return part;
    }
    link_reference(filename.as_deref(), url)
}

/// `access(path, R_OK)`: directories count as readable.
fn readable(path: &std::path::Path) -> bool {
    if path.is_dir() {
        return std::fs::read_dir(path).is_ok();
    }
    std::fs::File::open(path).is_ok()
}

// JavaScript's white space, for `trim` and `/\s+/`: a byte order mark is one, U+0085 is not.
// Arguments keep their own newlines and spacing; only the separator after the name is dropped.
fn detect_slash_command(text: &str) -> Option<Slash> {
    let value = text.trim_matches(is_whitespace);
    let rest = value.strip_prefix('/')?;
    let name = rest.split(is_whitespace).next().filter(|name| !name.is_empty())?;
    let after = rest[name.len()..].trim_start_matches(|ch| is_whitespace(ch) && ch != '\n');
    let args = after.strip_prefix('\n').unwrap_or(after).to_owned();
    Some(Slash { name: name.to_owned(), args })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_slash_command_keeps_arguments_verbatim() {
        let case = |input| detect_slash_command(input).map(|slash| (slash.name, slash.args));
        let s = |name: &str, args: &str| Some((name.to_owned(), args.to_owned()));
        assert_eq!(
            case("/review def greet():\n    return \"hello  world\""),
            s("review", "def greet():\n    return \"hello  world\"")
        );
        assert_eq!(case("/review\n  indented first line"), s("review", "  indented first line"));
        assert_eq!(case("/review  \r\n  indented"), s("review", "  indented"));
        assert_eq!(case("/review\n\n  keep blank line"), s("review", "\n  keep blank line"));
        assert_eq!(case("/review   two  spaces"), s("review", "two  spaces"));
        assert_eq!(case("/review"), s("review", ""));
        assert_eq!(case("/"), None);
        assert_eq!(case("hello"), None);
        assert_eq!(case("\u{feff}/review\u{feff}\n  bom \u{3000}"), s("review", "  bom"));
        assert_eq!(case("/review\u{0085}x arg"), s("review\u{0085}x", "arg"));
    }
}
