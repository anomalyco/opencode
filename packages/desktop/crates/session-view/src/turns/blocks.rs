//! Standalone turn block renderers (`ThoughtRow`, `TimelineEventRow`, `AssistantContent`,
//! `SessionReadToolGroup`, `FileGroup`, `timeline-subagent`) and shared thought/file-run
//! layout helpers used by [`super::view::group`].

#[path = "blocks_inner.rs"]
mod inner;

pub(super) use inner::{
    GroupKind, ScriptChangeItem, StepItemHooks, WorkGroupPrep, classify_group, fill_script_changes,
    full_col, is_open_in, prepare_work_group, step_foot_in, step_item_in, with_apps_in,
};

use std::borrow::Cow;
use std::fmt::Write as _;

use rune::{El, col};

use std::collections::{HashMap, HashSet};

use opencode_kit::model::{ToolPayload, ToolStatus};

use super::{Calls, Loc, Step, script_change};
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

#[inline(never)]
fn format_key<'a>(args: std::fmt::Arguments<'_>, buf: &'a mut StackKey) -> Cow<'a, str> {
    let wrote = std::fmt::write(buf, args).is_ok();
    if wrote
        && let Some(s) = buf.as_str()
    {
        return Cow::Borrowed(s);
    }
    Cow::Owned(std::fmt::format(args))
}

/// Formats `args` into a 128-byte stack buffer for probe-only `&str` lookups, falling back to
/// a heap `String` only when the formatted key exceeds 128 bytes.
#[inline]
pub(super) fn with_key<R>(args: std::fmt::Arguments<'_>, f: impl FnOnce(&str) -> R) -> R {
    let mut buf = StackKey::new();
    let key = format_key(args, &mut buf);
    f(&key)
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

type OutputAfter<'a> = HashMap<String, ScriptOutputMeta<&'a str>>;

struct BlockRowArgs<'a, 'b> {
    session: &'a str, blocks: &'a [super::Block<'b>], block: usize,
    turn: std::ops::Range<usize>, live: bool, fade: f32, pt: f32, flat: bool,
}
struct GroupArgs<'a, 'b> {
    session: &'a str, key: &'a str, steps: &'a [Step<'b>], at: &'a [Loc],
    turn: std::ops::Range<usize>, live: bool, fade: f32, after_changes: &'a HashSet<&'b str>,
}
struct ToolBlockArgs<'a> { session: &'a str, id: &'a str, status: &'a ToolStatus, payload: &'a ToolPayload }
struct CallsRowArgs<'a, 'b> {
    session: &'a str, kind: Calls, steps: &'a [Step<'b>], live: bool,
    after_changes: bool, output_after: &'a OutputAfter<'b>, pt: f32,
}
struct CallsArgs<'a, 'b> {
    session: &'a str, kind: Calls, steps: &'a [Step<'b>], live: bool,
    after_changes: bool, output_after: &'a OutputAfter<'b>,
}

mod ops {
    use opencode_kit::model::{Attachment, Transcript};
    use rune::El;
    use rune_knobs::Knobs;

    use super::super::view::group;
    use super::{
        CallsRowArgs, GroupArgs, OutputAfter, Step, ToolBlockArgs, calls_row, events, file_runs,
        subagent, thought_row,
    };
    use crate::TimelineHost;
    use crate::palette::Pal;
    use crate::tools::{Call, Ctx};

    pub(super) trait BlocksOps: 'static {
        fn group(&self, p: &Pal, a: GroupArgs<'_, '_>) -> El;
        fn events(&self, p: &Pal, session: &str, key: &str, steps: &[Step<'_>]) -> El;
        fn subagent(&self, p: &Pal, session: &str, step: &Step<'_>, stagger: usize) -> El;
        fn question(&self, p: &Pal, a: ToolBlockArgs<'_>) -> El;
        fn secret(&self, p: &Pal, a: ToolBlockArgs<'_>) -> El;
        fn thought_row(&self, p: &Pal, steps: &[Step<'_>], live: bool, thinking: bool, fade: f32, pt: f32) -> El;
        fn calls_row(&self, p: &Pal, a: CallsRowArgs<'_, '_>) -> El;
        fn file_runs(&self, p: &Pal, cx: Ctx<'_>, steps: &[Step<'_>], output_after: &OutputAfter<'_>) -> El;
        fn cached_reads(&self, p: &Pal, cx: Ctx<'_>, calls: &[Call<'_>]) -> El;
        fn transcript_media(&self) -> bool;
        fn knobs(&self) -> &Knobs;
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) -> bool;
        fn gallery_for_tool(&self, p: &Pal, key: &str, files: &[Attachment], named: &[String]) -> Option<El>;
        fn images_gallery(&self, p: &Pal, key: &str, files: &[Attachment]) -> Option<El>;
        fn tool_view_with(&self, p: &Pal, cx: Ctx<'_>, first: &Call<'_>, after_changes: bool) -> El;
        fn mcp_apps_enabled(&self, session: &str) -> bool;
        fn render_mcp_apps(&self, p: &Pal, session: &str, first: &Call<'_>) -> Option<El>;
    }

    const _: Option<&dyn BlocksOps> = None;

    impl<S: TimelineHost> BlocksOps for S {
        fn group(&self, p: &Pal, a: GroupArgs<'_, '_>) -> El {
            group(self, p, a.session, a.key, a.steps, a.at, a.turn, a.live, a.fade, a.after_changes)
        }
        fn events(&self, p: &Pal, session: &str, key: &str, steps: &[Step<'_>]) -> El { events(self, p, session, key, steps) }
        fn subagent(&self, p: &Pal, session: &str, step: &Step<'_>, stagger: usize) -> El { subagent(self, p, session, step, stagger) }
        fn question(&self, p: &Pal, a: ToolBlockArgs<'_>) -> El { crate::question_row::view(self, p, a.session, a.id, a.status, a.payload) }
        fn secret(&self, p: &Pal, a: ToolBlockArgs<'_>) -> El { crate::tools::secret::view(self, p, a.session, a.id, a.status, a.payload) }
        fn thought_row(&self, p: &Pal, steps: &[Step<'_>], live: bool, thinking: bool, fade: f32, pt: f32) -> El {
            thought_row(self, p, steps, live, thinking, fade, pt)
        }
        fn calls_row(&self, p: &Pal, a: CallsRowArgs<'_, '_>) -> El {
            calls_row(self, p, a.session, a.kind, a.steps, a.live, a.after_changes, a.output_after, a.pt)
        }
        fn file_runs(&self, p: &Pal, cx: Ctx<'_>, steps: &[Step<'_>], output_after: &OutputAfter<'_>) -> El {
            file_runs(self, p, cx, steps, output_after)
        }
        fn cached_reads(&self, p: &Pal, cx: Ctx<'_>, calls: &[Call<'_>]) -> El { crate::tools::cached_reads(self, p, cx, calls, 0.0) }
        fn transcript_media(&self) -> bool { <S as TimelineHost>::transcript_media(self) }
        fn knobs(&self) -> &Knobs { <S as TimelineHost>::knobs(self) }
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) -> bool {
            <S as TimelineHost>::with_transcript(self, session, f).is_some()
        }
        fn gallery_for_tool(&self, p: &Pal, key: &str, files: &[Attachment], named: &[String]) -> Option<El> {
            crate::media::tools::gallery_for_tool(self, p, key, files, named)
        }
        fn images_gallery(&self, p: &Pal, key: &str, files: &[Attachment]) -> Option<El> {
            crate::images::gallery(self, p, key, files, false, 0.0, None)
        }
        fn tool_view_with(&self, p: &Pal, cx: Ctx<'_>, first: &Call<'_>, after_changes: bool) -> El {
            crate::tools::view_with(self, p, cx, first, after_changes)
        }
        fn mcp_apps_enabled(&self, session: &str) -> bool { <S as TimelineHost>::mcp_apps_enabled(self, session) }
        fn render_mcp_apps(&self, p: &Pal, session: &str, first: &Call<'_>) -> Option<El> {
            <S as TimelineHost>::render_mcp_apps(self, p, session, first)
        }
    }
}

#[inline(never)]
fn block_row_inner(s: &dyn ops::BlocksOps, p: &Pal, a: BlockRowArgs<'_, '_>) -> El {
    let BlockRowArgs { session, blocks, block, turn, live, fade, pt, flat } = a;
    let placement = super::script_output_for_blocks(blocks, flat);
    let row = match blocks.get(block) {
        Some(super::Block::Group { key, steps, at }) => s.group(p, GroupArgs {
            session, key, steps, at, turn, live, fade, after_changes: &placement.after_changes,
        }),
        Some(super::Block::Events { key, steps, .. }) => s.events(p, session, key, steps),
        Some(super::Block::Subagent { step, .. }) => s.subagent(p, session, step, block),
        Some(super::Block::Question { id, status, payload, .. }) => {
            s.question(p, ToolBlockArgs { session, id, status, payload })
        }
        Some(super::Block::Secret { id, status, payload, .. }) => {
            s.secret(p, ToolBlockArgs { session, id, status, payload })
        }
        Some(super::Block::Thought { steps, live: thinking, .. }) => {
            return s.thought_row(p, steps, live, *thinking, fade, pt);
        }
        Some(super::Block::Calls { kind, steps, .. }) => {
            let after_changes = inner::calls_has_after(*kind, steps, &placement.after_changes);
            return s.calls_row(p, CallsRowArgs {
                session, kind: *kind, steps, live, after_changes, output_after: &placement.output_after, pt,
            });
        }
        _ => return col(),
    };
    row.pt(pt)
}

/// Renders a non-text [`super::Block`] at `block` inside `blocks` with cross-block script output
/// placement (`opencode#66509`).
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn block_row<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, blocks: &[super::Block<'_>], block: usize,
    turn: std::ops::Range<usize>, live: bool, fade: f32, pt: f32, flat: bool,
) -> El {
    block_row_inner(s, p, BlockRowArgs { session, blocks, block, turn, live, fade, pt, flat })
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

#[inline(never)]
fn calls_inner(s: &dyn ops::BlocksOps, p: &Pal, a: CallsArgs<'_, '_>) -> El {
    let CallsArgs { session, kind, steps, live, after_changes, output_after } = a;
    let cx = crate::tools::Ctx { session, live, sticky: crate::style::sticky_top() };
    inner::calls_in(
        kind,
        steps,
        &inner::CallsHooks {
            files: &|| s.file_runs(p, cx, steps, output_after),
            reads: &|calls| s.cached_reads(p, cx, calls),
            gallery: &|id, k, files| {
                if s.transcript_media() {
                    let named = if inner::needs_reply_dedupe(s.knobs()) {
                        let mut found = None;
                        s.visit_transcript(session, &mut |t| found = inner::find_turn_media_for_tool(t, id));
                        found.unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    s.gallery_for_tool(p, k, files, &named)
                } else {
                    s.images_gallery(p, k, files)
                }
            },
            one_body: &|first| s.tool_view_with(p, cx, first, after_changes),
            one_app: &|first| s.mcp_apps_enabled(session).then(|| s.render_mcp_apps(p, session, first)).flatten(),
        },
    )
}

/// Calls on their own row (`AssistantContent`, `SessionReadToolGroup`, `FileGroup`), drawn as
/// they draw in a group: one call, plain reads sharing a line, or edits sharing a file card.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn calls<S: TimelineHost>(
    s: &S, p: &Pal, session: &str, kind: Calls, steps: &[Step], live: bool,
    after_changes: bool, output_after: &std::collections::HashMap<String, ScriptOutputMeta<&str>>,
) -> El {
    calls_inner(s, p, CallsArgs { session, kind, steps, live, after_changes, output_after })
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
