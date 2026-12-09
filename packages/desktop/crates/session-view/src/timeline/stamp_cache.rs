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

use opencode_kit::model::{self, Message, Transcript};
use opencode_ui::readability::{TableColumns, TableFade, TableLook, TableWidth};

use super::group_hash::{BaseStamp, LookStamp, TurnStamp};
use super::lru::{OwnedSessionKey, SessionKey, SessionLru, sync_opt_str};
use super::row_build::RowShell;
use super::{Projection, RowContent, RowSpec, TurnRowKind};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::turns::Step;

/// Sessions kept hot in the settled-row stamp cache (matches `projection::KEPT`).
const KEPT: usize = 12;
/// Maximum settled rows cached per session (covers viewport + generous overscan/scrollback).
const ROW_CAP: usize = 256;
/// Settled rows retained per kept session across full idle rest.
const ROW_REST_CAP: usize = 64;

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
}

impl TableKnobs {
    fn read(k: &rune_knobs::Knobs) -> Self {
        let look = match k.get(&crate::knobs::TABLE_SURFACE).round() as usize {
            0 => TableLook::Flat,
            2 => TableLook::TonalTray,
            3 => TableLook::Hairline,
            _ => TableLook::ConsoleV2,
        };
        let width = match k.get(&crate::knobs::TABLE_WIDTH).round() as usize {
            1 => TableWidth::BleedRight,
            2 => TableWidth::BleedSymmetric,
            _ => TableWidth::Column,
        };
        let hug = k.get(&crate::knobs::TABLE_HUG) > 0.5;
        let fade = match k.get(&crate::knobs::TABLE_FADE).round() as usize {
            0 => TableFade::Pt16,
            1 => TableFade::Pt36,
            _ => TableFade::Pt56,
        };
        let columns = match k.get(&crate::knobs::TABLE_COLUMNS).round() as usize {
            1 => TableColumns::WidestFirst,
            _ => TableColumns::Proportional,
        };
        let user_markdown = k.get(&crate::knobs::USER_MARKDOWN) > 0.5;
        Self { look, width, hug, fade, columns, user_markdown }
    }

    #[inline]
    pub(super) fn apply(self) {
        opencode_ui::readability::sync_table_knobs(
            self.look,
            self.width,
            self.hug,
            self.fade,
            self.columns,
        );
        opencode_ui::readability::set_user_markdown(self.user_markdown);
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
    pub(super) fold: [u32; 3],
    pub(super) fold_bounce_bits: u32,
    pub(super) turn_flags: [bool; 6],
    pub(super) tile_knobs: u16,
    pub(super) experiments_ver: (bool, u32, u32),
    pub(super) table_knobs: TableKnobs,
    pub(super) fold_user: bool,
    pub(super) smooth_timeline: bool,
    pub(super) reduced_motion: bool,
    pub(super) assistive: bool,
    pub(super) wrap_code: bool,
    pub(super) springing: bool,
    pub(super) sources_enabled: bool,
    pub(super) sources_icons: bool,
    pub(super) media_cfg: u64,
    pub(super) narrow: bool,
    pub(super) divider_gap_bits: u32,
    pub(super) fade: f32,
    pub(super) latest_copy: Option<usize>,
    pub(super) last_text_part: Option<(usize, usize)>,
    pub(super) highlighted_row: Option<Box<str>>,
    pub(super) has_more_above: bool,
    pub(super) ctx_hash: u64,
}

impl TimelineRowCtx {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new<S: TimelineHost>(
        s: &S,
        p: &Pal,
        session: &str,
        t: Option<&Transcript>,
        sticky: f32,
        layout: u64,
        fade: f32,
        latest_copy: Option<usize>,
    ) -> Self {
        let k = s.knobs();
        let look: LookStamp = (
            p.theme,
            p.generation,
            p.dark,
            p.forced,
            p.readable,
            opencode_ui::readability::stamp(),
            opencode_i18n::locale().id(),
            crate::style::hover_none(),
            s.transcript_source_id(),
        );
        let geom = [
            crate::style::content_w().to_bits(),
            crate::scroller::device_scale().to_bits(),
        ];
        let detail = s.timeline_detail();
        let script_diffs = s.full_codemode(session);
        let flatten_cm = s.flatten_code_mode();
        let wrap_code = s.wrap_code_blocks();
        let reduced_motion = s.reduced_motion();
        let smooth_timeline = s.smooth_timeline();
        let tiles = s.timeline_tiles();
        let fold_sp = crate::disclosure::fold(k);
        let fold = [
            sticky.to_bits(),
            fold_sp.duration.to_bits(),
            k.get(&crate::disclosure::FOLD_FEATHER).to_bits(),
        ];
        let fold_bounce_bits = fold_sp.bounce.to_bits();
        let tile_knobs = if tiles { crate::activity::tiles::knobs_stamp(k) } else { 0 };
        let turn_flags = [script_diffs, flatten_cm, wrap_code, reduced_motion, smooth_timeline, tiles];
        let experiments_ver = crate::experiments::version_key(k);
        let table_knobs = TableKnobs::read(k);
        let fold_user = s.fold_user_messages();
        let assistive = s.assistive();
        let springing = crate::disclosure::springing(s);
        let sources_enabled = k.get(&crate::knobs::SOURCES_ENABLED) > 0.5;
        let sources_icons = k.get(&crate::knobs::SOURCES_ICONS) > 0.5;
        let media_cfg = crate::media::Config::read(s.transcript_media(), k).stamp();
        let narrow = crate::style::narrow();
        let divider_gap_bits = k.get(&crate::compaction::DIVIDER_GAP).to_bits();
        let last_text_part = t.and_then(super::parts::last_text_part);
        let highlighted_row = s.timeline_highlighted_row(session).map(Box::from);
        let has_more_above = s.more_above(session);
        let dynamic_hash = compute_dynamic_hash(s, session);
        let mut h = DefaultHasher::new();
        (
            look,
            geom,
            layout,
            detail,
            fold,
            fold_bounce_bits,
            turn_flags,
            tile_knobs,
            experiments_ver,
            [fold_user, assistive, springing, sources_enabled, sources_icons, narrow, has_more_above],
            [divider_gap_bits, fade.to_bits()],
            (latest_copy, last_text_part, dynamic_hash, media_cfg),
        )
            .hash(&mut h);
        Self {
            look,
            geom,
            detail,
            script_diffs,
            flatten_cm,
            fold,
            fold_bounce_bits,
            turn_flags,
            tile_knobs,
            experiments_ver,
            table_knobs,
            fold_user,
            smooth_timeline,
            reduced_motion,
            assistive,
            wrap_code,
            springing,
            sources_enabled,
            sources_icons,
            media_cfg,
            narrow,
            divider_gap_bits,
            fade,
            latest_copy,
            last_text_part,
            highlighted_row,
            has_more_above,
            ctx_hash: h.finish(),
        }
    }

    #[inline]
    pub(super) fn base<'a>(&self, session: &'a str, find_ver: u64, streaming: bool) -> BaseStamp<'a> {
        (session, self.look, find_ver, self.geom, streaming)
    }

    #[inline]
    pub(super) fn turn<'a>(&self, base: BaseStamp<'a>) -> TurnStamp<'a> {
        (base, self.fold, self.detail, self.turn_flags, self.tile_knobs)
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
    s.expanded().all_stamp().hash(&mut h);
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
    crate::copied::stamp(s).hash(&mut h);
    (crate::diagram::shown_id(), s.diagrams().open_id()).hash(&mut h);
    let m = s.media_store();
    (
        m.markdown.version(),
        m.videos.version(),
        m.audio.version(),
        m.media_ui.version(),
        m.viewing.as_ref().map(|v| v.id.as_str()),
    )
        .hash(&mut h);
    super::row_height::math_version_tracked().hash(&mut h);
    let session_dir = s.session_directory(session);
    session_dir.hash(&mut h);
    let active_dir = match s.active_session_id() {
        Some(aid) if aid == session => session_dir,
        Some(aid) => s.session_directory(aid),
        None => None,
    };
    active_dir.hash(&mut h);
    (
        s.code_links_version(),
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

struct CachedRow {
    ver_hash: u64,
    shape: Option<u64>,
    dep_end: usize,
    spec_sig: u64,
    find_ver: u64,
    action_stamp: u64,
    shell_ver: Option<u64>,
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

/// Collects every tool/change id whose `tool_row_action_version` enters a `Group` or `Calls` row.
pub(super) fn collect_action_ids(steps: &[Step<'_>]) -> Box<[Box<str>]> {
    let mut ids = Vec::new();
    for st in steps {
        if let Some(t) = st.tool_ref() {
            ids.push(Box::<str>::from(t.id));
        } else if let Step::Change { msg, script, index, .. } = st {
            ids.push(crate::tools::script::change_id(msg, script, *index).into_boxed_str());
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
    s: &S,
    t: &Transcript,
    r: &RowSpec,
    proj: &Projection,
    ctx: &TimelineRowCtx,
) -> Option<u64> {
    let mut h = DefaultHasher::new();
    match &r.content {
        RowContent::TurnText { message, part, live: false, pt } => {
            if super::row_height::is_turn_text_settling(s, t, *message) {
                return None;
            }
            let Message::Assistant(a) = t.messages.get(*message)? else { return None };
            let part_gen: NonZeroU64 = a.part_gen(*part)?;
            let hold = s.line_hold();
            if !hold.is_empty() && hold.paced(&t.session, &a.id, *part).is_some() {
                return None;
            }
            (TAG_TURN_TEXT, *message, *part, pt.to_bits(), part_gen).hash(&mut h);
            Some(h.finish())
        }
        RowContent::User { message, above, below, top } => {
            if ctx.assistive {
                return None;
            }
            let Message::User { id, .. } = t.messages.get(*message)? else { return None };
            if s.user_glow_at(id).is_some()
                || s.user_menu_open_on(id)
                || !opencode_kit::mention::user_mentions(id).is_empty()
            {
                return None;
            }
            (TAG_USER, *message, *above, *below, top.to_bits(), s.user_status_version(id)).hash(&mut h);
            Some(h.finish())
        }
        RowContent::Turn { start, end, pt, detail: row } => {
            let (_, live) = proj.turn_bounds(*start, *end, row.live);
            if live || row.shimmers {
                return None;
            }
            match &row.kind {
                TurnRowKind::Group { after_changes, group, .. } => {
                    if group.is_empty() || (ctx.tiles() && r.disclosure().contains(":events:")) {
                        return None;
                    }
                    (TAG_GROUP, *start, pt.to_bits(), *after_changes, group.as_ref()).hash(&mut h);
                    Some(h.finish())
                }
                TurnRowKind::Thought { thinking, group } => {
                    if group.is_empty() {
                        return None;
                    }
                    (TAG_THOUGHT, *start, pt.to_bits(), *thinking, group.as_ref()).hash(&mut h);
                    Some(h.finish())
                }
                TurnRowKind::Calls { kind, after_changes, script_loc, group } => {
                    if group.is_empty() {
                        return None;
                    }
                    (TAG_CALLS, *start, pt.to_bits(), *kind, *after_changes, *script_loc, group.as_ref()).hash(&mut h);
                    Some(h.finish())
                }
                TurnRowKind::Question { loc } => {
                    (TAG_QUESTION, *start, pt.to_bits(), *loc).hash(&mut h);
                    Some(h.finish())
                }
                TurnRowKind::Events { group } if !ctx.tiles() && !group.is_empty() => {
                    (TAG_EVENTS, *start, pt.to_bits(), group.as_ref()).hash(&mut h);
                    Some(h.finish())
                }
                _ => None,
            }
        }
        RowContent::TurnFooter { reply, anchor, interrupted, sources } => {
            (TAG_TURN_FOOTER, *reply, *anchor, *interrupted, *sources).hash(&mut h);
            footer_dynamic_sig(s, t, *reply, ctx.narrow, &mut h);
            Some(h.finish())
        }
        _ => None,
    }
}

/// Looks up a cached settled row stamp in `O(1)`. Returns `None` on any miss or invalidation.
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
    CACHE.with_borrow_mut(|cache| {
        let entry = cache.get_mut(&lookup_key as &dyn SessionKey)?;
        entry.sync(s, t, version, ctx.ctx_hash);
        let row = entry.rows.get_mut(r.key.as_str())?;
        if row.spec_sig != sig || row.find_ver != find_ver {
            return None;
        }
        if let Some(sv) = row.shell_ver && s.shell_output_version() != sv {
            return None;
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
    })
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
        shell_ver,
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
        let Ok(mut m) = cell.try_borrow_mut() else { return };
        if kept.is_empty() {
            m.trim_to(0);
            return;
        }
        m.retain_and_shrink(|k, sc| {
            let keep = kept.iter().any(|(src, id)| *src == k.0 && id == &k.1);
            if keep && full_rest {
                sc.rows.trim_to(ROW_REST_CAP);
            }
            keep
        });
    });
}

pub(super) fn cache_bytes() -> usize {
    CACHE.with(|cell| {
        cell.try_borrow().map_or(0, |m| {
            m.table_bytes().saturating_add(m.iter().fold(0usize, |acc, (k, sc)| {
                let rows_bytes = sc.rows.table_bytes().saturating_add(sc.rows.iter().fold(0usize, |a, (rk, rv)| {
                    let ids_bytes = rv.action_ids.len().saturating_mul(std::mem::size_of::<Box<str>>())
                        .saturating_add(rv.action_ids.iter().fold(0usize, |b, id| b.saturating_add(id.len())));
                    a.saturating_add(rk.capacity()).saturating_add(ids_bytes)
                }));
                acc.saturating_add(k.1.capacity())
                    .saturating_add(sc.first_id.as_ref().map_or(0, String::capacity))
                    .saturating_add(sc.last_id.as_ref().map_or(0, String::capacity))
                    .saturating_add(rows_bytes)
            }))
        })
    })
}
