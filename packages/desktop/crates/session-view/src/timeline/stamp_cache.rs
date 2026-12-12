//! Per-timeline hoisted row context and bounded settled-row stamp cache.
//!
//! During live streaming, Rune's `virtual_rows` invokes the row builder for every mounted row on
//! each token delta. Hoisting invariant frame/session memo fields into [`TimelineRowCtx`] and
//! caching settled historical rows' `(shape, ver_hash)` keyed on narrow `transcript_changed_from`
//! bounds and dynamic host stamps lets unchanged historical rows short-circuit directly into
//! `rune::memo` without re-running `row_height::shape`, `text_scan`, `steps_from_locs`,
//! `group_hash`, or full-prompt hashing.

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;
use std::rc::Rc;

use opencode_kit::model::{self, Message, Transcript};
use opencode_ui::readability::{TableColumns, TableFade, TableLook, TableWidth};

use super::group_hash::plan::Dependencies;
use super::group_hash::{BaseStamp, LookStamp, TurnStamp};
use super::lru::{OwnedSessionKey, SessionKey, SessionLru, sync_opt_str};
use super::row_build::RowShell;
use super::{Projection, RowContent, RowSpec, TurnRowKind};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::turns::Step;

/// Sessions kept hot in the settled-row stamp cache (matches `projection::KEPT`).
#[cfg(not(target_arch = "wasm32"))]
const KEPT: usize = 32;
#[cfg(target_arch = "wasm32")]
const KEPT: usize = 8;
/// Maximum settled rows cached per session (covers viewport + generous overscan/scrollback).
#[cfg(not(target_arch = "wasm32"))]
const ROW_CAP: usize = 256;
#[cfg(target_arch = "wasm32")]
const ROW_CAP: usize = 96;
/// Settled rows retained per kept session across full idle rest.
#[cfg(not(target_arch = "wasm32"))]
const ROW_REST_CAP: usize = 64;
#[cfg(target_arch = "wasm32")]
const ROW_REST_CAP: usize = 16;

/// Discriminant tags mixed into `ver_hash` so distinct row kinds never collide.
pub(super) const TAG_TURN_TEXT: u8 = 1;
pub(super) const TAG_GROUP: u8 = 2;
pub(super) const TAG_EVENTS: u8 = 3;
pub(super) const TAG_SUBAGENT: u8 = 4;
pub(super) const TAG_QUESTION: u8 = 5;
pub(super) const TAG_THOUGHT: u8 = 6;
pub(super) const TAG_CALLS: u8 = 7;
pub(super) const TAG_USER: u8 = 8;
pub(super) const TAG_PENDING: u8 = 9;
pub(super) const TAG_PENDING_FOOTER: u8 = 10;
pub(super) const TAG_TURN_FOOTER: u8 = 11;
pub(super) const TAG_TURN_TAIL: u8 = 12;
pub(super) const TAG_TURN_DIFF: u8 = 13;
pub(super) const TAG_TURN_DIVIDER: u8 = 14;
pub(super) const TAG_COMPACTION: u8 = 15;

/// Snapshot of table and user-markdown thread-local knob settings captured once per `timeline()`
/// call and re-applied before deferred row builds so concurrent timelines cannot cross-contaminate.
#[derive(Clone, Copy)]
pub(super) struct TableKnobs {
    look: TableLook,
    width: TableWidth,
    hug: bool,
    fade: TableFade,
    columns: TableColumns,
    user_markdown: bool,
    reduced_motion: bool,
    render_tier: Option<rune::RenderTier>,
}

impl TableKnobs {
    fn read(k: &rune_knobs::Knobs, reduced_motion: bool, render_tier: Option<rune::RenderTier>) -> Self {
        let idx = |knob| k.get(knob).round() as usize;
        Self {
            look: match idx(&crate::knobs::TABLE_SURFACE) { 0 => TableLook::Flat, 2 => TableLook::TonalTray, 3 => TableLook::Hairline, _ => TableLook::ConsoleV2 },
            width: match idx(&crate::knobs::TABLE_WIDTH) { 1 => TableWidth::BleedRight, 2 => TableWidth::BleedSymmetric, _ => TableWidth::Column },
            hug: k.get(&crate::knobs::TABLE_HUG) > 0.5,
            fade: match idx(&crate::knobs::TABLE_FADE) { 0 => TableFade::Pt16, 1 => TableFade::Pt36, _ => TableFade::Pt56 },
            columns: if idx(&crate::knobs::TABLE_COLUMNS) == 1 { TableColumns::WidestFirst } else { TableColumns::Proportional },
            user_markdown: k.get(&crate::knobs::USER_MARKDOWN) > 0.5,
            reduced_motion,
            render_tier,
        }
    }

    #[inline]
    pub(super) fn apply(self) -> crate::style::RenderTierGuard {
        opencode_ui::readability::sync_table_knobs(self.look, self.width, self.hug, self.fade, self.columns);
        opencode_ui::readability::set_user_markdown(self.user_markdown);
        opencode_ui::odometer::set_reduced_motion(self.reduced_motion);
        crate::style::enter_render_tier(self.render_tier)
    }
}

/// Per-timeline invariant memo inputs hoisted once per `timeline()` call.
#[derive(Clone)]
pub(super) struct TimelineRowCtx {
    pub(super) look: LookStamp,
    pub(super) geom: [u32; 2],
    pub(super) detail: crate::detail::Detail,
    pub(super) script_diffs: bool,
    pub(super) flatten_cm: bool,
    pub(super) fold: [u32; 4],
    pub(super) fold_bounce_bits: u32,
    pub(super) turn_flags: [bool; 7],
    pub(super) tile_knobs: u16,
    pub(super) working_shimmer_knobs: u64,
    pub(super) experiments_ver: (bool, u32, u32),
    pub(super) table_knobs: TableKnobs,
    pub(super) fold_user: bool,
    pub(super) smooth_timeline: bool,
    pub(super) reduced_motion: bool,
    pub(super) software_decorative_reduced: bool,
    pub(super) assistive: bool,
    pub(super) wrap_code: bool,
    pub(super) springing: bool,
    pub(super) sources_enabled: bool,
    pub(super) sources_icons: bool,
    pub(super) media_cfg: u64,
    pub(super) narrow: bool,
    pub(super) fade: f32,
    pub(super) latest_copy: Option<usize>,
    pub(super) last_text_part: Option<(usize, usize)>,
    pub(super) highlighted_row: Option<Box<str>>,
    pub(super) has_more_above: bool,
    pub(super) ctx_hash: u64,
    dynamic_hash: u64,
}

impl TimelineRowCtx {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new<S: TimelineHost>(
        s: &S, p: &Pal, session: &str, t: Option<&Transcript>,
        sticky: f32, layout: u64, fade: f32, latest_copy: Option<usize>,
    ) -> Self {
        let k = s.knobs();
        let render_tier = s.render_tier();
        let settled_software = s.is_settled_software();
        let (reduced_motion, smooth_timeline, tiles) = (s.reduced_motion(), s.smooth_timeline(), s.timeline_tiles());
        let software_decorative_reduced = settled_software && !smooth_timeline;
        let look: LookStamp = (
            p.theme, p.generation, p.dark, p.forced, p.readable,
            opencode_ui::readability::stamp(), opencode_i18n::locale().id(),
            [crate::style::hover_none(), settled_software, software_decorative_reduced, smooth_timeline, reduced_motion], s.transcript_source_id(),
            [rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation()],
        );
        let geom = [crate::style::content_w().to_bits(), crate::scroller::device_scale().to_bits()];
        let detail = s.timeline_detail();
        let (script_diffs, flatten_cm, wrap_code) = (s.full_codemode(session), s.flatten_code_mode(), s.wrap_code_blocks());
        let fold_sp = crate::disclosure::fold(k);
        let fold = [sticky.to_bits(), fold_sp.duration.to_bits(), k.get(&crate::disclosure::FOLD_FEATHER).to_bits(), k.get(&crate::knobs::ROW_GROWTH).to_bits()];
        let fold_bounce_bits = fold_sp.bounce.to_bits();
        let tile_knobs = if tiles { crate::activity::tiles::knobs_stamp(k) } else { 0 };
        let working_shimmer_knobs = crate::knobs::working_shimmer_knobs(k);
        let (fold_user, assistive, springing) = (s.fold_user_messages(), s.assistive(), crate::disclosure::springing(s));
        let turn_flags = [script_diffs, flatten_cm, wrap_code, reduced_motion, smooth_timeline, tiles, springing];
        let experiments_ver = crate::experiments::version_key(k);
        let table_knobs = TableKnobs::read(k, reduced_motion, render_tier);
        let (sources_enabled, sources_icons) = (k.get(&crate::knobs::SOURCES_ENABLED) > 0.5, k.get(&crate::knobs::SOURCES_ICONS) > 0.5);
        let media_cfg = crate::media::Config::read(s.transcript_media(), k).stamp();
        let narrow = crate::style::narrow();
        let has_more_above = s.more_above(session);
        let dynamic_hash = compute_dynamic_hash(s, session);
        // Omit `latest_copy` and `last_text_part` from `ctx_hash`: they are validated per-row
        // inside `spec_sig` (`TurnFooter` / `TurnText`) so opening or finishing a new assistant
        // text part during multi-step streaming never clears all cached historical rows.
        let mut h = DefaultHasher::new();
        (
            look, geom, layout, detail, fold, fold_bounce_bits, turn_flags, (tile_knobs, working_shimmer_knobs), experiments_ver,
            [fold_user, assistive, springing, sources_enabled, sources_icons, narrow, has_more_above, settled_software, software_decorative_reduced],
            fade.to_bits(), media_cfg,
        ).hash(&mut h);
        Self {
            look, geom, detail, script_diffs, flatten_cm, fold, fold_bounce_bits, turn_flags, tile_knobs,
            working_shimmer_knobs, experiments_ver, table_knobs, fold_user, smooth_timeline, reduced_motion, software_decorative_reduced,
            assistive, wrap_code, springing, sources_enabled, sources_icons, media_cfg, narrow,
            fade, latest_copy,
            last_text_part: t.and_then(super::parts::last_text_part),
            highlighted_row: s.timeline_highlighted_row(session).map(Box::from),
            has_more_above, dynamic_hash, ctx_hash: h.finish(),
        }
    }

    #[inline]
    pub(super) fn base<'a>(&self, session: &'a str, find_ver: u64, streaming: bool) -> BaseStamp<'a> {
        (session, self.look, find_ver, self.geom, streaming)
    }

    #[inline]
    pub(super) fn turn<'a>(&self, base: BaseStamp<'a>) -> TurnStamp<'a> {
        (base, self.fold, self.detail, self.turn_flags, self.tile_knobs, self.working_shimmer_knobs)
    }

    #[inline]
    pub(super) fn tiles(&self) -> bool {
        self.turn_flags[5]
    }
}

/// Interactive/async host version fingerprint computed once per `timeline()` call.
/// Omits `code_block_lang("ui")` (never wakes dormant UI plugins; UI-fence rows bypass the cache),
/// `shell_output_version` (validated per-row on `Calls` / open `Group`), and `now_minute_ms`
/// (validated per-row on `TurnFooter`).
fn compute_dynamic_hash<S: TimelineHost>(s: &S, session: &str) -> u64 {
    let mut h = DefaultHasher::new();
    if let Some(map) = s.code_wrap_overrides().filter(|m| !m.is_empty()) {
        let mut sum = 0u64;
        for pair in map {
            let mut one = DefaultHasher::new();
            pair.hash(&mut one);
            sum = sum.wrapping_add(one.finish());
        }
        (map.len(), sum).hash(&mut h);
    } else {
        0usize.hash(&mut h);
    }
    s.copied_state().session_stamp(session).hash(&mut h);
    (crate::diagram::shown_id(), s.diagrams().open_id(), rune_kit::mermaid::web_ready_generation()).hash(&mut h);
    let m = s.media_store();
    (
        m.markdown.version(),
        m.videos.version(),
        m.audio.version(),
        m.media_ui.version(),
        m.media.version(),
        m.viewing.as_ref().map(|v| v.id.as_str()),
    )
        .hash(&mut h);
    super::row_height::math_version_tracked().hash(&mut h);
    s.session_directory(session).hash(&mut h);
    (
        s.code_links_version(session),
        s.reply_media_version(session),
        s.message_footer_version(),
        model::prompt_extras_generation(),
    )
        .hash(&mut h);
    h.finish()
}

/// Write-back handle passed into `RowSpec::build_with` on a settled-row cache miss.
#[derive(Clone, Copy)]
pub(super) struct CacheWrite {
    pub(super) shape: Option<u64>,
    pub(super) find_ver: u64,
}

/// Cached settled-row stamp returned on an O(1) hit.
#[derive(Clone, Copy)]
pub(super) struct CacheHit {
    pub(super) ver_hash: u64,
    pub(super) shape: Option<u64>,
    pub(super) hold_math: bool,
    pub(super) collect_math: bool,
}

enum RowDiscCheck {
    None,
    Calls(u64),
    Group(Rc<Dependencies>, u64),
}

struct CachedRow {
    ver_hash: u64,
    shape: Option<u64>,
    dep_end: usize,
    spec_sig: u64,
    find_ver: u64,
    action_stamp: u64,
    disc_check: RowDiscCheck,
    shell_ver: Option<u64>,
    script_file_ver: Option<u64>,
    hold_math: bool,
    collect_math: bool,
    action_ids: Box<[Box<str>]>,
}

struct SessionRowCache {
    version: u64,
    ctx_hash: u64,
    len: usize,
    first_id: Option<String>,
    last_id: Option<String>,
    rows: SessionLru<String, CachedRow, ROW_CAP>,
}

impl SessionRowCache {
    fn new(version: u64, ctx_hash: u64, t: &Transcript) -> Self {
        Self {
            version,
            ctx_hash,
            len: t.messages.len(),
            first_id: t.messages.first().map(|m| m.id().to_owned()),
            last_id: t.messages.last().map(|m| m.id().to_owned()),
            rows: SessionLru::new(),
        }
    }

    fn reset(&mut self, version: u64, ctx_hash: u64, t: &Transcript) {
        self.version = version;
        self.ctx_hash = ctx_hash;
        self.len = t.messages.len();
        sync_opt_str(&mut self.first_id, t.messages.first().map(Message::id));
        sync_opt_str(&mut self.last_id, t.messages.last().map(Message::id));
        self.rows.clear();
    }

    fn same_shape(&self, t: &Transcript) -> bool {
        self.len == t.messages.len()
            && self.first_id.as_deref() == t.messages.first().map(Message::id)
            && self.last_id.as_deref() == t.messages.last().map(Message::id)
    }

    fn sync<S: TimelineHost>(&mut self, s: &S, t: &Transcript, version: u64, ctx_hash: u64) {
        if self.ctx_hash != ctx_hash {
            self.reset(version, ctx_hash, t);
            return;
        }
        if self.version == version && self.same_shape(t) {
            return;
        }
        match s.transcript_changed_from(&t.session, self.version) {
            Some(usize::MAX) => {
                if self.same_shape(t) {
                    self.version = version;
                } else {
                    self.reset(version, ctx_hash, t);
                }
            }
            Some(at) if at == 0 || self.first_id.as_deref() == t.messages.first().map(Message::id) => {
                self.rows.retain_and_shrink(|_, r| r.dep_end <= at);
                self.version = version;
                self.len = t.messages.len();
                sync_opt_str(&mut self.first_id, t.messages.first().map(Message::id));
                sync_opt_str(&mut self.last_id, t.messages.last().map(Message::id));
            }
            _ => self.reset(version, ctx_hash, t),
        }
    }
}

thread_local! {
    static CACHE: RefCell<SessionLru<OwnedSessionKey, SessionRowCache, KEPT>> = RefCell::new(SessionLru::new());
}

#[inline]
pub(super) fn hash_content_ver(tag: u8, ver: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    tag.hash(&mut h);
    ver.hash(&mut h);
    h.finish()
}

#[inline]
pub(super) fn combine_shell_ver(ver_hash: u64, shell: Option<RowShell<'_>>) -> u64 {
    let sv = shell.map(|sh| (sh.highlighted, sh.shaped, sh.mark_id, sh.focus_key));
    let mut h = DefaultHasher::new();
    (ver_hash, sv).hash(&mut h);
    h.finish()
}

/// Exclusive message upper bound covering the turn containing `at` (through the following prompt
/// boundary when present; `usize::MAX` for an open-ended final turn so any appended step evicts it).
pub(super) fn turn_dep_end(t: &Transcript, at: usize) -> usize {
    t.messages
        .get(at + 1..)
        .and_then(|rest| rest.iter().position(|m| matches!(m, Message::User { .. } | Message::Note { .. })))
        .map_or(usize::MAX, |n| at + 1 + n + 1)
}

/// Collects every tool/change/script id whose `tool_row_action_version` or disclosures enter a `Group` or `Calls` row.
pub(super) fn collect_action_ids(steps: &[Step<'_>]) -> Box<[Box<str>]> {
    let mut ids: Vec<Box<str>> = Vec::new();
    for st in steps {
        if let Some(t) = st.tool_ref() {
            ids.push(Box::<str>::from(t.id));
        } else if let Step::Change { msg, script, index, .. } = st {
            ids.push(crate::tools::script::change_id(msg, script, *index).into_boxed_str());
            if !script.is_empty() && !ids.iter().any(|x| &**x == *script) {
                ids.push(Box::<str>::from(*script));
            }
        }
    }
    ids.into_boxed_slice()
}

pub(super) fn action_stamp<S: TimelineHost>(s: &S, ids: &[Box<str>]) -> u64 {
    if ids.is_empty() {
        return 0;
    }
    let mut h = DefaultHasher::new();
    for id in ids {
        s.tool_row_action_version(id).hash(&mut h);
    }
    h.finish()
}

/// Per-row dynamic footer signature (`now_minute_ms`, prompt `user_created`, and resolved
/// `model_name`) so minute ticks and model/catalog updates only affect `TurnFooter` rows.
fn footer_dynamic_sig<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    reply: Option<u32>,
    narrow: bool,
    h: &mut impl Hasher,
) {
    let Some(ri) = reply.map(|i| i as usize) else { return };
    s.now_minute_ms().hash(h);
    let started = t.messages[..ri]
        .iter()
        .rposition(|m| matches!(m, Message::User { .. } | Message::Note { .. }))
        .and_then(|i| match &t.messages[i] {
            Message::User { id, .. } => model::user_created(id),
            _ => None,
        });
    started.hash(h);
    if !narrow {
        let model = t.messages[..=ri].iter().rev().find_map(|m| match m {
            Message::Assistant(a) => a.model.as_ref(),
            _ => None,
        });
        if let Some(m) = model.filter(|m| !m.id.is_empty() || !m.provider.is_empty()) {
            (true, s.model_name(m), &m.variant).hash(h);
        } else {
            false.hash(h);
        }
    }
}

/// Computes the fast per-row structural signature for settled-row cache validation.
/// Returns `None` for row kinds that bypass the settled cache (live rows, subagents, diffs, etc.).
pub(super) fn spec_sig<S: TimelineHost>(
    s: &S, t: &Transcript, r: &RowSpec, proj: &Projection, ctx: &TimelineRowCtx,
) -> Option<u64> {
    let mut h = DefaultHasher::new();
    // Other rows still validate the full host fingerprint. Its changes are local
    // misses, not a wholesale eviction of unrelated settled groups.
    if !matches!(&r.content, RowContent::Turn { detail, .. } if matches!(detail.kind, TurnRowKind::Group { .. })) {
        ctx.dynamic_hash.hash(&mut h);
    }
    match &r.content {
        RowContent::TurnText { message, part, live: false, pt } => {
            if super::row_height::is_turn_text_settling(s, &t.session, &r.key) { return None; }
            let Message::Assistant(a) = t.messages.get(*message)? else { return None };
            let part_gen: NonZeroU64 = a.part_gen(*part)?;
            let hold = s.line_hold();
            if !hold.is_empty() && hold.paced(&t.session, &a.id, *part).is_some() { return None; }
            (TAG_TURN_TEXT, *message, *part, pt.to_bits(), part_gen, ctx.last_text_part == Some((*message, *part)), s.expanded().stamp(&r.key)).hash(&mut h);
        }
        RowContent::User { message, above, below, top } => {
            if ctx.assistive { return None; }
            let Message::User { id, .. } = t.messages.get(*message)? else { return None };
            if s.user_glow_at(id).is_some() || s.user_menu_open_on(id) || !opencode_kit::mention::user_mentions(id).is_empty() {
                return None;
            }
            let expanded = s.expanded();
            let p_state = expanded.get_prefixed(crate::fold::KEY_PREFIX, id).map(|d| std::mem::discriminant(&d));
            (TAG_USER, *message, *above, *below, top.to_bits(), s.user_status_version(id), p_state, expanded.stamp_parts("quote-open:", id, ":")).hash(&mut h);
        }
        RowContent::Turn { start, end, pt, detail: row } => {
            let turn_live = proj.turn_bounds(*start, *end, row.live).1;
            if turn_live && (row.live || row.shimmers) {
                return None;
            }
            match &row.kind {
                TurnRowKind::Group { after_changes, group, .. } if !group.is_empty() && !(ctx.tiles() && r.disclosure().contains(":events:")) => {
                    let disc = r.disclosure();
                    if s.expanded().is_settling_tail(&disc) { return None; }
                    let open = crate::disclosure::is_open(s, &disc, disc.starts_with("r-") && ctx.detail.expanded(crate::detail::Category::Thinking));
                    let shutting = !open && crate::disclosure::is_shutting(s, &disc);
                    let hdr_stamp = s.ends().recall.marks(&t.session).group_header_stamp(&disc, open || shutting);
                    (TAG_GROUP, *start, pt.to_bits(), *after_changes, group.digest, &disc, [open, shutting], hdr_stamp, s.expanded().opening_tail_skip(&disc), s.expanded().opening_tail_until(&disc).map(f64::to_bits)).hash(&mut h);
                }
                TurnRowKind::Thought { thinking, group } if !group.is_empty() => {
                    let default_open = ctx.detail.expanded(crate::detail::Category::Thinking);
                    let (open, shutting) = if s.expanded().none_touched() {
                        (default_open, false)
                    } else {
                        let first = group[0];
                        let hi = (*start + first.entry as usize + 1).min(t.messages.len());
                        let Some(Step::Thought { msg, index, .. }) = first.step(t.messages.get(*start..hi)?, ctx.script_diffs) else { return None };
                        let rkey = format!("r-{msg}-{index}");
                        let o = crate::disclosure::is_open(s, &rkey, default_open);
                        (o, !o && crate::disclosure::is_shutting(s, &rkey))
                    };
                    (TAG_THOUGHT, *start, pt.to_bits(), *thinking, group.as_ref(), [open, shutting]).hash(&mut h);
                }
                TurnRowKind::Calls { kind, after_changes, script_loc, group } if !group.is_empty() => {
                    let files_geom = (*kind == crate::turns::Calls::Files)
                        .then(|| (super::row_height::exact_col_w(s), rune::text::font_epoch()));
                    (TAG_CALLS, *start, pt.to_bits(), *kind, *after_changes, *script_loc, group.as_ref(), files_geom).hash(&mut h);
                }
                TurnRowKind::Question { loc } => {
                    let hi = (*start + loc.entry as usize + 1).min(t.messages.len());
                    let Some(Step::Tool { id, .. }) = loc.step(t.messages.get(*start..hi)?, ctx.script_diffs) else { return None };
                    let expanded = s.expanded();
                    (TAG_QUESTION, *start, pt.to_bits(), *loc, expanded.open_and_shutting_prefixed("question-", id, true), expanded.stamp_parts("tool:", id, "")).hash(&mut h);
                }
                TurnRowKind::Events { group } if !ctx.tiles() && !group.is_empty() => {
                    let open = s.expanded().contains(&r.key);
                    let shutting = !open && crate::disclosure::is_shutting(s, &r.key);
                    (TAG_EVENTS, *start, pt.to_bits(), group.as_ref(), [open, shutting]).hash(&mut h);
                }
                _ => return None,
            }
        }
        RowContent::TurnFooter { reply, anchor, interrupted, sources } => {
            let keep_copy = reply.is_some() && ctx.latest_copy == reply.map(|i| i as usize);
            let sealing = reply.and_then(|i| s.working_state().sealed_footer_id(&t.session, t.messages[i as usize].id()));
            (TAG_TURN_FOOTER, *reply, *anchor, *interrupted, *sources, keep_copy, sealing).hash(&mut h);
            footer_dynamic_sig(s, t, *reply, ctx.narrow, &mut h);
        }
        _ => return None,
    }
    Some(h.finish())
}

/// Check the row signature and its referenced host state without resolving transcript steps.
pub(super) fn lookup<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    r: &RowSpec,
    proj: &Projection,
    ctx: &TimelineRowCtx,
    find_ver: u64,
) -> Option<CacheHit> {
    let version = s.transcript_version(&t.session)?;
    let sig = spec_sig(s, t, r, proj, ctx)?;
    let lookup_key = (s.transcript_source_id(), t.session.as_str());
    let hit = CACHE.with_borrow_mut(|cache| {
        let entry = cache.get_mut(&lookup_key as &dyn SessionKey)?;
        entry.sync(s, t, version, ctx.ctx_hash);
        let row = entry.rows.get_mut(r.key.as_str())?;
        if row.spec_sig != sig || row.find_ver != find_ver {
            return None;
        }
        if let Some(sv) = row.shell_ver && s.shell_output_version() != sv {
            return None;
        }
        if let Some(fv) = row.script_file_ver && s.script_file_version(&t.session) != fv {
            return None;
        }
        match &row.disc_check {
            RowDiscCheck::None => {}
            RowDiscCheck::Calls(ds) => {
                if super::group_hash::ids_disclosure_stamp(s.expanded(), &t.session, None, &row.action_ids, &[]) != *ds {
                    return None;
                }
            }
            RowDiscCheck::Group(deps, stamp) => {
                if deps.stamp(s, &t.session, &r.key) != *stamp {
                    return None;
                }
            }
        }
        if !row.action_ids.is_empty() && action_stamp(s, &row.action_ids) != row.action_stamp {
            return None;
        }
        Some(CacheHit {
            ver_hash: row.ver_hash,
            shape: row.shape,
            hold_math: row.hold_math,
            collect_math: row.collect_math,
        })
    });
    s.record_cache_lookup(hit.is_some());
    hit
}

/// Records a freshly computed settled row stamp for future streaming frames.
#[allow(clippy::too_many_arguments)]
pub(super) fn store<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    r: &RowSpec,
    proj: &Projection,
    ctx: &TimelineRowCtx,
    write: CacheWrite,
    ver_hash: u64,
    dep_end: usize,
    hold_math: bool,
    collect_math: bool,
    shell_ver: Option<u64>,
    action_ids: Box<[Box<str>]>,
) {
    store_with_files(s, t, r, proj, ctx, write, ver_hash, dep_end, hold_math, collect_math, shell_ver, None, action_ids);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn store_with_files<S: TimelineHost>(
    s: &S, t: &Transcript, r: &RowSpec, proj: &Projection, ctx: &TimelineRowCtx, write: CacheWrite,
    ver_hash: u64, dep_end: usize, hold_math: bool, collect_math: bool, shell_ver: Option<u64>,
    script_file_ver: Option<u64>, action_ids: Box<[Box<str>]>,
) {
    let disc_check = if matches!(&r.content, RowContent::Turn { detail, .. } if matches!(detail.kind, TurnRowKind::Calls { .. })) {
        RowDiscCheck::Calls(super::group_hash::ids_disclosure_stamp(s.expanded(), &t.session, None, &action_ids, &[]))
    } else { RowDiscCheck::None };
    insert(s, t, r, proj, ctx, write, ver_hash, dep_end, hold_math, collect_math, shell_ver, script_file_ver, action_ids, disc_check);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn store_group<S: TimelineHost>(
    s: &S, t: &Transcript, r: &RowSpec, proj: &Projection, ctx: &TimelineRowCtx, write: CacheWrite,
    ver_hash: u64, dep_end: usize, body: Option<(Rc<Dependencies>, u64)>,
) {
    let math = body.as_ref().is_some_and(|(d, _)| d.math);
    let check = body.map_or(RowDiscCheck::None, |(deps, stamp)| RowDiscCheck::Group(deps, stamp));
    insert(s, t, r, proj, ctx, write, ver_hash, dep_end, math, false, None, None, Box::new([]), check);
}

#[allow(clippy::too_many_arguments)]
fn insert<S: TimelineHost>(
    s: &S, t: &Transcript, r: &RowSpec, proj: &Projection, ctx: &TimelineRowCtx, write: CacheWrite,
    ver_hash: u64, dep_end: usize, hold_math: bool, collect_math: bool, shell_ver: Option<u64>,
    script_file_ver: Option<u64>, action_ids: Box<[Box<str>]>, disc_check: RowDiscCheck,
) {
    let Some(version) = s.transcript_version(&t.session) else { return };
    let Some(sig) = spec_sig(s, t, r, proj, ctx) else { return };
    let action_st = action_stamp(s, &action_ids);
    let source_id = s.transcript_source_id();
    let lookup_key = (source_id, t.session.as_str());
    let cached = CachedRow {
        ver_hash,
        shape: write.shape,
        dep_end,
        spec_sig: sig,
        find_ver: write.find_ver,
        action_stamp: action_st,
        disc_check,
        shell_ver,
        script_file_ver,
        hold_math,
        collect_math,
        action_ids,
    };
    super::lru::ensure_rest_hook();
    CACHE.with_borrow_mut(|cache| {
        if let Some(entry) = cache.get_mut(&lookup_key as &dyn SessionKey) {
            entry.sync(s, t, version, ctx.ctx_hash);
            entry.rows.insert_or_evict(r.key.clone(), cached);
            return;
        }
        let mut entry = SessionRowCache::new(version, ctx.ctx_hash, t);
        entry.rows.insert_or_evict(r.key.clone(), cached);
        cache.insert_or_evict(OwnedSessionKey(source_id, t.session.clone()), entry);
    });
}

pub(super) fn rest_trim(kept: &[(u64, String)], full_rest: bool) {
    CACHE.with(|cell| {
        super::lru::trim_kept_sessions(cell, kept, |sc| {
            if full_rest {
                sc.rows.trim_to(ROW_REST_CAP);
            }
        });
    });
}

pub(super) fn forget_sessions(ids: &[String]) {
    CACHE.with(|cell| {
        if let Ok(mut m) = cell.try_borrow_mut() {
            m.retain_and_shrink(|k, _| !ids.iter().any(|id| id == &k.1));
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn turn_tail_ver_hash<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    ctx: &TimelineRowCtx,
    base: BaseStamp<'_>,
    row_key: &str,
    reply: Option<usize>,
    anchor: usize,
    tail_detail: &super::TurnTailDetail,
) -> u64 {
    use crate::detail::Category;
    use crate::run_state::{LiveActivity, TurnTailState};
    let (run, busy, tail) = (&tail_detail.run, &tail_detail.busy, &tail_detail.tail);
    let session = t.session.as_str();
    let anchor_msg = &t.messages[anchor];
    let has_text = reply.is_some();
    let copy_id = t.messages[reply.unwrap_or(anchor)].id();
    let is_active = s.active_session_id() == Some(session);
    let (mut tk_buf, mut tk_owned) = ([0u8; 160], String::new());
    let tk = super::row_build::stack_turn_key(&mut tk_buf, &mut tk_owned, session, run);
    let draining = reply.is_some_and(|i| s.line_hold().is_draining(session, t.messages[i].id()));
    let settling = s.working_state().is_settling(session, run);
    let run_st = s.run_state(session);
    let tail_state = super::tail::tail_state(s, session, run_st, *busy || draining, settling, anchor_msg);
    let shown = tail_state.status().is_none() && has_text;
    let interrupted = matches!(tail_state, TurnTailState::Interrupted);
    let detail = ctx.detail;
    let compacting = super::tail::live_compaction(t, s.session_revert(session));
    let fades_mask = super::tail::sync_fades(s, session, tk, tail_state, &detail, compacting, shown, interrupted, has_text);
    let footer_vis = fades_mask.is_some_and(|m| m[2]);
    let words = crate::working::status(s, run_st);
    let is_thinking = matches!(tail_state, TurnTailState::Live(LiveActivity::Thinking));
    let live_thought_ver = (is_thinking && detail.placement(Category::Thinking) == crate::detail::Placement::Grouped).then(|| {
        let lt = super::tail::grouped_live_thoughts_indexed(s, t, *busy, is_thinking, &detail);
        let default_open = detail.expanded(Category::Thinking);
        let open = lt.as_ref().is_some_and(|it| it.thoughts.has_details && crate::disclosure::is_open(s, &it.thoughts.key, default_open));
        let heading = super::tail::thought_heading(s, session, lt.as_ref().map(|it| &it.thoughts), open);
        let details = lt.map(|it| {
            let (lt, locs) = (it.thoughts, it.locs);
            let closing = lt.has_details && !open && crate::disclosure::is_shutting(s, &lt.key);
            let (body_hash, async_ver) = if open || closing {
                let mut h = DefaultHasher::new();
                ctx.fade.to_bits().hash(&mut h);
                let (mut has_math, mut has_mermaid) = (false, false);
                for (part, &(mi, pi, _)) in lt.parts.iter().zip(&locs) {
                    if !part.streaming && part.body.is_settled() {
                        let m = part.body.may_have_math();
                        let d = part.body.may_have_mermaid();
                        has_math |= m;
                        has_mermaid |= d;
                        (0u8, part.body.len(), part.body.content_hash(), m, d).hash(&mut h);
                    } else {
                        let part_gen = match t.messages.get(mi) {
                            Some(Message::Assistant(a)) => a.part_gen(pi),
                            _ => None,
                        };
                        let proof = t.reasoning_append_proof(mi, pi);
                        let cow = part.body.as_cow();
                        let scan = super::row_height::text_scan(part_gen, proof, cow.as_ref(), part.streaming);
                        has_math |= scan.has(super::row_height::FLAG_MATH);
                        has_mermaid |= scan.has(super::row_height::FLAG_MERMAID);
                        (1u8, scan.hash, part.body.len(), part.streaming).hash(&mut h);
                    }
                }
                super::row_build::hold_math_if(s, has_math);
                let async_v = (
                    has_math.then(super::row_height::math_version_tracked),
                    has_mermaid.then(|| (s.diagrams().open_id(), rune_kit::mermaid::web_ready_generation())),
                );
                (Some(h.finish()), Some(async_v))
            } else {
                (None, None)
            };
            (lt.key, lt.has_details, open, closing, body_hash, async_ver)
        });
        (heading, details)
    });
    let launch_ver = is_active.then(|| {
        let f = &s.working_state().fades;
        (row_key.strip_prefix("tail-").is_some_and(|turn| f.launched(turn)), f.launches())
    });
    let retry_stamp = matches!(tail_state, TurnTailState::Live(LiveActivity::Retrying))
        .then(|| crate::run_state::open_retry(t, s.session_revert(session)).map(|r| crate::turn_errors::retry_copy_for(s, r)))
        .flatten();
    let sources = (ctx.sources_enabled && !interrupted).then(|| reply.and_then(|i| super::parts::sources_of(s, t, i))).flatten();
    let favicons = (sources.is_some() && ctx.sources_icons).then(|| s.media_store().markdown.version());
    let copy_y = super::parts::footer_top(t, reply, sources.is_some());
    let footer = super::tail::lane_footer(copy_y, has_text, interrupted);
    let meta = reply.filter(|_| shown || interrupted || footer_vis).map(|i| super::parts::reply_meta_stamp(s, t, i));
    let copied = crate::copied::is_copied_prefixed(s, "copy-", copy_id);
    let footer_ver = s.message_footer_version();
    let footer_info = (footer_ver != 0).then(|| super::tail::turn_footer_info(t, reply.unwrap_or(anchor), tail_state.status().is_none())).flatten();
    let k = s.knobs();
    let tail_geom = ([tail.to_bits(), copy_y.to_bits(), footer.to_bits(), crate::knobs::actions_tail(k).duration.to_bits()], crate::knobs::working_knobs_stamp(k));
    let working_ver = (s.working_state().since(session).map(f64::to_bits), s.working_state().label(), is_active.then(|| s.working_state().transition_gen_for(session)));
    let turn_media_ver = (shown && !interrupted && s.transcript_media()).then(|| crate::media::turn::turn_media_stamp(s, t, reply.unwrap_or(anchor), ctx.media_cfg, ctx.detail));
    let ver = (
        ctx.turn(base), &**run, copy_id,
        [*busy, draining, settling, has_text, is_active, copied, compacting],
        (run_st, tail_state, words, fades_mask, working_ver),
        tail_geom,
        (live_thought_ver, launch_ver, retry_stamp, sources, favicons, meta),
        (s.turn_tail_extra_version(session), footer_ver, footer_info, turn_media_ver),
    );
    hash_content_ver(TAG_TURN_TAIL, ver)
}

pub(super) fn cache_bytes() -> usize {
    CACHE.with(|cell| {
        cell.try_borrow().map_or(0, |m| {
            m.table_bytes().saturating_add(m.iter().fold(0usize, |acc, (k, sc)| {
                let rows_bytes = sc.rows.table_bytes().saturating_add(sc.rows.iter().fold(0usize, |a, (rk, rv)| {
                    let ids_bytes = rv.action_ids.len().saturating_mul(std::mem::size_of::<Box<str>>())
                        .saturating_add(rv.action_ids.iter().fold(0usize, |b, id| b.saturating_add(id.len())));
                    let group = match &rv.disc_check { RowDiscCheck::Group(d, _) if Rc::strong_count(d) == 1 => d.bytes(), _ => 0 };
                    a.saturating_add(rk.capacity()).saturating_add(ids_bytes).saturating_add(group)
                }));
                acc.saturating_add(k.1.capacity())
                    .saturating_add(sc.first_id.as_ref().map_or(0, String::capacity))
                    .saturating_add(sc.last_id.as_ref().map_or(0, String::capacity))
                    .saturating_add(rows_bytes)
            }))
        })
    })
}
