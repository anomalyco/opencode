//! Expandable finished background Code Mode script notice rows (`NoticeKind::Job` with
//! `script: Some(outcome)`), both tiled (`Timeline icon tiles` ON) and classic (OFF / grouped).
//!
//! When either the originating `execute` call's code/output or the synthetic completion notice's
//! `<background-result>` body is available, the row becomes an interactive disclosure with a quiet
//! `▸`/`▾` chevron and instant row hover highlight. Opening folds in [`crate::tools::script_console`]
//! (reusing `ConsoleOutput`'s card, scroll viewport, and copy buttons with JS/JSON syntax highlight
//! and JSON pretty-printing from `tools::details`) inside a collapsible nested rail.

use std::borrow::Cow;

use opencode_kit::model::{Message, Notice, NoticeKind, Outcome, Part, ToolPayload, ToolStatus, Transcript};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Transition, col, el, row, text};

use super::event_row::{self, Mark};
use super::tiles::{self, TileKind, TileOpts};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{NESTED_GAP, UI, UI_MED, align_baseline, arrow, hover_none, nested_collapsible, readable};

struct ScriptSummary {
    first_line: Option<String>,
    has_code: bool,
    has_call_result: bool,
}

pub(crate) fn outcome_label(outcome: Outcome) -> String {
    match outcome {
        Outcome::Error => opencode_i18n::t!("ui.sessionTimeline.notice.failed", actor = "Script"),
        Outcome::Cancelled => opencode_i18n::t!("ui.sessionTimeline.notice.cancelled", actor = "Script"),
        Outcome::Completed => opencode_i18n::t!("ui.sessionTimeline.notice.finished", actor = "Script"),
    }
}

/// Matches the server's backgrounded `execute` call placeholder (`packages/core/src/codemode/job.ts:30`).
fn is_backgrounded_placeholder(job_id: &str, trimmed: &str) -> bool {
    !job_id.is_empty()
        && trimmed
            .strip_prefix("Script ")
            .and_then(|r| r.strip_prefix(job_id))
            .is_some_and(|r| r.starts_with(" is still running;"))
}

fn is_ignorable_result(job_id: &str, check: &str) -> bool {
    check.is_empty() || check == "undefined" || is_backgrounded_placeholder(job_id, check)
}

fn clean_text<'a>(raw: &'a str, job_id: &str) -> Option<Cow<'a, str>> {
    match crate::tools::plain::clean(raw) {
        Cow::Borrowed(s) => {
            let trimmed = s.trim_matches('\n').trim_end();
            (!is_ignorable_result(job_id, trimmed.trim())).then_some(Cow::Borrowed(trimmed))
        }
        Cow::Owned(mut s) => {
            let trimmed = s.trim_matches('\n').trim_end();
            if is_ignorable_result(job_id, trimmed.trim()) {
                return None;
            }
            if s.starts_with('\n') {
                return Some(Cow::Owned(trimmed.to_owned()));
            }
            s.truncate(trimmed.len());
            Some(Cow::Owned(s))
        }
    }
}

fn has_clean_text(raw: Option<&str>, job_id: &str) -> bool {
    let Some(raw) = raw else { return false };
    let check = raw.trim();
    if is_ignorable_result(job_id, check) {
        return false;
    }
    !raw.contains(['\u{1b}', '\u{9b}']) || clean_text(raw, job_id).is_some()
}

fn with_script_call<R>(
    t: &Transcript,
    job_id: &str,
    f: impl FnOnce(&str, &ToolStatus, &ToolPayload) -> R,
) -> Option<R> {
    if job_id.is_empty() {
        return None;
    }
    t.messages
        .iter()
        .rev()
        .filter_map(|m| match m {
            Message::Assistant(a) => Some(&a.parts),
            Message::Note { step, .. } => Some(&step.parts),
            _ => None,
        })
        .flat_map(|parts| parts.iter().rev())
        .find_map(|p| match p {
            Part::Tool(t)
                if t.name == "execute" && t.payload.summary().job_id_str() == Some(job_id) =>
            {
                Some((&*t.id, &t.status, &t.payload))
            }
            _ => None,
        })
        .map(|(id, status, payload)| f(id, status, payload))
}

mod ops {
    use opencode_kit::model::{Inbox, Transcript};

    use crate::TimelineHost;

    pub(super) trait ScriptNoticeOps: 'static {
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript));
        fn inbox_for(&self, session: &str) -> Option<&Inbox>;
    }

    const _: Option<&dyn ScriptNoticeOps> = None;

    impl<S: TimelineHost> ScriptNoticeOps for S {
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) {
            let _ = <S as TimelineHost>::with_transcript(self, session, f);
        }

        fn inbox_for(&self, session: &str) -> Option<&Inbox> {
            <S as TimelineHost>::inbox_for(self, session)
        }
    }
}

#[inline]
fn with_transcript<R>(
    s: &dyn ops::ScriptNoticeOps,
    session: &str,
    f: impl FnOnce(&Transcript) -> R,
) -> Option<R> {
    let mut out = None;
    let mut f = Some(f);
    s.visit_transcript(session, &mut |t| {
        if let Some(f) = f.take() {
            out = Some(f(t));
        }
    });
    out
}

/// First non-blank line and availability flags for the `execute` call that started script job
/// `id`, without parsing `input` JSON while the notice stays collapsed.
#[inline(never)]
fn script_summary(s: &dyn ops::ScriptNoticeOps, session: &str, id: &str) -> ScriptSummary {
    with_transcript(s, session, |t| {
        with_script_call(t, id, |cid, status, payload| {
            let sum = payload.summary();
            let first_line = sum.input.code_first_line().map(crate::tools::plain::one_line);
            let has_code = sum.input.has_code;
            let has_call_result = !has_code && {
                let has_err = sum.error().is_some_and(|e| !e.is_empty()) && *status == ToolStatus::Error;
                let has_out = if *status == ToolStatus::Running {
                    let call = crate::tools::Call::from_payload(cid, "execute", status, payload);
                    has_clean_text(Some(&crate::tools::output(&call)), id)
                } else {
                    sum.has_clean_output() && !sum.is_bg_placeholder()
                };
                has_err || has_out
            };
            ScriptSummary { first_line, has_code, has_call_result }
        })
    })
    .flatten()
    .unwrap_or(ScriptSummary { first_line: None, has_code: false, has_call_result: false })
}

fn extract_code(payload: &ToolPayload) -> Option<String> {
    let inp = payload.input();
    let raw = inp["code"].as_str()?;
    // Most code has no `\r`: borrow it as-is; otherwise fold `\r\n` and lone `\r` in one pass.
    let norm: Cow<'_, str> = if raw.contains('\r') { normalize_newlines(raw).into() } else { raw.into() };
    let trimmed = norm.trim_matches('\n').trim_end();
    (!trimmed.trim().is_empty()).then(|| trimmed.to_owned())
}

/// Single-pass `\r\n` / `\r` -> `\n` (same result as `.replace("\r\n", "\n").replace('\r', "\n")`).
fn normalize_newlines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('\r') {
        out.push_str(&rest[..i]);
        out.push('\n');
        rest = &rest[i + 1..];
        rest = rest.strip_prefix('\n').unwrap_or(rest);
    }
    out.push_str(rest);
    out
}

fn extract_call_result(
    cid: &str,
    status: &ToolStatus,
    payload: &ToolPayload,
    job_id: &str,
    is_err: bool,
) -> Option<(String, bool)> {
    let call = crate::tools::Call::from_payload(cid, "execute", status, payload);
    // Includes Completed + metadata.error, where script_output_text suppresses the report.
    if let Some(error) = crate::tools::execute_error(&call) {
        return clean_text(&error, job_id).map(|text| (text.into_owned(), true));
    }
    let out = crate::tools::script_output_text(&call);
    let text = match clean_text(&out, job_id)? {
        Cow::Borrowed(b) if b.len() == out.len() => out,
        cow => cow.into_owned(),
    };
    Some((text, is_err))
}

#[inline(never)]
fn script_code(s: &dyn ops::ScriptNoticeOps, session: &str, id: &str) -> Option<String> {
    with_transcript(s, session, |t| with_script_call(t, id, |_, _, payload| extract_code(payload)).flatten())
        .flatten()
}

#[inline(never)]
fn script_result(
    s: &dyn ops::ScriptNoticeOps,
    session: &str,
    job_id: &str,
    outcome: Outcome,
    notice_body: Option<&str>,
) -> Option<(String, bool)> {
    let is_err = outcome == Outcome::Error;
    if let Some(body) = notice_body.and_then(|b| clean_text(b, job_id)) {
        return Some((body.into_owned(), is_err));
    }
    with_transcript(s, session, |t| {
        with_script_call(t, job_id, |cid, status, payload| {
            extract_call_result(cid, status, payload, job_id, is_err)
        })
        .flatten()
    })
    .flatten()
}

#[inline(never)]
fn notice_body_lookup(
    s: &dyn ops::ScriptNoticeOps,
    session: &str,
    notice_id: &str,
) -> Option<String> {
    let from_msg = with_transcript(s, session, |t| {
        t.messages.iter().rev().find_map(|m| match m {
            Message::Notice(Notice { id, kind: NoticeKind::Job { body: Some(b), .. } })
                if id == notice_id =>
            {
                Some(b.to_string())
            }
            _ => None,
        })
    })
    .flatten();
    if from_msg.is_some() {
        return from_msg;
    }
    s.inbox_for(session).and_then(|inbox| {
        inbox.waiting_notices().find_map(|n| match &n.kind {
            NoticeKind::Job { body: Some(b), .. } if n.id == notice_id => Some(b.to_string()),
            _ => None,
        })
    })
}

pub(super) fn disclosure_arrow(p: &Pal, open: bool, h: f32) -> El {
    let a = el()
        .key("arrow")
        .w(16.0)
        .h(h)
        .center()
        .transition(Transition::none())
        .child(arrow(p, open));
    if open || hover_none() { a } else { a.group_opacity(0.0, 1.0) }
}

fn disclosure_arrow_slot(p: &Pal, open: bool, expandable: bool, h: f32) -> El {
    let a = disclosure_arrow(p, open, h)
        .opacity(if expandable { 1.0 } else { 0.0 })
        .opacity_motion(opencode_ui::roll::SLIDE);
    if expandable { a } else { a.inert().a11y_hidden() }
}

#[derive(Clone, Copy)]
struct ScriptCtx<'a> {
    session: &'a str,
    notice_id: &'a str,
    job_id: &'a str,
    outcome: Outcome,
    notice_body: Option<&'a str>,
}

enum NoticeStyle {
    Tiled(TileOpts),
    Classic,
}

fn command_line(p: &Pal, c: String, expandable: bool, base_font: rune::TextStyle) -> El {
    let code_font = tiles::CODE_LINE;
    let line = text(c).key("command").dir(rune::Direction::Ltr).font(code_font).color(p.text).truncate_fade();
    let line = if expandable { line.shrink().min_w(0.0) } else { readable(p, line).shrink().min_w(0.0) };
    align_baseline(line, base_font, code_font)
}

fn disclosure_body<S: TimelineHost>(
    s: &S,
    p: &Pal,
    ctx: ScriptCtx<'_>,
    key: String,
    fold_row: String,
    hold: String,
    shutting: bool,
) -> El {
    let ScriptCtx { session, notice_id, job_id, outcome, notice_body } = ctx;
    let is_err = outcome == Outcome::Error;
    let from_notice = notice_body.and_then(|b| clean_text(b, job_id)).map(|t| (t.into_owned(), is_err));
    let need_result = from_notice.is_none();
    let (call_id, code, call_result) = s
        .with_transcript(session, |t| {
            with_script_call(t, job_id, |cid, status, payload| {
                let code = extract_code(payload);
                let res = need_result.then(|| extract_call_result(cid, status, payload, job_id, is_err)).flatten();
                (need_result.then(|| cid.to_owned()), code, res)
            })
        })
        .flatten()
        .unwrap_or((None, None, None));
    let result = from_notice.or(call_result);
    let (sess_c, job_c) = (session.to_owned(), job_id.to_owned());
    let copy_code = move |s: &mut S| script_code(s, &sess_c, &job_c);
    let (sess_r, nid_r, job_r) = (session.to_owned(), notice_id.to_owned(), job_id.to_owned());
    let copy_result = move |s: &mut S| {
        let nb = notice_body_lookup(s, &sess_r, &nid_r);
        script_result(s, &sess_r, &job_r, outcome, nb.as_deref()).map(|(t, _)| t)
    };
    let card = crate::tools::script_console(
        s,
        p,
        session,
        notice_id,
        call_id.as_deref(),
        code.as_deref(),
        result.as_ref().map(|(t, err)| (t.as_str(), *err)),
        copy_code,
        copy_result,
    );
    let collapse = crate::disclosure::collapse_in_row::<S>(key, false, fold_row, hold, 0.0);
    let body = crate::disclosure::reveal(s.knobs(), nested_collapsible(p, NESTED_GAP, card, collapse));
    crate::disclosure::body_slot(body, shutting)
}

struct NoticeHead {
    trigger: El,
    wrap_row: bool,
    press: Option<(String, String, String)>,
    open_args: Option<(String, String, String)>,
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn build_notice_head(
    p: &Pal,
    style: NoticeStyle,
    row_key: &str,
    outcome: Outcome,
    first_line: Option<String>,
    expandable: bool,
    key: &str,
    open: bool,
    shutting: bool,
) -> NoticeHead {
    let full_label = outcome_label(outcome);
    let (base_trigger, wrap_row, words) = match style {
        NoticeStyle::Tiled(opts) => {
            let pres = tiles::present_script(p, outcome, opts.status);
            let (title_el, words) = if let Some(c) = first_line {
                let words = [full_label.as_str(), " ", c.as_str()].concat();
                (command_line(p, c, expandable, UI), words)
            } else {
                let fallback = if pres.inline_verb.is_some() || pres.right_word.is_some() {
                    opencode_i18n::t!("ui.timeline.script.title")
                } else {
                    full_label.as_str()
                };
                let label_el = text(fallback).key("label").font(UI).color(p.muted).truncate_fade().shrink().min_w(0.0);
                (label_el, full_label)
            };
            let left = row()
                .key("left")
                .gap(6.0)
                .center_y()
                .shrink()
                .min_w(0.0)
                .children(pres.inline_verb.map(|v| text(v).key("verb").font(UI).color(p.muted)))
                .child(title_el)
                .child(disclosure_arrow_slot(p, open && expandable, expandable, 24.0));
            let slot_el = tiles::slot(p, opts, TileKind::Script, pres.tile_state);
            let right = tiles::right_meta(p, pres.right_word, None, None);
            (tiles::hoverable_row_line(p, "trigger", slot_el, left, right), false, words)
        }
        NoticeStyle::Classic => {
            let ink = super::notice_glyph::outcome_ink(p, outcome);
            let m = match outcome {
                Outcome::Error => Mark::Failed,
                Outcome::Cancelled => Mark::Stopped,
                Outcome::Completed => Mark::Completed,
            };
            let (label_el, cmd_el, words) = if let Some(c) = first_line {
                let words = [full_label.as_str(), " ", c.as_str()].concat();
                (text(full_label), Some(command_line(p, c, expandable, UI_MED)), words)
            } else {
                let label_el = text(full_label.as_str());
                (label_el, None, full_label)
            };
            // The label keeps its width; a long command gives way, cut by its fade.
            let mut kids = vec![label_el.key("label").font(UI_MED).color(ink)];
            if let Some(cmd) = cmd_el {
                kids.push(cmd);
            }
            kids.push(disclosure_arrow_slot(p, open && expandable, expandable, 16.0));
            // Symmetric `-4 pt` vertical overhang gives a `24 pt` hover pill while preserving the
            // `16 pt` classic notice layout height measured by `rhythm.rs`.
            let trigger = event_row::hoverable(
                p,
                row().key("trigger").gap(8.0).center_y().min_h(16.0).shrink().min_w(0.0).my(-4.0).py(4.0).transition(Transition::none()),
            )
            .child(event_row::mark(p, m, &words))
            .children(kids);
            (trigger, true, words)
        }
    };
    let body_shown = open || shutting;
    let (trigger, press, open_args) = if expandable {
        let owned = (key.to_owned(), row_key.to_owned(), [row_key, "/trigger"].concat());
        let args = body_shown.then(|| owned.clone());
        let trigger = base_trigger.role("button").label(words).expanded(open);
        (trigger, Some(owned), args)
    } else {
        let args = body_shown.then(|| (key.to_owned(), row_key.to_owned(), [row_key, "/trigger"].concat()));
        let trigger = base_trigger.hover(rune::Color::TRANSPARENT).disabled(true).focusable(false).role("status").label(words);
        (trigger, None, args)
    };
    NoticeHead { trigger, wrap_row, press, open_args }
}

#[inline(never)]
fn wrap_notice_head(trigger: El, wrap_row: bool, body: Option<El>) -> El {
    // Classic bounds `trigger` inside a full-width row rather than `self_start()` directly in
    // `col()` so its `truncate_fade()` leaf shrinks cleanly inside the timeline column.
    let head = if wrap_row { row().w_full().min_w(0.0).child(trigger) } else { trigger };
    let c = col().w_full().min_w(0.0).child(head);
    match body {
        Some(body) => c.child(body),
        None => c,
    }
}

fn render_notice<S: TimelineHost>(s: &S, p: &Pal, style: NoticeStyle, row_key: &str, ctx: ScriptCtx<'_>) -> El {
    let sum = script_summary(s, ctx.session, ctx.job_id);
    let expandable = sum.has_code || has_clean_text(ctx.notice_body, ctx.job_id) || sum.has_call_result;
    let (shutting, mut head) = with_prefixed_key("ev-", ctx.notice_id, |key| {
        let open = s.expanded().contains(key);
        let shutting = crate::disclosure::is_shutting(s, key);
        let head = build_notice_head(p, style, row_key, ctx.outcome, sum.first_line, expandable, key, open, shutting);
        (shutting, head)
    });
    if let Some((press_key, press_row, press_hold)) = head.press {
        head.trigger = head.trigger.on_press(crate::disclosure::set_in_row::<S>(press_key, false, press_row, press_hold, 0.0));
    }
    let body = head.open_args.map(|(key, fold_row, hold)| disclosure_body(s, p, ctx, key, fold_row, hold, shutting));
    wrap_notice_head(head.trigger, head.wrap_row, body)
}

/// Tiled finished background Code Mode script notice (`Timeline icon tiles` ON).
#[allow(clippy::too_many_arguments)]
pub(crate) fn tile<S: TimelineHost>(
    s: &S, p: &Pal, opts: TileOpts, session: &str, row_key: &str, n: &Notice, id: &str, outcome: Outcome, notice_body: Option<&str>,
) -> El {
    render_notice(s, p, NoticeStyle::Tiled(opts), row_key, ScriptCtx { session, notice_id: &n.id, job_id: id, outcome, notice_body })
}

/// Classic bare-mark finished background Code Mode script notice (`Timeline icon tiles` OFF, or
/// nested inside an expanded `ContextGroup`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn classic<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, row_key: &str, n: &Notice, id: &str, outcome: Outcome, notice_body: Option<&str>,
) -> El {
    render_notice(s, p, NoticeStyle::Classic, row_key, ScriptCtx { session, notice_id: &n.id, job_id: id, outcome, notice_body })
}
