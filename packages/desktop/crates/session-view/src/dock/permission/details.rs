use opencode_i18n::t;
use opencode_kit::model::{PermissionAutomation, PermissionInput, capitalize};
use rune::{Direction, El, TextStyle, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::syntax;
use crate::palette::Pal;

pub(super) const HINT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
/// Shell commands and automation scripts.
pub(super) const CODE: TextStyle = TextStyle::new(13.0, 440.0).mono().lh(20.0).tracking(-0.04);
const KV_KEY_W: f32 = 84.0;

/// What the tool does, in Desktop's words (`settings.permissions.tool.<action>.description`).
/// Desktop has none for `shell` (its key is still `bash`), so a command shows the tool's name.
pub fn description(action: &str) -> Option<&'static str> {
    Some(match action {
        "read" => opencode_i18n::t!("settings.permissions.tool.read.description"),
        "edit" => opencode_i18n::t!("settings.permissions.tool.edit.description"),
        "glob" => opencode_i18n::t!("settings.permissions.tool.glob.description"),
        "grep" => opencode_i18n::t!("settings.permissions.tool.grep.description"),
        "list" => opencode_i18n::t!("settings.permissions.tool.list.description"),
        "bash" => opencode_i18n::t!("settings.permissions.tool.bash.description"),
        "task" => opencode_i18n::t!("settings.permissions.tool.task.description"),
        "skill" => opencode_i18n::t!("settings.permissions.tool.skill.description"),
        "lsp" => opencode_i18n::t!("settings.permissions.tool.lsp.description"),
        "todowrite" => opencode_i18n::t!("settings.permissions.tool.todowrite.description"),
        "webfetch" => opencode_i18n::t!("settings.permissions.tool.webfetch.description"),
        "websearch" => opencode_i18n::t!("settings.permissions.tool.websearch.description"),
        "external_directory" => {
            opencode_i18n::t!("settings.permissions.tool.external_directory.description")
        }
        "doom_loop" => opencode_i18n::t!("settings.permissions.tool.doom_loop.description"),
        _ => return None,
    })
}

/// The approval covers future runs of the named automation rather than a single invocation.
pub fn automation_question(action: &str) -> String {
    let action = action.trim();
    match action {
        "" => t!("rune.permission.allowAutomation").to_owned(),
        "read" => t!("rune.permission.automationRead").to_owned(),
        _ => t!("rune.permission.automation", action = action),
    }
}

fn question(action: &str, count: usize) -> String {
    let action = action.trim();
    match action {
        "" => t!("notification.permission.title"),
        "shell" | "bash" if count > 1 => t!("rune.permission.commands"),
        "shell" | "bash" => t!("rune.permission.command"),
        "read" if count > 1 => t!("rune.permission.reads"),
        "read" => t!("rune.permission.read"),
        "edit" if count > 1 => t!("rune.permission.edits"),
        "edit" => t!("rune.permission.edit"),
        "external_directory" => t!("rune.permission.directory"),
        "webfetch" => t!("rune.permission.fetch"),
        "websearch" => t!("rune.permission.search"),
        "glob" => t!("rune.permission.glob"),
        "grep" => t!("rune.permission.grep"),
        "skill" => t!("rune.permission.skill"),
        "question" => t!("rune.permission.question"),
        "todowrite" => t!("rune.permission.todos"),
        "task" | "subagent" => t!("rune.permission.task"),
        _ => return t!("rune.permission.tool", action = action),
    }
    .to_owned()
}

/// Only shell commands and automation source are executable. Paths, URLs and tool
/// arguments are ordinary rows, even when they share a scroll area with code.
pub(super) enum DetailKind {
    Summary,
    Text,
    Kv { label: String, value: String },
    Target,
    Code,
}

pub(super) struct DetailLine {
    pub(super) text: String,
    kind: DetailKind,
}

impl DetailLine {
    fn new(text: String, kind: DetailKind) -> Self {
        Self { text, kind }
    }

    fn kv(label: impl Into<String>, value: impl Into<String>) -> Self {
        let label = label.into();
        let value = value.into();
        let text = format!("{label}: {value}");
        Self { text, kind: DetailKind::Kv { label, value } }
    }
}

#[inline(never)]
pub(super) fn permission_patterns_list(
    p: &Pal,
    action: &str,
    lines: Vec<DetailLine>,
    limit: f32,
) -> (El, El) {
    let list = col()
        .key("permission-pattern-list")
        .w_full()
        .gap(6.0)
        .children(lines.into_iter().enumerate().map(|(i, line)| detail_row(p, action, i, line)));
    (col().w_full().max_h(limit).scroll_edge_fade(12.0), list)
}

fn detail_row(p: &Pal, action: &str, index: usize, line: DetailLine) -> El {
    let key = format!("pattern-{index}");
    match line.kind {
        DetailKind::Summary => {
            text(line.text).key(key).font(HINT).color(p.muted).wrap_anywhere().dir(Direction::Auto)
        }
        DetailKind::Text => {
            text(line.text).key(key).font(HINT).color(p.text).wrap_anywhere().dir(Direction::Auto)
        }
        DetailKind::Kv { label, value } => row()
            .key(key)
            .w_full()
            .gap(12.0)
            .items_start()
            .child(
                text(label)
                    .w(KV_KEY_W)
                    .font(HINT)
                    .color(p.muted)
                    .wrap_anywhere()
                    .dir(Direction::Ltr),
            )
            .child(
                text(value)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .font(HINT)
                    .color(p.text)
                    .wrap_anywhere()
                    .dir(Direction::Ltr),
            ),
        DetailKind::Code => syntax::code_text(p, key, &line.text, "bash", CODE),
        DetailKind::Target => {
            let words = text(line.text).key(key).font(HINT).color(p.text).wrap_anywhere();
            let glyph = match action {
                "read" | "edit" => &ic::FILE_DOCUMENT,
                "external_directory" | "list" => &ic::FOLDER,
                "webfetch" => &ic::GLOBE,
                "websearch" | "glob" | "grep" => &ic::MAGNIFYING_GLASS,
                _ => return words.dir(Direction::Auto),
            };
            let dir = if action == "websearch" { Direction::Auto } else { Direction::Ltr };
            row()
                .w_full()
                .gap(8.0)
                .child(el().size(20.0, 20.0).center().child(icon(glyph, 16.0).color(p.icon_muted)))
                .child(words.shrink().min_w(0.0).dir(dir))
        }
    }
}

fn push_resources(lines: &mut Vec<DetailLine>, is_shell: bool, resources: Vec<String>) {
    if resources.is_empty() {
        return;
    }
    if is_shell {
        lines.push(DetailLine::new(resources.join("\n"), DetailKind::Code));
    } else {
        lines.extend(resources.into_iter().map(|resource| DetailLine::new(resource, DetailKind::Target)));
    }
}

pub(super) struct DetailsInput<'a> {
    pub(super) action: &'a str,
    pub(super) who: Option<&'a str>,
    pub(super) message: String,
    pub(super) input: Option<&'a PermissionInput>,
    pub(super) expanded: bool,
    pub(super) resources: Vec<String>,
    pub(super) automation: Option<&'a PermissionAutomation>,
    pub(super) schedule: Option<String>,
}

#[inline(never)]
pub(super) fn build_permission_details(
    DetailsInput {
        action,
        who,
        message,
        input,
        expanded,
        resources,
        automation,
        schedule,
    }: DetailsInput<'_>,
) -> (String, Vec<DetailLine>, String) {
    let title = match input {
        _ if automation.is_some() => automation_question(action),
        Some(PermissionInput::Publish { title, .. }) => {
            t!("rune.permission.publish", title = crate::tools::plain::one_line(title))
        }
        _ => question(action, resources.len()),
    };
    let args = match input {
        Some(PermissionInput::Arguments(args)) => args.as_slice(),
        _ => &[],
    };
    let mut lines = Vec::new();
    if !message.is_empty() {
        lines.push(DetailLine::new(message, DetailKind::Text));
    }
    let is_shell = matches!(action, "shell" | "bash");
    let wildcard_is_scope = is_shell || action == "external_directory";
    if let Some(job) = automation {
        let name = match (job.name.is_empty(), schedule) {
            (false, Some(when)) => format!("{} · {when}", job.name),
            (false, None) => job.name.clone(),
            (true, Some(when)) => when,
            (true, None) => String::new(),
        };
        if !name.is_empty() {
            lines.push(DetailLine::new(name, DetailKind::Text));
        }
        let has_command = !job.command.trim().is_empty();
        let has_code = !job.code.trim().is_empty();
        let has_prompt = !job.prompt.trim().is_empty();
        if has_command {
            lines.push(DetailLine::new(job.command.clone(), DetailKind::Code));
        }
        if has_prompt {
            lines.push(DetailLine::new(job.prompt.clone(), DetailKind::Text));
        }
        let has_input = !args.is_empty();
        lines.extend(args.iter().map(|(key, value)| DetailLine::kv(key, value)));
        let placeholder = !wildcard_is_scope && resources == ["*"] && (has_command || has_prompt || has_input);
        // Code automations request the catch-all followed by scoped ask rules.
        // Those rules still need approval at run time, even if the script mentions them.
        if has_code && let [scope, asks @ ..] = resources.as_slice() && scope == "*" {
            let target = match action {
                "read" => t!("rune.permission.allFiles"),
                _ => t!("rune.permission.allResources"),
            };
            lines.push(DetailLine::new(target.to_owned(), DetailKind::Target));
            if !asks.is_empty() {
                lines.push(DetailLine::new(
                    t!("rune.permission.stillAsk", patterns = asks.join(", ")),
                    DetailKind::Summary,
                ));
            }
        } else if !placeholder {
            // Keep shell scopes visible unless the command already shows them verbatim.
            // A literal `*` must match the entire command.
            let remaining = resources
                .into_iter()
                .filter(|r| {
                    let shown = if r == "*" {
                        job.command == "*"
                    } else {
                        job.command.contains(r.as_str())
                    };
                    !(is_shell && has_command && shown)
                })
                .collect();
            push_resources(&mut lines, is_shell, remaining);
        }
    } else if let Some(PermissionInput::Publish { title, provider, destination, visibility }) = input {
        if expanded {
            lines.push(DetailLine::kv("action", action));
            lines.push(DetailLine::kv("title", title));
            push_resources(&mut lines, false, resources);
        } else {
            let target = destination
                .strip_prefix(provider)
                .and_then(|s| s.strip_prefix(':'))
                .unwrap_or(destination);
            let target = crate::media::parse::middle_truncate(target, 22);
            match visibility.as_str() {
                "private" => lines.push(DetailLine::new(
                    t!("rune.permission.private", destination = target),
                    DetailKind::Summary,
                )),
                "public" => lines.push(DetailLine::new(
                    t!("rune.permission.public", destination = target),
                    DetailKind::Summary,
                )),
                _ => push_resources(&mut lines, false, resources),
            }
        }
    } else {
        if expanded {
            lines.push(DetailLine::kv("action", action));
            lines.extend(args.iter().map(|(key, value)| DetailLine::kv(key, value)));
        } else if !args.is_empty() {
            let summary = args
                .iter()
                .map(|(key, value)| {
                    let label = capitalize(&key.replace('_', " "));
                    match label.strip_suffix(" id") {
                        Some(name) => format!("{name} ID: {value}"),
                        None if key == "id" => format!("ID: {value}"),
                        None => format!("{label}: {value}"),
                    }
                })
                .collect::<Vec<_>>()
                .join("  ·  ");
            lines.push(DetailLine::new(summary, DetailKind::Summary));
        }
        // Tool-wide requests (questions, todos, MCP calls) use "*" in place of a target.
        // Keep actual patterns such as a glob of "*" and shell/external_directory "*" visible.
        let placeholder = !wildcard_is_scope
            && resources == ["*"]
            && (input.is_some() || matches!(action, "question" | "todowrite"));
        if !placeholder {
            push_resources(&mut lines, is_shell, resources);
        }
    }
    let said = {
        let mut parts = Vec::with_capacity(lines.len() + usize::from(who.is_some()));
        if let Some(who) = who {
            parts.push(who);
        }
        parts.extend(lines.iter().map(|line| line.text.as_str()));
        parts.join(". ")
    };
    (title, lines, said)
}
