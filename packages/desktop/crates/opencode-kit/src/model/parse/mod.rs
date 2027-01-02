//! Lenient JSON parsing for projects, sessions, message parts, and transcript pages.

pub(in crate::model) mod lenient;
mod session_wire;
mod wire;

pub use wire::{MessageStub, MessageStubKind, WireMessagePage, parse_fixture_json, parse_fixture_reader, parse_wire_page};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use wire::{WIRE_PAGE_PARALLEL_MIN_BYTES, parse_wire_page_shared};

use serde_json::Value;

use super::{
    Assistant, AssistantCold, Compaction, Message, ModelRef, OptParentId, OptTimestamp,
    PackedTokens, Part, Project, ProseText, ReasoningText, Retry, SessionCold, SessionInfo, SessionOutcome,
    SharedStr, StepError, TextPhase, Tokens, ToolPayload, ToolStatus, i, inbox, intern_agent,
    intern_agent_opt, intern_directory, intern_model_opt, intern_parent_opt, intern_project, model_of, notice,
    parse_attachments, s, set_user_comments, set_user_created, strings, tool,
};

pub fn parse_projects(v: &Value) -> Vec<Project> {
    let list = v.as_array().or_else(|| v["data"].as_array());
    list.into_iter().flatten().filter_map(crate::project::parse_project).collect()
}

pub(super) fn parse_fork_source(v: &Value) -> OptParentId {
    intern_parent_opt(v["sessionID"].as_str().filter(|s| !s.is_empty()))
}

/// Whether a wire `revert` object holds a snapshot and at least one reverted file, so replacing
/// it with `files: false` would restore those files on the server.
pub fn revert_has_files(v: &Value) -> bool {
    v["snapshot"].as_str().is_some_and(|s| !s.is_empty())
        && v["files"].as_array().is_some_and(|f| !f.is_empty())
}

pub fn parse_session(p: &Value) -> SessionInfo {
    let (outcome, custom_outcome) = SessionOutcome::parse(p["outcome"].as_str());
    let revert = p["revert"]["messageID"].as_str().map(Box::<str>::from);
    let archived = OptTimestamp::from_option(p["time"]["archived"].as_i64());
    let id = p["id"].as_str().unwrap_or("");
    let marker = &p["metadata"]["codemodeAgent"];
    let codemode_run = intern_parent_opt(
        (marker["childID"].as_str() == Some(id))
            .then(|| marker["runID"].as_str())
            .flatten()
            .filter(|run| !run.is_empty()),
    );
    let mut info = SessionInfo {
        id: SharedStr::new(id),
        parent: intern_parent_opt(p["parentID"].as_str()),
        project: intern_project(p["projectID"].as_str().unwrap_or("")),
        title: Box::from(p["title"].as_str().unwrap_or("")),
        directory: intern_directory(p["location"]["directory"].as_str().unwrap_or("")),
        updated: i(&p["time"]["updated"]),
        model: intern_model_opt(ModelRef::parse(&p["model"])),
        cost: p["cost"].as_f64().unwrap_or(0.0),
        idle: OptTimestamp::from_option(p["time"]["idle"].as_i64()),
        viewed: OptTimestamp::from_option(p["time"]["viewed"].as_i64()),
        busy: OptTimestamp::from_option(p["time"]["busy"].as_i64()),
        agent: intern_agent_opt(p["agent"].as_str().unwrap_or("")),
        created: i(&p["time"]["created"]),
        outcome,
        cold: SessionCold::pack(revert, custom_outcome, archived, parse_fork_source(&p["fork"]), codemode_run),
    };
    info.set_revert_files(revert_has_files(&p["revert"]));
    info.set_workspace_id(p["location"]["workspaceID"].as_str().map(Box::from));
    info
}

pub fn parse_sessions(v: &Value) -> Vec<SessionInfo> {
    let Some(arr) = v["data"].as_array().or_else(|| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(parse_session(item));
    }
    out
}

pub(super) fn tool_status_str(s: &str) -> ToolStatus {
    match s {
        "completed" => ToolStatus::Completed,
        "error" | "failed" => ToolStatus::Error,
        "running" => ToolStatus::Running,
        _ => ToolStatus::Pending,
    }
}

fn tool_status(v: &Value) -> ToolStatus {
    tool_status_str(v.as_str().unwrap_or(""))
}

fn parse_part(c: &Value) -> Option<Part> {
    Some(match c["type"].as_str()? {
        "text" => Part::Text { text: ProseText::live(s(&c["text"])) },
        "reasoning" => {
            let completed = OptTimestamp::from_option(c["time"]["completed"].as_i64());
            let raw = c["text"].as_str().unwrap_or("");
            let text = if completed.is_some() {
                ReasoningText::settled(raw)
            } else {
                ReasoningText::live(raw.to_owned())
            };
            Part::Reasoning {
                text,
                started: i(&c["time"]["created"]),
                completed,
            }
        }
        "tool" => {
            let name = c["name"].as_str().unwrap_or("");
            let state = &c["state"];
            let content = &state["content"];
            let err = state["error"]["message"].as_str().or_else(|| state["error"].as_str()).map(Box::from);
            let ran = c["time"]["ran"].as_i64().or_else(|| c["time"]["created"].as_i64());
            let status = tool_status(&state["status"]);
            let settled = matches!(status, ToolStatus::Completed | ToolStatus::Error);
            let payload = ToolPayload::from_values_settled(
                name,
                &state["input"],
                &state["metadata"],
                tool::extract_tool_output(content),
                err,
                ran,
                settled,
            );
            Part::tool(
                c["id"].as_str().unwrap_or(""),
                name,
                status,
                parse_attachments(content),
                payload,
            )
        }
        _ => return None,
    })
}

pub fn parse_message(m: &Value) -> Option<Message> {
    let id = s(&m["id"]);
    Some(match m["type"].as_str()? {
        "user" => {
            inbox::forget_inbox_payload(&id);
            super::attachment::record_user_files(&id, &m["files"]);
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
            Message::User { text: ProseText::live(text), id }
        }
        "assistant" => {
            let content = m["content"].as_array().map_or(&[][..], Vec::as_slice);
            let mut parts = Vec::with_capacity(content.len());
            let mut text_phases = Vec::new();
            for c in content {
                if let Some(part) = parse_part(c) {
                    if matches!(part, Part::Text { .. })
                        && let Some(phase) = TextPhase::parse(&c["native"]["phase"])
                    {
                        text_phases.push((parts.len(), phase));
                    }
                    parts.push(part);
                }
            }
            text_phases.shrink_to_fit();
            Message::Assistant(assistant_of(m, parts, text_phases))
        }
        "shell" => Message::Note {
            text: format!("$ {}", s(&m["command"])),
            failed: m["status"] == "timeout"
                || (m["status"] == "exited" && m["exit"].as_i64().is_some_and(|e| e != 0)),
            step: Box::new(tool::shell_step(&id, m)),
            id,
        },
        "compaction" => Message::Compaction(Compaction::parse(m)),
        _ => return notice::parse(m),
    })
}

pub(super) fn assistant_of(
    m: &Value,
    mut parts: Vec<Part>,
    text_phases: Vec<(usize, TextPhase)>,
) -> Assistant {
    let completed = m["time"]["completed"].as_i64();
    if completed.is_some() {
        for p in &mut parts {
            match p {
                Part::Text { text } => text.settle(),
                Part::Reasoning { text, .. } => text.settle(),
                Part::Tool(_) => {}
            }
        }
    }
    let mut cold = AssistantCold {
        text_phases,
        error: m["error"]["message"].as_str().map(str::to_owned),
        failure: StepError::parse(&m["error"]),
        retry: Retry::parse(&m["retry"]),
        changed: strings(&m["snapshot"]["files"]),
        tokens_overflow: None,
    };
    let tokens = PackedTokens::pack_with_cold(
        m["tokens"].is_object().then(|| Tokens::parse(&m["tokens"])),
        &mut cold,
    );
    Assistant {
        id: s(&m["id"]),
        completed: OptTimestamp::from_option(completed),
        parts: parts.into(),
        cost: m["cost"].as_f64().unwrap_or(0.0),
        tokens,
        created: i(&m["time"]["created"]),
        first_token: OptTimestamp::from_option(m["time"]["firstToken"].as_i64()),
        streamed: OptTimestamp::from_option(m["time"]["streamed"].as_i64()),
        model: model_of(&m["model"]),
        agent: m["agent"].as_str().filter(|a| !a.is_empty()).map(intern_agent),
        cold: Assistant::box_cold(cold),
    }
}

fn quoted_text(id: &str, text: String, metadata: &Value) -> (String, bool) {
    let Some((display, comments)) = crate::quote::parse_metadata(metadata) else {
        return (text, true);
    };
    let refs = crate::mention::path_attachments(metadata).unwrap_or_default();
    if comments.is_empty() && refs.is_empty() {
        return (text, true);
    }
    let refs: Vec<String> = refs.iter().map(|r| format!("Attached file: `{}`", r.path)).collect();
    let typed = [false, true]
        .into_iter()
        .find_map(|legacy| crate::quote::typed_text(&text, &refs, &comments, legacy))
        .map(str::to_owned);
    set_user_comments(id, comments);
    match typed {
        Some(typed) => (typed, true),
        None => (display, false),
    }
}

/// Messages in chronological order from one `desc` page.
pub fn parse_messages(v: &Value) -> Vec<Message> {
    let mut list: Vec<&Value> = v["data"].as_array().into_iter().flatten().collect();
    list.sort_by(|a, b| {
        (i(&a["time"]["created"]), a["id"].as_str())
            .cmp(&(i(&b["time"]["created"]), b["id"].as_str()))
    });
    let mut out: Vec<Message> = list.into_iter().filter_map(parse_message).collect();
    let last = out.len().saturating_sub(1);
    for (idx, m) in out.iter_mut().enumerate() {
        if idx < last && let Message::User { text, .. } = m {
            text.settle();
        }
    }
    out
}