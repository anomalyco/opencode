//! Non-generic visibility predicate, route classification, and cache-key hashing outlined from [`super`].

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{HistoryDetails, ToolSummary};
use rune_knobs::Knobs;

use super::{
    Call, Ctx, as_flat_execute, busy, chrome, codemode, console, execute, files, log, media,
    output_len, trigger_inner, websearch_has_urls,
};
use crate::TimelineHost;
use crate::detail::Detail;
use crate::disclosure::Disclosures;
use crate::palette::Pal;

#[derive(Clone, Copy)]
pub(super) enum ToolRoute {
    ErrorCard,
    Wait,
    ShellMessage,
    Shell,
    FlatExecute,
    ScriptTool,
    CodemodeSearch,
    CodemodeLlm,
    Files,
    RepeatedRead,
    Read,
    Search,
    Webfetch,
    Websearch,
    Skill,
    Media,
    Mcp,
    Generic,
}

pub(super) trait ToolsOps: 'static {
    fn knobs(&self) -> &Knobs;
    fn reduced_motion(&self) -> bool;
    fn software_decorative_reduced(&self) -> bool;
    fn session_directory(&self, session: &str) -> Option<&str>;
    fn timeline_detail(&self) -> Detail;
    fn springing(&self) -> bool;
    fn full_codemode(&self, session: &str) -> bool;
    fn flatten_code_mode(&self) -> bool;
    fn expanded(&self) -> &Disclosures;
    fn tool_row_action_version(&self, id: &str) -> u64;
    fn history_details(&self, session: &str, c: &Call<'_>) -> Option<HistoryDetails>;
    fn shown_calls(&self, id: &str) -> (usize, usize);
    fn can_view_code(&self, session: &str, id: &str) -> bool;
    fn shell_output_version(&self) -> u64;
    fn shell_output(&self, shell: &str) -> Option<&str>;
    fn finished_shell_stamp(&self, session: &str, shell: &str) -> Option<console::FinishedShellStamp>;
    fn copied_stamp_containing(&self, needle: &str) -> u64;
    fn media_shows_body(&self, cx: Ctx<'_>, c: &Call<'_>) -> bool;
    fn mcp_expandable(&self, session: &str, sum: &ToolSummary, name: &str, repeat: Option<u64>) -> bool;
}

const _: Option<&dyn ToolsOps> = None;

impl<S: TimelineHost> ToolsOps for S {
    fn knobs(&self) -> &Knobs { <S as TimelineHost>::knobs(self) }
    fn reduced_motion(&self) -> bool { <S as TimelineHost>::reduced_motion(self) }
    fn software_decorative_reduced(&self) -> bool { <S as TimelineHost>::software_decorative_reduced(self) }
    fn session_directory(&self, session: &str) -> Option<&str> { <S as TimelineHost>::session_directory(self, session) }
    fn timeline_detail(&self) -> Detail { <S as TimelineHost>::timeline_detail(self) }
    fn springing(&self) -> bool { crate::disclosure::springing(self) }
    fn full_codemode(&self, session: &str) -> bool { <S as TimelineHost>::full_codemode(self, session) }
    fn flatten_code_mode(&self) -> bool { <S as TimelineHost>::flatten_code_mode(self) }
    fn expanded(&self) -> &Disclosures { <S as TimelineHost>::expanded(self) }
    fn tool_row_action_version(&self, id: &str) -> u64 { <S as TimelineHost>::tool_row_action_version(self, id) }
    fn history_details(&self, session: &str, c: &Call<'_>) -> Option<HistoryDetails> {
        if !console::console_open(self, c) { return None; }
        crate::history::tool_owner(self, session, c.id).map(|a| a.details())
    }
    fn shown_calls(&self, id: &str) -> (usize, usize) { execute::shown_calls(self, id) }
    fn can_view_code(&self, session: &str, id: &str) -> bool { execute::can_view_code(self, session, id) }
    fn shell_output_version(&self) -> u64 { <S as TimelineHost>::shell_output_version(self) }
    fn shell_output(&self, shell: &str) -> Option<&str> { <S as TimelineHost>::shell_output(self, shell) }
    fn finished_shell_stamp(&self, session: &str, shell: &str) -> Option<console::FinishedShellStamp> { console::finished_shell_stamp(self, session, shell) }
    fn copied_stamp_containing(&self, needle: &str) -> u64 { crate::copied::stamp_containing(self, needle) }
    fn media_shows_body(&self, cx: Ctx<'_>, c: &Call<'_>) -> bool { media::shows_body(self, cx, c) }
    fn mcp_expandable(&self, session: &str, sum: &ToolSummary, name: &str, repeat: Option<u64>) -> bool {
        codemode::mcp_expandable(self, session, sum, name, repeat)
    }
}

#[inline(never)]
pub(super) fn normalize_shell_ctx<'a>(cx: Ctx<'a>, c: &Call<'_>) -> (Ctx<'a>, bool) {
    let is_shell_msg = c.summary().shell_message;
    let cx = if is_shell_msg { Ctx { live: true, ..cx } } else { cx };
    (cx, is_shell_msg)
}

#[inline(never)]
pub(super) fn has_media_call(calls: &[Call<'_>]) -> bool {
    calls.iter().any(|c| media::media_tool(c.name).is_some())
}

fn display_open(s: &dyn ToolsOps, cx: Ctx<'_>, c: &Call<'_>, opens: bool) -> bool {
    chrome::display_of_in(s.expanded(), s.timeline_detail(), cx.live, c, opens).open()
}

fn current_output_len(s: &dyn ToolsOps, c: &Call<'_>) -> usize {
    match console::follow(c, |_| false).and_then(|(id, _)| s.shell_output(id)).filter(|out| !out.is_empty()) {
        Some(live) => live.len(),
        None => output_len(c),
    }
}

#[inline(never)]
pub(super) fn shows_body_inner(s: &dyn ToolsOps, cx: Ctx<'_>, c: &Call<'_>, after_changes: bool) -> bool {
    let (cx, is_shell_msg) = normalize_shell_ctx(cx, c);
    if c.shows_error_card() {
        let default = c.is_script_error() || chrome::default_open_in(s.timeline_detail(), c);
        return s
            .expanded()
            .get_prefixed("tool:", c.id)
            .map_or(default, crate::disclosure::Disclosure::is_open);
    }
    match c.name {
        "wait" => display_open(s, cx, c, true),
        "shell" if is_shell_msg => {
            trigger_inner::shell_message_failed(c)
                || current_output_len(s, c) > log::INLINE
                || display_open(s, cx, c, true)
        }
        "shell" | "bash" => current_output_len(s, c) > log::INLINE || display_open(s, cx, c, true),
        "execute" => {
            (c.script_failed() && !c.summary().job_id_is_non_null())
                || (s.full_codemode(cx.session)
                    && !s.flatten_code_mode()
                    && execute::shows_flat_body(&as_flat_execute(c), after_changes))
        }
        "edit" | "multiedit" | "write" | "patch" | "apply_patch" => files::draws_card(c),
        "websearch" => {
            let opens = !busy(c.status, cx.live) && (output_len(c) > 8192 || websearch_has_urls(c));
            display_open(s, cx, c, opens)
        }
        name if media::media_tool(name).is_some() => s.media_shows_body(cx, c),
        name if crate::turns::codemode::split_tool_namespace(name).is_some() => {
            let sum = c.summary();
            let opens = s.mcp_expandable(cx.session, sum, name, sum.repeat_count());
            display_open(s, cx, c, opens)
        }
        _ => false,
    }
}

#[inline(never)]
pub(super) fn classify_tool(s: &dyn ToolsOps, cx: Ctx<'_>, c: &Call<'_>, is_shell_msg: bool) -> ToolRoute {
    if c.shows_error_card() {
        return ToolRoute::ErrorCard;
    }
    match c.name {
        "wait" => ToolRoute::Wait,
        "shell" if is_shell_msg => ToolRoute::ShellMessage,
        "shell" | "bash" => ToolRoute::Shell,
        // Under `full_codemode`, keep scripts as one flat Execute block (`tool-display.tsx:84,102`,
        // `opencode#67434`); a stopped flat script draws as completed rather than failed.
        "execute" if s.full_codemode(cx.session) && !s.flatten_code_mode() => ToolRoute::FlatExecute,
        "execute" => ToolRoute::ScriptTool,
        crate::turns::codemode::CODEMODE_SEARCH_TOOL => ToolRoute::CodemodeSearch,
        crate::turns::codemode::CODEMODE_LLM_TOOL => ToolRoute::CodemodeLlm,
        "edit" | "multiedit" | "write" | "patch" | "apply_patch" => ToolRoute::Files,
        "read" if c.summary().repeat_count().is_some() => ToolRoute::RepeatedRead,
        "read" => ToolRoute::Read,
        "list" | "glob" | "grep" => ToolRoute::Search,
        "webfetch" => ToolRoute::Webfetch,
        "websearch" => ToolRoute::Websearch,
        "skill" => ToolRoute::Skill,
        name if media::media_tool(name).is_some() => ToolRoute::Media,
        name if crate::turns::codemode::split_tool_namespace(name).is_some() => ToolRoute::Mcp,
        _ => ToolRoute::Generic,
    }
}

#[inline(never)]
pub(super) fn cached_version(
    s: &dyn ToolsOps,
    p: &Pal,
    cx: Ctx<'_>,
    calls: &[Call<'_>],
    (after_changes, tag): (bool, (u8, u64)),
) -> u64 {
    let mut h = DefaultHasher::new();
    let full_codemode = s.full_codemode(cx.session);
    let flatten = s.flatten_code_mode();
    let flat = full_codemode && !flatten;
    chrome::begin_cached_hash(
        &mut h,
        &chrome::CachedHashHeader {
            cx,
            p,
            knobs: s.knobs(),
            reduced_motion: s.reduced_motion(),
            software_decorative_reduced: s.software_decorative_reduced(),
            session_dir: s.session_directory(cx.session),
            detail: s.timeline_detail(),
            springing: s.springing(),
            full_codemode,
            flatten,
            after_changes,
            tag,
        },
    );
    let expanded = s.expanded();
    let any_touched = !expanded.none_touched();
    for c in calls {
        trigger_inner::hash_call_identity(&mut h, c, s.tool_row_action_version(c.id));
        // Keep the memo root and keyboard focus when a preview becomes full.
        if crate::history::placeholder(c) {
            s.history_details(cx.session, c).hash(&mut h);
        }
        if flat && c.name == "execute" {
            s.shown_calls(c.id).hash(&mut h);
        } else if (flatten || c.is_script_error()) && let Some(sid) = c.summary().source_call_id() {
            s.can_view_code(cx.session, sid).hash(&mut h);
        }
        if let Some((id, _)) = console::follow(c, |_| false) {
            (
                true,
                s.shell_output_version(),
                s.shell_output(id).map(str::len),
                s.finished_shell_stamp(cx.session, id),
            )
                .hash(&mut h);
        } else {
            false.hash(&mut h);
        }
        if any_touched {
            chrome::hash_call_disclosures(&mut h, expanded, cx.session, c.id);
        }
        s.copied_stamp_containing(c.id).hash(&mut h);
    }
    h.finish()
}
