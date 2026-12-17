//! A few recently opened groups per group-hash session. The parent owns transcript
//! revision, source, Code Mode flags and dirty-boundary invalidation. A fold changes
//! the visible slice, never the plan. No transcript references survive the build.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;
use std::rc::Rc;

use opencode_kit::model::{Message, Transcript};

use super::{CACHE, SessionLru, extra_after_for, ids_disclosure_stamp, steps_from_locs, with_entry};
use crate::TimelineHost;
use crate::timeline::{GroupLocs, stamp_cache};
use crate::turns::{Loc, Step, plan::GroupPlan};

const MCP_THRESHOLD_CAP: usize = 16;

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
    pub(crate) fn new<S: TimelineHost>(s: &S, session: &str, steps: &[Step]) -> Self {
        let mut deps = Self {
            ids: stamp_cache::collect_action_ids(steps),
            fallback: crate::tools::script::has_open_fallback(s, session, steps),
            ..Self::default()
        };
        let mut exact = Vec::new();
        let mut shells = Vec::new();
        let mut sessions: Vec<Box<str>> = Vec::new();
        let (mut mcp, mut mcp_overflow) = (Vec::new(), false);
        for st in steps {
            match st {
                Step::Thought { msg, index, body, .. } => {
                    exact.push(format!("r-{msg}-{index}").into_boxed_str());
                    deps.math |= body.may_have_math();
                    if !deps.math && body.may_have_fence() {
                        deps.math = super::may_display_math(&body.as_cow(), true);
                    }
                    deps.diagram |= body.may_have_mermaid();
                }
                Step::Notice(n) => exact.push(format!("ev-{}", n.id).into_boxed_str()),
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
                    deps.videos |= url;
                    let need_exact = !deps.exact_width && (math || fence);
                    let need_math_fence = !deps.math && fence;
                    let need_table = !deps.exact_width && !deps.table_width;
                    if (fence && !deps.ui) || ses || need_exact || need_math_fence || need_table || !deps.videos {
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
                            if !deps.exact_width && !deps.table_width {
                                deps.table_width = super::may_have_table(b);
                            }
                            if !deps.videos {
                                deps.videos |= b.contains('[') && opencode_kit::path::mentions_video(b);
                            }
                            if ses {
                                for (_, id) in crate::session_chips::find(b) {
                                    if !sessions.iter().any(|x| &**x == id) {
                                        sessions.push(Box::from(id));
                                    }
                                }
                            }
                        });
                    }
                }
                _ => {
                    let Some(t) = st.tool_ref() else { continue };
                    deps.mcp_apps |= t.summary().has_mcp_app();
                    deps.images |= !t.files.is_empty();
                    if !mcp_overflow && crate::turns::codemode::split_tool_namespace(t.name).is_some()
                        && let Some(need) = crate::tools::codemode::mcp_min_width(t.summary(), t.name, t.summary().repeat_count())
                        && need.is_finite() && need > 0.0 && !mcp.contains(&need)
                    {
                        if mcp.len() == MCP_THRESHOLD_CAP { mcp_overflow = true; mcp.clear(); } else { mcp.push(need); }
                    }
                    if matches!(t.name, "shell" | "bash") {
                        let call = crate::tools::Call::from_payload(t.id, t.name, t.status, t.payload);
                        if let Some((id, _)) = crate::tools::shell_follow(&call, |_| false) {
                            shells.push(Box::from(id));
                        }
                    }
                }
            }
        }
        deps.exact = exact.into_boxed_slice();
        deps.shells = shells.into_boxed_slice();
        deps.sessions = sessions.into_boxed_slice();
        mcp.sort_by(f32::total_cmp);
        deps.mcp_widths = if mcp_overflow { McpWidths::ExactClamped } else { McpWidths::Exact(mcp.into_boxed_slice()) };
        deps
    }

    pub(crate) fn bytes(&self) -> usize {
        let mcp = match &self.mcp_widths { McpWidths::Exact(ts) => size_of_val(ts.as_ref()), McpWidths::ExactClamped => 0 };
        size_of::<Self>() + mcp + [&self.ids, &self.exact, &self.shells, &self.sessions].iter()
            .map(|ids| size_of_val(ids.as_ref()) + ids.iter().map(|id| id.len()).sum::<usize>()).sum::<usize>()
    }

    #[inline]
    pub(crate) fn skip_stamp_cache(&self) -> bool {
        self.ui || !self.sessions.is_empty()
    }

    pub(crate) fn media_stamp<S: TimelineHost>(&self, s: &S, session: &str) -> Option<u64> {
        let inline = s.transcript_media() && (self.links || (self.markdown && s.reply_index(session).is_some_and(|i| !i.is_empty())));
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

    pub(crate) fn text_stamp<S: TimelineHost>(&self, s: &S, session: &str) -> Option<u64> {
        if !self.ui && self.sessions.is_empty() && !self.fence && !self.exact_width && !self.table_width {
            return None;
        }
        let mut h = DefaultHasher::new();
        let ui_on = self.ui && s.code_block_lang("ui");
        ui_on.hash(&mut h);
        if ui_on || self.exact_width {
            crate::genui::width_for(s, Some(session)).to_bits().hash(&mut h);
        } else if self.table_width {
            crate::genui::block_width_for(s, Some(session)).to_bits().hash(&mut h);
        }
        if ui_on {
            session.hash(&mut h);
        }
        if self.fence {
            (crate::copied::stamp(s), s.wrap_code_blocks(), s.timeline_frame().unwrap_or(session)).hash(&mut h);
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

    fn geometry<S: TimelineHost>(&self, s: &S, session: &str, key: &str) -> u64 {
        let mut h = DefaultHasher::new();
        ids_disclosure_stamp(s.expanded(), session, Some(key), &self.ids, &self.exact).hash(&mut h);
        self.fallback.then(|| s.script_file_version(session)).hash(&mut h);
        let mcp_stamp = match &self.mcp_widths {
            McpWidths::Exact(ts) if ts.is_empty() => 0u32,
            McpWidths::Exact(ts) => {
                let (len, mut buf) = (ts.len(), [0.0f32; MCP_THRESHOLD_CAP]);
                buf[..len].copy_from_slice(ts);
                let count = move |w: f32| buf[..len].partition_point(|&t| t <= w) as u32;
                let (max_w, hit) = crate::tools::column_layout(s, session, count);
                hit.unwrap_or_else(|| count(max_w))
            }
            McpWidths::ExactClamped => {
                crate::tools::column_min(s, session, crate::style::content_w()).to_bits()
            }
        };
        mcp_stamp.hash(&mut h);
        if !self.shells.is_empty() {
            s.shell_output_version().hash(&mut h);
            for id in &self.shells {
                s.shell_output(id).map(str::len).hash(&mut h);
            }
        }
        h.finish()
    }

    pub(crate) fn stamp<S: TimelineHost>(&self, s: &S, session: &str, key: &str) -> u64 {
        let mut h = DefaultHasher::new();
        (self.geometry(s, session, key), rune::text::font_epoch(), stamp_cache::action_stamp(s, &self.ids),
            s.copied_state().session_stamp(session), s.session_directory(session),
            self.links.then(|| s.code_links_version(session)),
            self.math.then(crate::timeline::math_version_tracked),
            self.diagram.then(|| (s.diagrams().open_id(), crate::diagram::shown_id(), rune_kit::mermaid::web_ready_generation(), crate::genui::diagram_width_for(s, Some(session)).to_bits())),
            self.media_stamp(s, session),
            self.text_stamp(s, session),
            super::code_wrap_stamp(s.code_wrap_overrides(), key),
        ).hash(&mut h);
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
}

/// On a cold press the height walk can borrow the steps we just resolved. Only
/// the owned plan goes into the cache; a warm press resolves the measured tail.
pub(crate) struct Prepared<'a> {
    pub(crate) plan: Rc<GroupPlan>,
    pub(crate) fresh: Option<Vec<Step<'a>>>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve<'a, S: TimelineHost>(
    s: &S, t: &'a Transcript, key: &str, start: usize, group: &Rc<GroupLocs>, live: bool, after: bool, build: bool,
) -> Option<Prepared<'a>> {
    let session = &t.session;
    let end = start + group.last()?.entry as usize + 1;
    let scripts = s.full_codemode(session);
    let flatten = s.flatten_code_mode();
    let detail = s.timeline_detail();
    let edits = scripts && detail.placement(crate::detail::Category::Edit) != crate::detail::Placement::Hidden;
    let version = s.transcript_version(session);
    let mut h = DefaultHasher::new();
    (key, start, live, after, detail, opencode_i18n::locale().id(),
        opencode_ui::readability::stamp(), rune::text::font_epoch(), s.wrap_code_blocks(), s.session_directory(session)).hash(&mut h);
    let id = h.finish();
    let mut prefix = None;
    if let Some(version) = version {
        let cached = CACHE.with_borrow_mut(|cache| {
            with_entry(cache, s, t, version, edits, scripts, flatten, |entry| {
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
            if !build || geometry == plan.deps.geometry(s, session, key) {
                return Some(Prepared { plan, fresh: None });
            }
            prefix = Some((plan.clone(), plan.runs.len()));
        }
    }
    if !build { return None; }
    let steps = steps_from_locs(group, t.messages.get(start..end)?, scripts)?;
    let extra = extra_after_for(&steps, after);
    let runs = prefix.as_ref().map_or(&[][..], |(plan, n)| &plan.runs[..*n]);
    let plan = Rc::new(GroupPlan::new(s, session, &steps, group.clone(), live, &extra, runs));
    let bytes = plan.bytes() + if live { group.len() * size_of::<NonZeroU64>() } else { 0 };
    if let Some(version) = version && bytes <= 128 * 1024 {
        let generations = if live { group.iter().map(|loc| generation(t, start, loc)).collect() } else { Box::default() };
        let geometry = plan.deps.geometry(s, session, key);
        CACHE.with_borrow_mut(|cache| {
            with_entry(cache, s, t, version, edits, scripts, flatten, |entry| {
                entry.plans.0.insert_or_evict(id, Entry { clean_end: end, generations, bytes, geometry, plan: plan.clone() });
            })
        });
    }
    Some(Prepared { plan, fresh: Some(steps) })
}
