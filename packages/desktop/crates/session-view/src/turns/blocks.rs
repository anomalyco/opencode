//! Standalone turn block renderers (`ThoughtRow`, `TimelineEventRow`, `AssistantContent`,
//! `SessionReadToolGroup`, `FileGroup`, `timeline-subagent`) and shared thought/file-run
//! layout helpers used by [`super::view::group`].

#[path = "blocks_inner.rs"]
mod inner;

pub(super) use inner::{
    GroupKind, ScriptChangeItem, StepItemHooks, WorkGroupPrep, classify_group, fill_script_changes,
    full_col, is_open_in, prepare_work_group, step_foot_in, step_item_in, with_apps_in,
};

use std::fmt::Write as _;

use rune::{El, col};

use super::view::group;
use super::{Calls, Step, script_change};
use crate::TimelineHost;
use crate::activity::{event_row, label as activity};
use crate::detail::Category;
use crate::palette::Pal;
use crate::style::{ThoughtStreamMeta, reasoning_in_row};
use crate::tools::script::ScriptOutputMeta;

/// Between a script and its own file changes inside an open group: 16 (`--timeline-gap-s`).
const SCRIPT_CHANGE_GAP: f32 = crate::timeline::rhythm::S;

/// Fixed-capacity UTF-8 stack writer for probe-only `&str` key lookups.
/// Falls back to a heap `String` via [`with_key`] whenever a formatted key exceeds 128 bytes,
/// so long keys never truncate or collide.
struct StackKey {
    buf: [u8; 128],
    len: usize,
    overflow: bool,
}

impl StackKey {
    #[inline]
    fn new() -> Self {
        Self {
            buf: [0u8; 128],
            len: 0,
            overflow: false,
        }
    }

    #[inline]
    fn as_str(&self) -> Option<&str> {
        if self.overflow {
            return None;
        }
        std::str::from_utf8(&self.buf[..self.len]).ok()
    }
}

impl std::fmt::Write for StackKey {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        if self.overflow || self.len.saturating_add(bytes.len()) > self.buf.len() {
            self.overflow = true;
            return Err(std::fmt::Error);
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

/// Formats `args` into a 128-byte stack buffer for probe-only `&str` lookups, falling back to
/// a heap `String` only when the formatted key exceeds 128 bytes.
#[inline]
pub(super) fn with_key<R>(args: std::fmt::Arguments<'_>, f: impl FnOnce(&str) -> R) -> R {
    let mut buf = StackKey::new();
    if std::fmt::write(&mut buf, args).is_ok()
        && let Some(s) = buf.as_str()
    {
        return f(s);
    }
    let owned = std::fmt::format(args);
    f(&owned)
}

/// Whether a `file_like` step draws a bordered file card (0 pt overhang) rather than a 28 pt
/// pending trigger (6 pt overhang). Every script `Step::Change` (both diff accordions and 32 pt
/// bordered `counts_row` cards, `timeline-next.css:54-65`) is a bordered card.
pub(super) fn file_step_is_card(st: &Step) -> bool {
    match st {
        Step::Change { .. } => true,
        st => st.tool_ref().is_some_and(|t| t.summary().draws_card()),
    }
}

/// Whether a run of `file_like` steps starts with a bordered card (0 pt top overhang).
pub fn file_run_head_is_card(steps: &[Step]) -> bool {
    let Some(first) = steps.first() else {
        return false;
    };
    if script_change(first) {
        file_step_is_card(first)
    } else {
        steps
            .iter()
            .take_while(|st| !script_change(st))
            .any(file_step_is_card)
    }
}

/// Whether any run of thoughts in `steps` is expanded with non-empty text.
pub(super) fn has_open_thought<S: TimelineHost>(s: &S, steps: &[Step]) -> bool {
    inner::has_open_thought_in(
        s.expanded(),
        s.timeline_detail().expanded(Category::Thinking),
        steps,
    )
}

/// Visual bottom overhang of a standalone `Block::Calls` row (`rhythm` expects `TRIGGER_INSET`).
fn calls_foot<S: TimelineHost, Id>(
    s: &S,
    session: &str,
    live: bool,
    kind: Calls,
    steps: &[Step],
    after_changes: bool,
    output_after: &std::collections::HashMap<String, ScriptOutputMeta<Id>>,
) -> f32 {
    let cx = crate::tools::Ctx {
        session,
        live,
        sticky: 0.0,
    };
    inner::calls_foot_in(
        kind,
        steps,
        !output_after.is_empty(),
        &|k| output_after.contains_key(k),
        &|| s.mcp_apps_enabled(session),
        &|c| crate::tools::shows_body_with(s, cx, c, after_changes),
    )
}

/// Thoughts one after another (`ThoughtRow`, anomalyco/opencode#66349): "Thought" and how long
/// they took together, opening to each in turn; one thought is the same row. Untouched, it opens
/// wherever Timeline detail expands thinking, live and settled alike. It reads Thinking while the
/// model is writing one of them (`live`, the turn runs), or while the row stands at the end of a
/// running turn (`thinking`: `TimelineRow.Thinking`). Its first thought's key holds it open or
/// shut (`row.tsx`: `group.refs[0].partID`), in a group and on its own row alike.
pub fn thoughts<S: TimelineHost>(
    s: &S,
    p: &Pal,
    steps: &[Step],
    live: bool,
    thinking: bool,
    fade: f32,
) -> El {
    thoughts_in_row(
        s,
        p,
        steps,
        &[],
        live,
        thinking,
        fade,
        crate::style::sticky_top(),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn thoughts_in_row<S: TimelineHost>(
    s: &S,
    p: &Pal,
    steps: &[Step],
    stream_meta: &[ThoughtStreamMeta],
    live: bool,
    thinking: bool,
    fade: f32,
    sticky: f32,
    row_key: Option<&str>,
) -> El {
    inner::thoughts_in_row_in(
        s.expanded(),
        steps,
        live,
        thinking,
        &|| s.timeline_detail().expanded(Category::Thinking),
        &|key, parts, secs, thinking, open| {
            reasoning_in_row::<S>(
                s,
                p,
                key,
                row_key,
                parts,
                stream_meta,
                secs,
                thinking,
                open,
                fade,
                sticky,
            )
        },
    )
}

/// An events row on its own (`TimelineEventRow`), keyed `key`: subagents and background shells
/// launched together, or reporting back one after another.
pub fn events<S: TimelineHost>(s: &S, p: &Pal, session: &str, key: &str, steps: &[Step]) -> El {
    let open = s.expanded().contains(key);
    let (list, hint) = inner::collect_events(steps);
    event_row::view(
        s,
        p,
        session,
        key,
        &list,
        open,
        crate::disclosure::toggle_group_with::<S>(key.to_owned(), hint),
        crate::disclosure::collapse_group::<S>(key.to_owned()),
    )
}

/// Renders a non-text [`super::Block`] at `block` inside `blocks` with cross-block script output
/// placement (`opencode#66509`).
#[allow(clippy::too_many_arguments)]
pub fn block_row<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    blocks: &[super::Block<'_>],
    block: usize,
    turn: std::ops::Range<usize>,
    live: bool,
    fade: f32,
    pt: f32,
    flat: bool,
) -> El {
    let placement = super::script_output_for_blocks(blocks, flat);
    let row = match blocks.get(block) {
        Some(super::Block::Group { key, steps, at }) => group(
            s,
            p,
            session,
            key,
            steps,
            at,
            turn,
            live,
            fade,
            &placement.after_changes,
        ),
        Some(super::Block::Events { key, steps, .. }) => events(s, p, session, key, steps),
        Some(super::Block::Subagent { step, .. }) => subagent(s, p, session, step, block),
        Some(super::Block::Question {
            id,
            status,
            payload,
            ..
        }) => crate::question_row::view(s, p, session, id, status, payload),
        Some(super::Block::Secret {
            id,
            status,
            payload,
            ..
        }) => crate::tools::secret::view(s, p, session, id, status, payload),
        Some(super::Block::Thought {
            steps,
            live: thinking,
            ..
        }) => return thought_row(s, p, steps, live, *thinking, fade, pt),
        Some(super::Block::Calls { kind, steps, .. }) => {
            let after = inner::calls_has_after(*kind, steps, &placement.after_changes);
            return calls_row(
                s,
                p,
                session,
                *kind,
                steps,
                live,
                after,
                &placement.output_after,
                pt,
            );
        }
        _ => return col(),
    };
    row.pt(pt)
}

/// Standalone thought block with its bottom overhang trim applied (`Block::Thought`).
pub fn thought_row<S: TimelineHost>(
    s: &S,
    p: &Pal,
    steps: &[Step],
    live: bool,
    thinking: bool,
    fade: f32,
    pt: f32,
) -> El {
    thought_row_with_stream(s, p, steps, &[], live, thinking, fade, pt)
}

/// Like [`thought_row`], threading per-part incremental Markdown streaming metadata into
/// [`crate::style::reasoning_body`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn thought_row_with_stream<S: TimelineHost>(
    s: &S,
    p: &Pal,
    steps: &[Step],
    stream_meta: &[ThoughtStreamMeta],
    live: bool,
    thinking: bool,
    fade: f32,
    pt: f32,
) -> El {
    let inner = thoughts_in_row(
        s,
        p,
        steps,
        stream_meta,
        live,
        live && thinking,
        fade,
        crate::style::sticky_top(),
        None,
    );
    inner::thought_row_wrap(inner, pt)
}

/// Standalone calls block with its bottom overhang trim applied (`Block::Calls`).
#[allow(clippy::too_many_arguments)]
pub fn calls_row<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    kind: Calls,
    steps: &[Step],
    live: bool,
    after_changes: bool,
    output_after: &std::collections::HashMap<String, ScriptOutputMeta<&str>>,
    pt: f32,
) -> El {
    let foot = calls_foot(s, session, live, kind, steps, after_changes, output_after);
    let inner = calls(
        s,
        p,
        session,
        kind,
        steps,
        live,
        after_changes,
        output_after,
    );
    inner::calls_row_wrap(inner, foot, pt)
}

/// Calls on their own row (`AssistantContent`, `SessionReadToolGroup`, `FileGroup`), drawn as
/// they draw in a group: one call, plain reads sharing a line, or edits sharing a file card.
#[allow(clippy::too_many_arguments)]
pub fn calls<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    kind: Calls,
    steps: &[Step],
    live: bool,
    after_changes: bool,
    output_after: &std::collections::HashMap<String, ScriptOutputMeta<&str>>,
) -> El {
    let cx = crate::tools::Ctx {
        session,
        live,
        sticky: crate::style::sticky_top(),
    };
    inner::calls_in(
        kind,
        steps,
        &inner::CallsHooks {
            files: &|| file_runs(s, p, cx, steps, output_after),
            reads: &|calls| crate::tools::cached_reads(s, p, cx, calls, 0.0),
            gallery: &|id, k, files| {
                if s.transcript_media() {
                    let named = if inner::needs_reply_dedupe(s.knobs()) {
                        s.with_transcript(session, |t| inner::find_turn_media_for_tool(t, id))
                            .flatten()
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    crate::media::tools::gallery_for_tool(s, p, k, files, &named)
                } else {
                    crate::images::gallery(s, p, k, files, false, 0.0, None)
                }
            },
            one_body: &|first| crate::tools::view_with(s, p, cx, first, after_changes),
            one_app: &|first| {
                s.mcp_apps_enabled(session)
                    .then(|| s.render_mcp_apps(p, session, first))
                    .flatten()
            },
        },
    )
}

/// A subagent's event on its row (`timeline-subagent`): nothing while its call is still being
/// written.
pub fn subagent<S: TimelineHost>(s: &S, p: &Pal, session: &str, step: &Step, stagger: usize) -> El {
    let call = step.tool_ref().map(|t| (t.id, t.status));
    activity::step_event(step).map_or_else(col, |e| {
        event_row::subagent_with(s, p, session, &e, call, stagger)
    })
}

/// Formats `prefix` followed by what keys a row of files (its first call's id, or its first change's).
pub(super) fn prefixed_file_key(prefix: &str, st: &Step) -> String {
    let mut out = String::with_capacity(prefix.len() + 32);
    out.push_str(prefix);
    match st {
        Step::Change {
            msg, script, index, ..
        } => {
            write!(out, "{msg}-{script}-file-{index}").ok();
        }
        st => {
            if let Some(t) = st.tool_ref() {
                out.push_str(t.id);
            }
        }
    }
    out
}

/// Edits and a script's changes in one row, as runs in the order they happened
/// (`session-ui/src/tools/file-runs.ts`'s `fileRuns`, `FileChangeRuns`): calls one after another
/// share one card of files, and each script's changes follow as its own cards
/// ([`crate::tools::script::changes`]).
pub(super) fn file_runs_owned<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: crate::tools::Ctx,
    steps: &[Step],
    output_after: &std::collections::HashMap<String, ScriptOutputMeta>,
) -> El {
    file_runs(s, p, cx, steps, output_after)
}

fn file_runs<S: TimelineHost, Id: AsRef<str>>(
    s: &S,
    p: &Pal,
    cx: crate::tools::Ctx,
    steps: &[Step],
    output_after: &std::collections::HashMap<String, ScriptOutputMeta<Id>>,
) -> El {
    inner::file_runs_in(
        steps,
        &|list| crate::tools::script::changes(s, p, cx, list, output_after),
        &|calls| {
            crate::tools::cached(s, p, cx, calls, || {
                crate::tools::file_group(s, p, cx, calls)
            })
        },
    )
}
