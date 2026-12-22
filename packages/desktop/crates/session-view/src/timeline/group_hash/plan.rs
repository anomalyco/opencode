//! A few recently opened groups per group-hash session. The parent owns transcript
//! revision, source, Code Mode flags and dirty-boundary invalidation. A fold changes
//! the visible slice, never the plan. No transcript references survive the build.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;
use std::rc::Rc;

use opencode_kit::model::{Message, ToolStatus, Transcript};

use super::inner::{CacheKey, with_entry};
use super::{CACHE, SessionLru, extra_after_for, ids_disclosure_stamp, steps_from_locs};
use crate::TimelineHost;
use crate::timeline::{GroupLocs, stamp_cache};
use crate::turns::{Loc, Step, plan::GroupPlan};

const MCP_THRESHOLD_CAP: usize = 16;
const DEDUP_HASH_THRESHOLD: usize = 16;

mod host {
    use std::collections::HashSet;
    use std::rc::Rc;

    use rune_knobs::Knobs;

    use crate::TimelineHost;
    use crate::detail::Detail;
    use crate::disclosure::Disclosures;
    use crate::images::MediaStore;
    use crate::session_chips::SessionRef;
    use crate::timeline::{GroupLocs, stamp_cache};
    use crate::turns::{Step, plan::GroupPlan};

    /// Object-safe host boundary for non-generic group-plan helpers in [`super`].
    pub(super) trait PlanHost {
        fn transcript_source_id(&self) -> u64;
        fn transcript_version(&self, session: &str) -> Option<u64>;
        fn transcript_change_since(&self, session: &str, since: u64) -> Option<(usize, usize)>;
        fn full_codemode(&self, session: &str) -> bool;
        fn flatten_code_mode(&self) -> bool;
        fn timeline_detail(&self) -> Detail;
        fn transcript_media(&self) -> bool;
        fn reply_index_non_empty(&self, session: &str) -> bool;
        fn media_store(&self) -> &MediaStore;
        fn knobs(&self) -> &Knobs;
        fn reply_media_version(&self, session: &str) -> u64;
        fn code_block_lang(&self, language: &str) -> bool;
        fn code_blocks_version(&self) -> u64;
        fn width_for(&self, session: Option<&str>) -> f32;
        fn block_width_for(&self, session: Option<&str>) -> f32;
        fn diagram_width_for(&self, session: Option<&str>) -> f32;
        fn copied_stamp(&self) -> u64;
        fn has_copied(&self) -> bool;
        fn copied_session_stamp(&self, session: &str) -> u64;
        fn copied_stamp_containing(&self, needle: &str) -> u64;
        fn wrap_code_blocks(&self) -> bool;
        fn timeline_frame(&self) -> Option<&'static str>;
        fn session_ref(&self, id: &str) -> Option<SessionRef>;
        fn now_minute_ms(&self) -> i64;
        fn expanded(&self) -> &Disclosures;
        fn script_file_version(&self, session: &str) -> u64;
        fn mcp_exact_stamp(&self, session: &str, ts: &[f32]) -> u32;
        fn column_min(&self, session: &str, cap: f32) -> f32;
        fn shell_output_version(&self) -> u64;
        fn shell_output(&self, shell: &str) -> Option<&str>;
        fn finished_shell_stamp(&self, session: &str, shell: &str) -> Option<crate::tools::FinishedShellStamp>;
        fn action_stamp(&self, ids: &[Box<str>]) -> u64;
        fn shown_calls(&self, id: &str) -> (usize, usize);
        fn can_view_code(&self, session: &str, id: &str) -> bool;
        fn session_directory(&self, session: &str) -> Option<&str>;
        fn code_links_version(&self, session: &str) -> u64;
        fn diagram_open_id(&self) -> Option<u64>;
        fn code_wrap_row_stamp(&self, key: &str) -> u64;
        fn table_row_stamp(&self, key: &str) -> u64;
        fn new_group_plan(
            &self,
            session: &str,
            steps: &[Step<'_>],
            at: Rc<GroupLocs>,
            live: bool,
            extra: &HashSet<&str>,
            prefix: &[(usize, usize)],
        ) -> GroupPlan;
    }

    impl<S: TimelineHost> PlanHost for S {
        fn transcript_source_id(&self) -> u64 {
            <S as TimelineHost>::transcript_source_id(self)
        }
        fn transcript_version(&self, session: &str) -> Option<u64> {
            <S as TimelineHost>::transcript_version(self, session)
        }
        fn transcript_change_since(&self, session: &str, since: u64) -> Option<(usize, usize)> {
            <S as TimelineHost>::transcript_change_since(self, session, since)
        }
        fn full_codemode(&self, session: &str) -> bool {
            <S as TimelineHost>::full_codemode(self, session)
        }
        fn flatten_code_mode(&self) -> bool {
            <S as TimelineHost>::flatten_code_mode(self)
        }
        fn timeline_detail(&self) -> Detail {
            <S as TimelineHost>::timeline_detail(self)
        }
        fn transcript_media(&self) -> bool {
            <S as TimelineHost>::transcript_media(self)
        }
        fn reply_index_non_empty(&self, session: &str) -> bool {
            <S as TimelineHost>::reply_index(self, session).is_some_and(|i| !i.is_empty())
        }
        fn media_store(&self) -> &MediaStore {
            <S as TimelineHost>::media_store(self)
        }
        fn knobs(&self) -> &Knobs {
            <S as TimelineHost>::knobs(self)
        }
        fn reply_media_version(&self, session: &str) -> u64 {
            <S as TimelineHost>::reply_media_version(self, session)
        }
        fn code_block_lang(&self, language: &str) -> bool {
            <S as TimelineHost>::code_block_lang(self, language)
        }
        fn code_blocks_version(&self) -> u64 {
            <S as TimelineHost>::code_blocks_version(self)
        }
        fn width_for(&self, session: Option<&str>) -> f32 {
            crate::genui::width_for(self, session)
        }
        fn block_width_for(&self, session: Option<&str>) -> f32 {
            crate::genui::block_width_for(self, session)
        }
        fn diagram_width_for(&self, session: Option<&str>) -> f32 {
            crate::genui::diagram_width_for(self, session)
        }
        fn copied_stamp(&self) -> u64 {
            crate::copied::stamp(self)
        }
        fn has_copied(&self) -> bool {
            !<S as TimelineHost>::copied_state(self).is_empty()
        }
        fn copied_session_stamp(&self, session: &str) -> u64 {
            <S as TimelineHost>::copied_state(self).session_stamp(session)
        }
        fn copied_stamp_containing(&self, needle: &str) -> u64 {
            crate::copied::stamp_containing(self, needle)
        }
        fn wrap_code_blocks(&self) -> bool {
            <S as TimelineHost>::wrap_code_blocks(self)
        }
        fn timeline_frame(&self) -> Option<&'static str> {
            <S as TimelineHost>::timeline_frame(self)
        }
        fn session_ref(&self, id: &str) -> Option<SessionRef> {
            <S as TimelineHost>::session_ref(self, id)
        }
        fn now_minute_ms(&self) -> i64 {
            <S as TimelineHost>::now_minute_ms(self)
        }
        fn expanded(&self) -> &Disclosures {
            <S as TimelineHost>::expanded(self)
        }
        fn script_file_version(&self, session: &str) -> u64 {
            <S as TimelineHost>::script_file_version(self, session)
        }
        fn mcp_exact_stamp(&self, session: &str, ts: &[f32]) -> u32 {
            let (len, mut buf) = (ts.len(), [0.0f32; super::MCP_THRESHOLD_CAP]);
            buf[..len].copy_from_slice(ts);
            let count = move |w: f32| buf[..len].partition_point(|&t| t <= w) as u32;
            let (max_w, hit) = crate::tools::column_layout(self, session, count);
            hit.unwrap_or_else(|| count(max_w))
        }
        fn column_min(&self, session: &str, cap: f32) -> f32 {
            crate::tools::column_min(self, session, cap)
        }
        fn shell_output_version(&self) -> u64 {
            <S as TimelineHost>::shell_output_version(self)
        }
        fn shell_output(&self, shell: &str) -> Option<&str> {
            <S as TimelineHost>::shell_output(self, shell)
        }
        fn finished_shell_stamp(&self, session: &str, shell: &str) -> Option<crate::tools::FinishedShellStamp> {
            crate::tools::finished_shell_stamp(self, session, shell)
        }
        fn action_stamp(&self, ids: &[Box<str>]) -> u64 {
            stamp_cache::action_stamp(self, ids)
        }
        fn shown_calls(&self, id: &str) -> (usize, usize) {
            crate::tools::shown_calls(self, id)
        }
        fn can_view_code(&self, session: &str, id: &str) -> bool {
            crate::tools::can_view_code(self, session, id)
        }
        fn session_directory(&self, session: &str) -> Option<&str> {
            <S as TimelineHost>::session_directory(self, session)
        }
        fn code_links_version(&self, session: &str) -> u64 {
            <S as TimelineHost>::code_links_version(self, session)
        }
        fn diagram_open_id(&self) -> Option<u64> {
            <S as TimelineHost>::diagrams(self).open_id()
        }
        fn code_wrap_row_stamp(&self, key: &str) -> u64 {
            <S as TimelineHost>::code_wrap_row_info(self, key).0
        }
        fn table_row_stamp(&self, key: &str) -> u64 {
            <S as TimelineHost>::table_row_stamp(self, key)
        }
        fn new_group_plan(
            &self,
            session: &str,
            steps: &[Step<'_>],
            at: Rc<GroupLocs>,
            live: bool,
            extra: &HashSet<&str>,
            prefix: &[(usize, usize)],
        ) -> GroupPlan {
            GroupPlan::new(self, session, steps, at, live, extra, prefix)
        }
    }
}

struct StackBuf {
    buf: [u8; 96],
    len: usize,
}

impl std::fmt::Write for StackBuf {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let end = self.len.checked_add(s.len()).ok_or(std::fmt::Error)?;
        let dst = self.buf.get_mut(self.len..end).ok_or(std::fmt::Error)?;
        dst.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Formats `args` into a 96-byte stack buffer before allocating an exact-sized `Box<str>`,
/// falling back to `std::fmt::format` when the formatted key exceeds 96 bytes.
fn stack_boxed_args(args: std::fmt::Arguments<'_>) -> Box<str> {
    let mut out = StackBuf { buf: [0u8; 96], len: 0 };
    if std::fmt::write(&mut out, args).is_ok()
        && let Ok(s) = std::str::from_utf8(&out.buf[..out.len])
    {
        return Box::<str>::from(s);
    }
    std::fmt::format(args).into_boxed_str()
}

fn push_unique(list: &mut Vec<Box<str>>, seen: &mut Option<HashSet<Box<str>>>, id: &str) {
    if seen.is_none() && list.len() < DEDUP_HASH_THRESHOLD {
        if !list.iter().any(|x| &**x == id) {
            list.push(Box::from(id));
        }
        return;
    }
    let set = seen.get_or_insert_with(|| {
        let mut set = HashSet::with_capacity(list.len() + 1);
        set.extend(list.iter().cloned());
        set
    });
    if !set.contains(id) {
        let owned = Box::<str>::from(id);
        set.insert(owned.clone());
        list.push(owned);
    }
}

fn push_view_code(
    list: &mut Vec<(Box<str>, bool)>,
    seen: &mut Option<HashMap<Box<str>, usize>>,
    id: &str,
    script_error: bool,
) {
    if seen.is_none() && list.len() < DEDUP_HASH_THRESHOLD {
        if let Some(entry) = list.iter_mut().find(|(x, _)| &**x == id) {
            entry.1 |= script_error;
        } else {
            list.push((Box::from(id), script_error));
        }
        return;
    }
    let map = seen.get_or_insert_with(|| {
        let mut map = HashMap::with_capacity(list.len() + 1);
        map.extend(list.iter().enumerate().map(|(i, (k, _))| (k.clone(), i)));
        map
    });
    if let Some(&idx) = map.get(id) {
        if let Some(entry) = list.get_mut(idx) {
            entry.1 |= script_error;
        }
        return;
    }
    let owned = Box::<str>::from(id);
    map.insert(owned.clone(), list.len());
    list.push((owned, script_error));
}

enum McpWidths {
    Exact(Box<[f32]>),
    ExactClamped,
}

impl Default for McpWidths {
    fn default() -> Self { Self::Exact(Box::default()) }
}

/// Shared between the settled stamp and its plan. Only these host reads can
/// invalidate a mounted body; a closed header has no body dependencies.
#[derive(Default)]
pub(crate) struct Dependencies {
    ids: Box<[Box<str>]>,
    exact: Box<[Box<str>]>,
    shells: Box<[Box<str>]>,
    executes: Box<[Box<str>]>,
    /// Deduplicated `(source_call_id, is_script_error)` entries feeding `can_view_code`
    /// (`!flat` when `is_script_error`, else `flatten`).
    view_code: Box<[(Box<str>, bool)]>,
    sessions: Box<[Box<str>]>,
    mcp_widths: McpWidths,
    pub(crate) mcp_apps: bool,
    pub(crate) math: bool,
    pub(crate) diagram: bool,
    pub(crate) fallback: bool,
    markdown: bool,
    ui: bool,
    fence: bool,
    exact_width: bool,
    table_width: bool,
    links: bool,
    videos: bool,
    images: bool,
}

impl Dependencies {
    #[inline]
    pub(crate) fn new<S: TimelineHost>(s: &S, session: &str, steps: &[Step]) -> Self {
        Self::new_in(crate::tools::script::has_open_fallback(s, session, steps), steps)
    }

    #[inline(never)]
    fn new_in(fallback: bool, steps: &[Step<'_>]) -> Self {
        let mut deps = Self {
            ids: stamp_cache::collect_action_ids(steps),
            fallback,
            ..Self::default()
        };
        let mut exact = Vec::new();
        let (mut shells, mut shells_seen) = (Vec::new(), None);
        let (mut executes, mut executes_seen) = (Vec::new(), None);
        let (mut view_code, mut view_code_seen) = (Vec::new(), None);
        let (mut sessions, mut sessions_seen) = (Vec::new(), None);
        let (mut mcp, mut mcp_overflow) = (Vec::new(), false);
        for st in steps {
            match st {
                Step::Thought { msg, index, body, .. } => {
                    exact.push(stack_boxed_args(format_args!("r-{msg}-{index}")));
                    deps.math |= body.may_have_math();
                    if !deps.math && body.may_have_fence() {
                        deps.math = super::may_display_math(&body.as_cow(), true);
                    }
                    deps.diagram |= body.may_have_mermaid();
                }
                Step::Notice(n) => exact.push(stack_boxed_args(format_args!("ev-{}", n.id))),
                Step::Text { body } => {
                    let math = body.may_have_math();
                    let fence = body.may_have_fence();
                    let url = body.may_have_url();
                    let ses = body.may_have_session_id();
                    deps.math |= math;
                    deps.diagram |= body.may_have_mermaid();
                    deps.fence |= fence;
                    deps.links |= body.may_have_tick();
                    deps.markdown |= body.may_have_image() || url;
                    if !deps.videos {
                        deps.videos = url || body.may_have_video_link();
                    }
                    let need_exact = !deps.exact_width && (math || fence);
                    let need_math_fence = !deps.math && fence;
                    let need_table = !deps.exact_width && !deps.table_width && body.may_have_pipe();
                    if (fence && !deps.ui) || ses || need_exact || need_math_fence || need_table {
                        body.with_str(|b| {
                            if fence && !deps.ui {
                                deps.ui = crate::genui::may_have_ui(b, false);
                            }
                            if need_exact || need_math_fence {
                                let display_math = super::may_display_math(b, fence);
                                deps.math |= display_math;
                                if !deps.exact_width && (display_math || (fence && super::has_indented_fence(b))) {
                                    deps.exact_width = true;
                                }
                            }
                            if need_table && !deps.exact_width {
                                deps.table_width = super::may_have_table(b);
                            }
                            if ses {
                                for (_, id) in crate::session_chips::find(b) {
                                    push_unique(&mut sessions, &mut sessions_seen, id);
                                }
                            }
                        });
                    }
                }
                Step::Change { script, payload, .. } => {
                    let sum = payload.summary();
                    if let Some(sid) = sum.source_call_id() {
                        push_view_code(&mut view_code, &mut view_code_seen, sid, false);
                    }
                    if sum.shell_id().is_some()
                        && let Some((id, _)) = crate::tools::shell_follow(
                            &crate::tools::Call::from_payload(script, "patch", &ToolStatus::Completed, payload),
                            |_| false,
                        )
                    {
                        push_unique(&mut shells, &mut shells_seen, id);
                    }
                }
                _ => {
                    let Some(t) = st.tool_ref() else { continue };
                    let sum = t.summary();
                    deps.mcp_apps |= sum.has_mcp_app();
                    deps.images |= !t.files.is_empty();
                    let is_execute = t.name == "execute";
                    if is_execute {
                        push_unique(&mut executes, &mut executes_seen, t.id);
                    }
                    if let Some(sid) = sum.source_call_id() {
                        push_view_code(&mut view_code, &mut view_code_seen, sid, is_execute && sum.script_error());
                    }
                    if !mcp_overflow && crate::turns::codemode::split_tool_namespace(t.name).is_some()
                        && let Some(need) = crate::tools::codemode::mcp_min_width(sum, t.name, sum.repeat_count())
                        && need.is_finite() && need > 0.0 && !mcp.contains(&need)
                    {
                        if mcp.len() == MCP_THRESHOLD_CAP { mcp_overflow = true; mcp.clear(); } else { mcp.push(need); }
                    }
                    if sum.shell_id().is_some()
                        && let Some((id, _)) = crate::tools::shell_follow(
                            &crate::tools::Call::from_payload(t.id, t.name, t.status, t.payload),
                            |_| false,
                        )
                    {
                        push_unique(&mut shells, &mut shells_seen, id);
                    }
                }
            }
        }
        deps.exact = exact.into_boxed_slice();
        deps.shells = shells.into_boxed_slice();
        deps.executes = executes.into_boxed_slice();
        deps.view_code = view_code.into_boxed_slice();
        deps.sessions = sessions.into_boxed_slice();
        mcp.sort_by(f32::total_cmp);
        deps.mcp_widths = if mcp_overflow { McpWidths::ExactClamped } else { McpWidths::Exact(mcp.into_boxed_slice()) };
        deps
    }

    pub(crate) fn bytes(&self) -> usize {
        let mcp = match &self.mcp_widths { McpWidths::Exact(ts) => size_of_val(ts.as_ref()), McpWidths::ExactClamped => 0 };
        let view_code = size_of_val(self.view_code.as_ref())
            + self.view_code.iter().map(|(id, _)| id.len()).sum::<usize>();
        size_of::<Self>() + mcp + view_code + [&self.ids, &self.exact, &self.shells, &self.executes, &self.sessions].iter()
            .map(|ids| size_of_val(ids.as_ref()) + ids.iter().map(|id| id.len()).sum::<usize>()).sum::<usize>()
    }

    #[inline]
    pub(crate) fn skip_stamp_cache(&self) -> bool {
        self.ui || !self.sessions.is_empty()
    }

    #[inline]
    pub(crate) fn media_stamp<S: TimelineHost>(&self, s: &S, session: &str) -> Option<u64> {
        self.media_stamp_in(s, session)
    }

    #[inline(never)]
    fn media_stamp_in(&self, s: &dyn host::PlanHost, session: &str) -> Option<u64> {
        let inline = s.transcript_media() && (self.links || (self.markdown && s.reply_index_non_empty(session)));
        if !(self.images || self.markdown || self.videos || inline) {
            return None;
        }
        let m = s.media_store();
        let mut h = DefaultHasher::new();
        [self.images, self.markdown, self.videos, inline].hash(&mut h);
        if self.images || self.markdown || inline {
            (m.markdown.version(), m.viewing.as_ref().map(|v| v.id.as_str()), s.knobs().get(&crate::knobs::IMAGE_FLIGHT).to_bits()).hash(&mut h);
        }
        if self.images {
            m.media.version().hash(&mut h);
        }
        if self.videos || inline {
            m.videos.version().hash(&mut h);
        }
        if inline {
            (crate::media::Config::read(true, s.knobs()).stamp(), s.reply_media_version(session), m.audio.version(), m.media_ui.version()).hash(&mut h);
        }
        Some(h.finish())
    }

    #[inline]
    pub(crate) fn text_stamp<S: TimelineHost>(&self, s: &S, session: &str) -> Option<u64> {
        self.text_stamp_in(s, session)
    }

    #[inline(never)]
    fn text_stamp_in(&self, s: &dyn host::PlanHost, session: &str) -> Option<u64> {
        if !self.ui && self.sessions.is_empty() && !self.fence && !self.exact_width && !self.table_width {
            return None;
        }
        let mut h = DefaultHasher::new();
        let ui_on = self.ui && s.code_block_lang("ui");
        ui_on.hash(&mut h);
        if ui_on || self.exact_width {
            s.width_for(Some(session)).to_bits().hash(&mut h);
        } else if self.table_width {
            s.block_width_for(Some(session)).to_bits().hash(&mut h);
        }
        if ui_on {
            session.hash(&mut h);
        }
        if self.fence {
            (s.copied_stamp(), s.wrap_code_blocks(), s.timeline_frame().unwrap_or(session), s.code_blocks_version()).hash(&mut h);
        }
        if !self.sessions.is_empty() {
            let mut any = false;
            for id in &self.sessions {
                let r = s.session_ref(id);
                any |= r.is_some();
                (id, r).hash(&mut h);
            }
            if any {
                s.now_minute_ms().hash(&mut h);
            }
        }
        Some(h.finish())
    }

    #[inline(never)]
    fn geometry_in(&self, s: &dyn host::PlanHost, session: &str, key: &str) -> u64 {
        let mut h = DefaultHasher::new();
        ids_disclosure_stamp(s.expanded(), session, Some(key), &self.ids, &self.exact).hash(&mut h);
        self.fallback.then(|| s.script_file_version(session)).hash(&mut h);
        let mcp_stamp = match &self.mcp_widths {
            McpWidths::Exact(ts) if ts.is_empty() => 0u32,
            McpWidths::Exact(ts) => s.mcp_exact_stamp(session, ts),
            McpWidths::ExactClamped => {
                s.column_min(session, crate::style::content_w()).to_bits()
            }
        };
        mcp_stamp.hash(&mut h);
        if !self.executes.is_empty() && s.full_codemode(session) && !s.flatten_code_mode() {
            for id in &self.executes {
                s.shown_calls(id).hash(&mut h);
            }
        }
        if !self.shells.is_empty() {
            s.shell_output_version().hash(&mut h);
            for id in &self.shells {
                (s.shell_output(id).map(str::len), s.finished_shell_stamp(session, id)).hash(&mut h);
            }
        }
        h.finish()
    }

    #[inline]
    pub(crate) fn stamp<S: TimelineHost>(&self, s: &S, session: &str, key: &str) -> u64 {
        self.stamp_in(s, session, key)
    }

    #[inline(never)]
    fn stamp_in(&self, s: &dyn host::PlanHost, session: &str, key: &str) -> u64 {
        let mut h = DefaultHasher::new();
        (self.geometry_in(s, session, key), rune::text::font_epoch(), s.action_stamp(&self.ids),
            s.copied_session_stamp(session), s.session_directory(session),
            self.links.then(|| s.code_links_version(session)),
            self.math.then(crate::timeline::math_version_tracked),
            self.diagram.then(|| (s.diagram_open_id(), crate::diagram::shown_id(), rune_kit::mermaid::web_ready_generation(), s.diagram_width_for(Some(session)).to_bits())),
            self.media_stamp_in(s, session),
            self.text_stamp_in(s, session),
            s.code_wrap_row_stamp(key),
            self.table_width.then(|| s.table_row_stamp(key)),
        ).hash(&mut h);
        // Stay 0 when idle or when active copy ticks in other sessions miss this group's ids.
        let copied_ids = if !self.ids.is_empty() && s.has_copied() {
            self.ids.iter().enumerate().fold(0u64, |acc, (i, id)| {
                let st = s.copied_stamp_containing(id);
                if st == 0 {
                    acc
                } else {
                    let mut ih = DefaultHasher::new();
                    (i, st).hash(&mut ih);
                    acc.wrapping_add(ih.finish())
                }
            })
        } else {
            0
        };
        let full_codemode = s.full_codemode(session);
        let flatten = s.flatten_code_mode();
        (copied_ids, full_codemode, flatten).hash(&mut h);
        if !self.view_code.is_empty()
            && (flatten || (!full_codemode && self.view_code.iter().any(|(_, err)| *err)))
        {
            let _viewable_pass = crate::tools::enter_viewable_pass();
            for (id, script_error) in &self.view_code {
                if flatten || *script_error {
                    s.can_view_code(session, id).hash(&mut h);
                }
            }
        }
        h.finish()
    }
}

struct Entry {
    clean_end: usize,
    generations: Box<[Option<NonZeroU64>]>,
    geometry: u64,
    bytes: usize,
    plan: Rc<GroupPlan>,
}

// Part generations prove the prefix within a single edited assistant message.
// For notices and unversioned parts, stop at the message boundary.
fn generation(t: &Transcript, start: usize, loc: &Loc) -> Option<NonZeroU64> {
    match t.messages.get(start + loc.entry as usize)? {
        Message::Assistant(a) => a.part_gen(loc.part as usize),
        Message::Note { step, .. } => step.part_gen(loc.part as usize),
        _ => None,
    }
}

impl Entry {
    fn prefix(&self, t: &Transcript, start: usize, group: &GroupLocs) -> usize {
        let same = self.plan.at.iter().zip(group.iter()).enumerate().take_while(|&(i, (prev, loc))| {
            prev == loc && (start + (loc.entry as usize) < self.clean_end
                || self.generations.get(i).copied().flatten().is_some_and(|g| Some(g) == generation(t, start, loc)))
        }).count();
        // The last intact run may absorb the first new step. Revisit that seam.
        self.plan.runs.partition_point(|&(i, n)| i + n < same)
    }
}

// Four 128 KiB plans per hot session at most, one at rest. Oversized plans
// still serve the current frame without pinning large script output in the LRU.
#[derive(Default)]
pub(in crate::timeline) struct Plans(SessionLru<u64, Entry, 4>);

impl Plans {
    pub(in crate::timeline) fn bytes(&self) -> usize {
        self.0.table_bytes() + self.0.iter().map(|(_, e)| e.bytes).sum::<usize>()
    }

    pub(super) fn trim(&mut self) { self.0.trim_to(1); }
    pub(super) fn invalidate_from(&mut self, at: usize) {
        for entry in self.0.values_mut() { entry.clean_end = entry.clean_end.min(at); }
    }
    pub(super) fn shift_and_invalidate(&mut self, by: usize, limit: usize) {
        for entry in self.0.values_mut() {
            if entry.clean_end > 0 { entry.clean_end = entry.clean_end.saturating_add(by).min(limit); }
        }
    }
}

/// On a cold press the height walk can borrow the steps we just resolved. Only
/// the owned plan goes into the cache; a warm press resolves the measured tail.
pub(crate) struct Prepared<'a> {
    pub(crate) plan: Rc<GroupPlan>,
    pub(crate) fresh: Option<Vec<Step<'a>>>,
}

struct ResolveReq<'a> {
    key: &'a str,
    start: usize,
    group: &'a Rc<GroupLocs>,
    live: bool,
    after: bool,
    build: bool,
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve<'a, S: TimelineHost>(
    s: &S, t: &'a Transcript, key: &str, start: usize, group: &Rc<GroupLocs>, live: bool, after: bool, build: bool,
) -> Option<Prepared<'a>> {
    resolve_in(s, t, ResolveReq { key, start, group, live, after, build })
}

#[inline(never)]
fn resolve_in<'a>(
    s: &dyn host::PlanHost, t: &'a Transcript, req: ResolveReq<'_>,
) -> Option<Prepared<'a>> {
    let ResolveReq { key, start, group, live, after, build } = req;
    let session = &t.session;
    let end = start + group.last()?.entry as usize + 1;
    let scripts = s.full_codemode(session);
    let flatten = s.flatten_code_mode();
    let detail = s.timeline_detail();
    let edits = scripts && detail.placement(crate::detail::Category::Edit) != crate::detail::Placement::Hidden;
    let version = s.transcript_version(session);
    let start_key = t.messages.get(start).map(Message::id).filter(|id| !id.is_empty()).ok_or(start);
    let mut h = DefaultHasher::new();
    (key, start_key, live, after, detail, opencode_i18n::locale().id(),
        opencode_ui::readability::stamp(), rune::text::font_epoch(), s.wrap_code_blocks(), s.session_directory(session)).hash(&mut h);
    let id = h.finish();
    let mut prefix = None;
    if let Some(version) = version {
        let cached = CACHE.with_borrow_mut(|cache| {
            let ck = CacheKey { source_id: s.transcript_source_id(), version, edits, script_diffs: scripts, flatten_cm: flatten };
            with_entry(cache, t, ck, &|since| s.transcript_change_since(session, since), |entry| {
                let e = entry.plans.0.get_mut(&id)?;
                if end <= e.clean_end && (Rc::ptr_eq(group, &e.plan.at) || (group.digest == e.plan.at.digest && **group == *e.plan.at)) {
                    return Some((e.geometry, e.plan.clone()));
                }
                if build {
                    let n = e.prefix(t, start, group);
                    prefix = Some((e.plan.clone(), n));
                }
                None
            })
        });
        if let Some((geometry, plan)) = cached {
            if !build || geometry == plan.deps.geometry_in(s, session, key) {
                return Some(Prepared { plan, fresh: None });
            }
            prefix = Some((plan.clone(), plan.runs.len()));
        }
    }
    if !build { return None; }
    let steps = steps_from_locs(group, t.messages.get(start..end)?, scripts)?;
    let extra = extra_after_for(&steps, after);
    let runs = prefix.as_ref().map_or(&[][..], |(plan, n)| &plan.runs[..*n]);
    let plan = Rc::new(s.new_group_plan(session, &steps, group.clone(), live, &extra, runs));
    let bytes = plan.bytes() + if live { group.len() * size_of::<NonZeroU64>() } else { 0 };
    if let Some(version) = version && bytes <= 128 * 1024 {
        let generations = if live { group.iter().map(|loc| generation(t, start, loc)).collect() } else { Box::default() };
        let geometry = plan.deps.geometry_in(s, session, key);
        CACHE.with_borrow_mut(|cache| {
            let ck = CacheKey { source_id: s.transcript_source_id(), version, edits, script_diffs: scripts, flatten_cm: flatten };
            with_entry(cache, t, ck, &|since| s.transcript_change_since(session, since), |entry| {
                entry.plans.0.insert_or_evict(id, Entry { clean_end: end, generations, bytes, geometry, plan: plan.clone() });
            });
        });
    }
    Some(Prepared { plan, fresh: Some(steps) })
}
