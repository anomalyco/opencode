//! Lenient JSON parsing for projects, sessions, message parts, and transcript pages.

use serde_json::Value;

use super::{
    Assistant, BrowserGrant, Compaction, Message, ModelRef, Part, Project, Retry, SessionInfo,
    StepError, Tokens, ToolStatus, i, inbox, keep_tool_error, keep_tool_output, keep_tool_output_owned,
    keep_tool_ran, model_of, notice, parse_attachments, parse_user_attachments, s, set_user_comments,
    set_user_created, set_user_files, strings, tool,
};

pub fn parse_projects(v: &Value) -> Vec<Project> {
    let list = v.as_array().or_else(|| v["data"].as_array());
    list.into_iter().flatten().filter_map(crate::project::parse_project).collect()
}

pub fn parse_session(p: &Value) -> SessionInfo {
    SessionInfo {
        id: s(&p["id"]),
        parent: p["parentID"].as_str().map(str::to_owned),
        project: s(&p["projectID"]),
        title: s(&p["title"]),
        directory: s(&p["location"]["directory"]),
        updated: i(&p["time"]["updated"]),
        model: ModelRef::parse(&p["model"]),
        cost: p["cost"].as_f64().unwrap_or(0.0),
        idle: p["time"]["idle"].as_i64(),
        viewed: p["time"]["viewed"].as_i64(),
        busy: p["time"]["busy"].as_i64(),
        agent: s(&p["agent"]),
        created: i(&p["time"]["created"]),
        outcome: p["outcome"].as_str().map(str::to_owned),
        revert: p["revert"]["messageID"].as_str().map(str::to_owned),
        archived: p["time"]["archived"].as_i64(),
        metadata: p["metadata"].clone(),
        browser: BrowserGrant::of(&p["permissions"]),
    }
}

pub fn parse_sessions(v: &Value) -> Vec<SessionInfo> {
    v["data"].as_array().or_else(|| v.as_array()).into_iter().flatten().map(parse_session).collect()
}

pub(super) fn tool_title(name: &str, input: &Value) -> String {
    let get = |k: &str| input[k].as_str().map(str::to_owned);
    let short = |p: String| if p.split(crate::path::SEPARATORS).count() > 3 { crate::path::tail(&p, 2).to_owned() } else { p };
    let t = match name {
        "shell" | "bash" => get("description").or_else(|| get("command")),
        "read" | "write" | "edit" => get("filePath").or_else(|| get("path")).map(short),
        "grep" | "glob" => get("pattern"),
        "task" | "subagent" => get("description").or_else(|| get("prompt")),
        "webfetch" => get("url"),
        "skill" => get("name").or_else(|| get("id")),
        _ => None,
    };
    let t = t.unwrap_or_default();
    let line = t.lines().next().unwrap_or("").trim().to_owned();
    if line.chars().count() > 120 { line.chars().take(119).collect::<String>() + "…" } else { line }
}

fn tool_status(v: &Value) -> ToolStatus {
    match v.as_str().unwrap_or("") {
        "completed" => ToolStatus::Completed,
        "error" | "failed" => ToolStatus::Error,
        "running" => ToolStatus::Running,
        _ => ToolStatus::Pending,
    }
}

fn parse_part(c: &Value) -> Option<Part> {
    Some(match c["type"].as_str()? {
        "text" => Part::Text { text: s(&c["text"]) },
        "reasoning" => Part::Reasoning {
            text: s(&c["text"]),
            started: i(&c["time"]["created"]),
            completed: c["time"]["completed"].as_i64(),
        },
        "tool" => {
            let name = s(&c["name"]);
            let input = c["state"]["input"].clone();
            let mut metadata = c["state"]["metadata"].clone();
            keep_tool_error(&mut metadata, &c["state"]["error"]);
            keep_tool_output(&mut metadata, &c["state"]["content"]);
            keep_tool_ran(&mut metadata, &c["time"]);
            Part::Tool {
                id: s(&c["id"]),
                title: tool_title(&name, &input),
                name,
                status: tool_status(&c["state"]["status"]),
                input,
                files: parse_attachments(&c["state"]["content"]),
                metadata,
            }
        }
        _ => return None,
    })
}

pub fn parse_message(m: &Value) -> Option<Message> {
    let id = s(&m["id"]);
    Some(match m["type"].as_str()? {
        "user" => {
            inbox::forget_inbox_payload(&id);
            let files = parse_user_attachments(&m["files"]);
            if !files.is_empty() {
                set_user_files(&id, files);
            }
            let text = s(&m["text"]);
            // The mentions' offsets count from the user's own words (`request.ts`), which quotes
            // lead since opencode#66247.
            let (text, aligned) = quoted_text(&id, text, &m["metadata"]);
            crate::mention::record(&id, &text, m);
            if !aligned {
                crate::mention::set_user_mentions(&id, Vec::new());
            }
            if let Some(at) = m["time"]["created"].as_i64() {
                set_user_created(&id, at);
            }
            Message::User { text, id }
        }
        "assistant" => {
            let content = m["content"].as_array().map_or(&[][..], Vec::as_slice);
            let mut parts = Vec::with_capacity(content.len());
            let mut text_phases = Vec::new();
            for c in content {
                if let Some(part) = parse_part(c) {
                    if matches!(part, Part::Text { .. })
                        && let Some(phase) = super::TextPhase::parse(&c["native"]["phase"])
                    {
                        text_phases.push((parts.len(), phase));
                    }
                    parts.push(part);
                }
            }
            text_phases.shrink_to_fit();
            Message::Assistant(Assistant {
                id,
                completed: m["time"]["completed"].as_i64(),
                parts: parts.into(),
                text_phases,
                cost: m["cost"].as_f64().unwrap_or(0.0),
                tokens: m["tokens"].is_object().then(|| Tokens::parse(&m["tokens"])),
                error: m["error"]["message"].as_str().map(str::to_owned),
                failure: StepError::parse(&m["error"]),
                retry: Retry::parse(&m["retry"]),
                created: i(&m["time"]["created"]),
                first_token: m["time"]["firstToken"].as_i64(),
                streamed: m["time"]["streamed"].as_i64(),
                model: model_of(&m["model"]),
                agent: m["agent"].as_str().filter(|a| !a.is_empty()).map(str::to_owned),
                changed: strings(&m["snapshot"]["files"]),
            })
        }
        "shell" => Message::Note {
            text: format!("$ {}", s(&m["command"])),
            failed: m["status"] == "timeout" || (m["status"] == "exited" && m["exit"].as_i64().is_some_and(|e| e != 0)),
            step: Box::new(tool::shell_step(&id, m)),
            id,
        },
        "compaction" => Message::Compaction(Compaction::parse(m)),
        _ => return notice::parse(m),
    })
}

/// A user message's text as its bubble shows it (Desktop's `readPromptPresentation`): without
/// the `Attached file:` lines and quotes it carries for the model, which show as cards over it
/// (see `mention::user_path_attachments` and [`super::user_comments`]); the typed text when they
/// aren't where Desktop puts them (`composer/request.ts`: the quotes before the user's words,
/// the rest after them; everything after them before opencode#66247). False when it is the
/// typed text, which the message's mention offsets don't index.
fn quoted_text(id: &str, text: String, metadata: &Value) -> (String, bool) {
    let Some((display, comments)) = crate::quote::parse_metadata(metadata) else { return (text, true) };
    let refs = crate::mention::path_attachments(metadata).unwrap_or_default();
    if comments.is_empty() && refs.is_empty() {
        return (text, true);
    }
    let refs: Vec<String> = refs.iter().map(|r| format!("Attached file: `{}`", r.path)).collect();
    let typed = [false, true].into_iter().find_map(|legacy| crate::quote::typed_text(&text, &refs, &comments, legacy)).map(str::to_owned);
    set_user_comments(id, comments);
    match typed {
        Some(typed) => (typed, true),
        None => (display, false),
    }
}

/// Messages in chronological order from one `desc` page.
pub fn parse_messages(v: &Value) -> Vec<Message> {
    let mut list: Vec<&Value> = v["data"].as_array().into_iter().flatten().collect();
    // By `time.created`, then id. A steered prompt keeps the id it was sent with but takes its
    // delivery time, so it sorts after the work it waited behind, as the server orders it.
    list.sort_by(|a, b| (i(&a["time"]["created"]), a["id"].as_str()).cmp(&(i(&b["time"]["created"]), b["id"].as_str())));
    list.into_iter().filter_map(parse_message).collect()
}

fn take_str(v: Option<&mut Value>) -> String {
    match v.map(Value::take) {
        Some(Value::String(s)) => s,
        _ => String::new(),
    }
}

fn take_strings(v: Option<&mut Value>) -> Vec<String> {
    let Some(arr) = v.and_then(Value::as_array_mut) else { return Vec::new() };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr.drain(..) {
        if let Value::String(s) = item {
            out.push(s);
        }
    }
    out.shrink_to_fit();
    out
}

fn parse_part_owned(mut c: Value) -> Option<Part> {
    let ty = c["type"].as_str()?;
    Some(match ty {
        "text" => Part::Text { text: take_str(c.get_mut("text")) },
        "reasoning" => {
            let started = i(&c["time"]["created"]);
            let completed = c["time"]["completed"].as_i64();
            Part::Reasoning { text: take_str(c.get_mut("text")), started, completed }
        }
        "tool" => {
            let id = take_str(c.get_mut("id"));
            let name = take_str(c.get_mut("name"));
            let status = tool_status(&c["state"]["status"]);
            let mut input = Value::Null;
            let mut metadata = Value::Null;
            let mut files = Vec::new();
            if let Some(st) = c.get_mut("state") {
                input = st.get_mut("input").map(Value::take).unwrap_or(Value::Null);
                metadata = st.get_mut("metadata").map(Value::take).unwrap_or(Value::Null);
                keep_tool_error(&mut metadata, &st["error"]);
                if let Some(content) = st.get_mut("content") {
                    files = parse_attachments(content);
                    keep_tool_output_owned(&mut metadata, content);
                }
            }
            keep_tool_ran(&mut metadata, &c["time"]);
            let title = tool_title(&name, &input);
            Part::Tool { id, title, name, status, input, files, metadata }
        }
        _ => return None,
    })
}

/// Owned variant of [`parse_message`]: moves text, tool `input`, `metadata`, and single-item
/// tool output strings directly out of `m` instead of deep-cloning every JSON tree while `m` is
/// still live.
pub fn parse_message_owned(mut m: Value) -> Option<Message> {
    let ty = m["type"].as_str()?;
    Some(match ty {
        "user" => {
            let id = take_str(m.get_mut("id"));
            inbox::forget_inbox_payload(&id);
            let files = parse_user_attachments(&m["files"]);
            if !files.is_empty() {
                set_user_files(&id, files);
            }
            let text = take_str(m.get_mut("text"));
            let (text, aligned) = quoted_text(&id, text, &m["metadata"]);
            crate::mention::record(&id, &text, &m);
            if !aligned {
                crate::mention::set_user_mentions(&id, Vec::new());
            }
            if let Some(at) = m["time"]["created"].as_i64() {
                set_user_created(&id, at);
            }
            Message::User { text, id }
        }
        "assistant" => {
            let id = take_str(m.get_mut("id"));
            let completed = m["time"]["completed"].as_i64();
            let created = i(&m["time"]["created"]);
            let first_token = m["time"]["firstToken"].as_i64();
            let streamed = m["time"]["streamed"].as_i64();
            let cost = m["cost"].as_f64().unwrap_or(0.0);
            let tokens = m["tokens"].is_object().then(|| Tokens::parse(&m["tokens"]));
            let failure = StepError::parse(&m["error"]);
            let error = match m.get_mut("error").and_then(|e| e.get_mut("message")).map(Value::take) {
                Some(Value::String(s)) => Some(s),
                _ => None,
            };
            let retry = Retry::parse(&m["retry"]);
            let model = model_of(&m["model"]);
            let agent = match m.get_mut("agent").map(Value::take) {
                Some(Value::String(s)) if !s.is_empty() => Some(s),
                _ => None,
            };
            let changed = take_strings(m.get_mut("snapshot").and_then(|sn| sn.get_mut("files")));
            let raw_content = m.get_mut("content").and_then(Value::as_array_mut).map(std::mem::take).unwrap_or_default();
            let mut parts = Vec::with_capacity(raw_content.len());
            let mut text_phases = Vec::new();
            for c in raw_content {
                let phase = super::TextPhase::parse(&c["native"]["phase"]);
                if let Some(part) = parse_part_owned(c) {
                    if matches!(part, Part::Text { .. }) && let Some(phase) = phase {
                        text_phases.push((parts.len(), phase));
                    }
                    parts.push(part);
                }
            }
            text_phases.shrink_to_fit();
            Message::Assistant(Assistant {
                id, completed, parts: parts.into(), text_phases, cost, tokens, error, failure,
                retry, created, first_token, streamed, model, agent, changed,
            })
        }
        _ => return parse_message(&m),
    })
}

/// Owned variant of [`parse_messages`]: moves each message's strings and JSON trees out by
/// ownership and drops the remaining wrapper immediately so large tool payloads and inline
/// screenshots aren't held twice in RAM.
pub fn parse_messages_owned(mut v: Value) -> Vec<Message> {
    let mut list = v.get_mut("data").and_then(Value::as_array_mut).map(std::mem::take).unwrap_or_default();
    drop(v);
    list.sort_by(|a, b| (i(&a["time"]["created"]), a["id"].as_str()).cmp(&(i(&b["time"]["created"]), b["id"].as_str())));
    let mut out: Vec<Message> = list.into_iter().filter_map(parse_message_owned).collect();
    out.shrink_to_fit();
    out
}
