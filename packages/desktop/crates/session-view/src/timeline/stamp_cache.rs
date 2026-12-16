//! Per-timeline hoisted row context and bounded settled-row stamp cache.
//!
//! During live streaming, Rune's `virtual_rows` invokes the row builder for every mounted row on
//! each token delta. Hoisting invariant frame/session memo fields into [`TimelineRowCtx`] and
//! caching settled historical rows' `(shape, ver_hash)` keyed on narrow `transcript_changed_from`
//! bounds and dynamic host stamps lets unchanged historical rows short-circuit directly into
//! `rune::memo` without re-running `row_height::shape`, `text_scan`, `steps_from_locs`,
//! `group_hash`, or full-prompt hashing.

#[path = "stamp_inner.rs"]
mod inner;
#[path = "sig.rs"]
mod sig;

pub(super) use sig::{is_subagent_running, spec_sig, turn_tail_ver_hash, user_mentions_hash};

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::{Message, Transcript};
use opencode_ui::readability::{TableColumns, TableFade, TableLook, TableWidth};

use super::group_hash::plan::Dependencies;
use super::group_hash::{BaseStamp, LookStamp, TurnStamp};
use super::lru::{OwnedSessionKey, SessionLru, sync_opt_str};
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
pub(super) const TAG_NOTICE: u8 = 16;
pub(super) const TAG_FORK_ORIGIN: u8 = 17;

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
    fn read(
        k: &rune_knobs::Knobs,
        reduced_motion: bool,
        render_tier: Option<rune::RenderTier>,
    ) -> Self {
        let idx = |knob| k.get(knob).round() as usize;
        Self {
            look: match idx(&crate::knobs::TABLE_SURFACE) {
                0 => TableLook::Flat,
                2 => TableLook::TonalTray,
                3 => TableLook::Hairline,
                _ => TableLook::ConsoleV2,
            },
            width: match idx(&crate::knobs::TABLE_WIDTH) {
                1 => TableWidth::BleedRight,
                2 => TableWidth::BleedSymmetric,
                _ => TableWidth::Column,
            },
            hug: k.get(&crate::knobs::TABLE_HUG) > 0.5,
            fade: match idx(&crate::knobs::TABLE_FADE) {
                0 => TableFade::Pt16,
                1 => TableFade::Pt36,
                _ => TableFade::Pt56,
            },
            columns: if idx(&crate::knobs::TABLE_COLUMNS) == 1 {
                TableColumns::WidestFirst
            } else {
                TableColumns::Proportional
            },
            user_markdown: k.get(&crate::knobs::USER_MARKDOWN) > 0.5,
            reduced_motion,
            render_tier,
        }
    }

    #[inline]
    pub(super) fn apply(self) -> crate::style::RenderTierGuard {
        opencode_ui::readability::sync_table_knobs(
            self.look,
            self.width,
            self.hug,
            self.fade,
            self.columns,
        );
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
        s: &S,
        p: &Pal,
        session: &str,
        t: Option<&Transcript>,
        sticky: f32,
        layout: u64,
        fade: f32,
        latest_copy: Option<usize>,
    ) -> Self {
        let dynamic_hash = inner::hash_dynamic(inner::DynamicHashInputs {
            code_wrap_overrides: s.code_wrap_overrides(),
            copied_stamp: s.copied_state().session_stamp(session),
            diagram_open_id: s.diagrams().open_id(),
            media_store: s.media_store(),
            session_dir: s.session_directory(session),
            code_links_ver: s.code_links_version(session),
            reply_media_ver: s.reply_media_version(session),
            message_footer_ver: s.message_footer_version(),
            favorite_ver: s.favorite_version(),
        });
        inner::build_row_ctx(
            inner::RowCtxInputs {
                render_tier: s.render_tier(),
                settled_software: s.is_settled_software(),
                reduced_motion: s.reduced_motion(),
                smooth_timeline: s.smooth_timeline(),
                tiles: s.timeline_tiles(),
                source_id: s.transcript_source_id(),
                detail: s.timeline_detail(),
                script_diffs: s.full_codemode(session),
                flatten_cm: s.flatten_code_mode(),
                wrap_code: s.wrap_code_blocks(),
                fold_user: s.fold_user_messages(),
                assistive: s.assistive(),
                springing: crate::disclosure::springing(s),
                transcript_media: s.transcript_media(),
                sources_enabled: s.sources_enabled(),
                has_more_above: s.more_above(session),
                dynamic_hash,
                sticky,
                layout,
                fade,
                latest_copy,
                highlighted_row: s.timeline_highlighted_row(session),
            },
            p,
            s.knobs(),
            t,
        )
    }

    #[inline]
    pub(super) fn base<'a>(
        &self,
        session: &'a str,
        find_ver: u64,
        streaming: bool,
    ) -> BaseStamp<'a> {
        (session, self.look, find_ver, self.geom, streaming)
    }

    #[inline]
    pub(super) fn turn<'a>(&self, base: BaseStamp<'a>) -> TurnStamp<'a> {
        (
            base,
            self.fold,
            self.detail,
            self.turn_flags,
            self.tile_knobs,
            self.working_shimmer_knobs,
        )
    }

    #[inline]
    pub(super) fn tiles(&self) -> bool {
        self.turn_flags[5]
    }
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
        .and_then(|rest| {
            rest.iter()
                .position(|m| matches!(m, Message::User { .. } | Message::Note { .. }))
        })
        .map_or(usize::MAX, |n| at + 1 + n + 1)
}

/// Collects every tool/change/script id whose `tool_row_action_version` or disclosures enter a `Group` or `Calls` row.
pub(super) fn collect_action_ids(steps: &[Step<'_>]) -> Box<[Box<str>]> {
    let mut ids: Vec<Box<str>> = Vec::new();
    for st in steps {
        if let Some(t) = st.tool_ref() {
            ids.push(Box::<str>::from(t.id));
        } else if let Step::Change {
            msg, script, index, ..
        } = st
        {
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
    let changed_from = |since: u64| s.transcript_changed_from(&t.session, since);
    let shell_ver = || s.shell_output_version();
    let script_file_ver = || s.script_file_version(&t.session);
    let group_stamp = |deps: &Dependencies| deps.stamp(s, &t.session, &r.key);
    let act_stamp = |ids: &[Box<str>]| action_stamp(s, ids);
    let host = inner::LookupHost {
        source_id: s.transcript_source_id(),
        version,
        ctx_hash: ctx.ctx_hash,
        sig,
        find_ver,
        expanded: s.expanded(),
        changed_from: &changed_from,
        shell_ver: &shell_ver,
        script_file_ver: &script_file_ver,
        group_stamp: &group_stamp,
        action_stamp: &act_stamp,
    };
    let hit = inner::lookup_cached(t, r.key.as_str(), &host);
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
    store_with_files(
        s,
        t,
        r,
        proj,
        ctx,
        write,
        ver_hash,
        dep_end,
        hold_math,
        collect_math,
        shell_ver,
        None,
        action_ids,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn store_with_files<S: TimelineHost>(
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
    script_file_ver: Option<u64>,
    action_ids: Box<[Box<str>]>,
) {
    let disc_check = if matches!(&r.content, RowContent::Turn { detail, .. } if matches!(detail.kind, TurnRowKind::Calls { .. }))
    {
        RowDiscCheck::Calls(super::group_hash::ids_disclosure_stamp(
            s.expanded(),
            &t.session,
            None,
            &action_ids,
            &[],
        ))
    } else {
        RowDiscCheck::None
    };
    insert(
        s,
        t,
        r,
        proj,
        ctx,
        write,
        ver_hash,
        dep_end,
        hold_math,
        collect_math,
        shell_ver,
        script_file_ver,
        action_ids,
        disc_check,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn store_group<S: TimelineHost>(
    s: &S,
    t: &Transcript,
    r: &RowSpec,
    proj: &Projection,
    ctx: &TimelineRowCtx,
    write: CacheWrite,
    ver_hash: u64,
    dep_end: usize,
    body: Option<(Rc<Dependencies>, u64)>,
) {
    let math = body.as_ref().is_some_and(|(d, _)| d.math);
    let check = body.map_or(RowDiscCheck::None, |(deps, stamp)| {
        RowDiscCheck::Group(deps, stamp)
    });
    insert(
        s,
        t,
        r,
        proj,
        ctx,
        write,
        ver_hash,
        dep_end,
        math,
        false,
        None,
        None,
        Box::new([]),
        check,
    );
}

#[allow(clippy::too_many_arguments)]
fn insert<S: TimelineHost>(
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
    script_file_ver: Option<u64>,
    action_ids: Box<[Box<str>]>,
    disc_check: RowDiscCheck,
) {
    let Some(version) = s.transcript_version(&t.session) else {
        return;
    };
    let Some(sig) = spec_sig(s, t, r, proj, ctx) else {
        return;
    };
    let action_st = action_stamp(s, &action_ids);
    let changed_from = |since: u64| s.transcript_changed_from(&t.session, since);
    inner::insert_cached(
        t,
        inner::InsertParams {
            source_id: s.transcript_source_id(),
            version,
            ctx_hash: ctx.ctx_hash,
            row_key: r.key.clone(),
            write,
            ver_hash,
            dep_end,
            sig,
            action_stamp: action_st,
            hold_math,
            collect_math,
            shell_ver,
            script_file_ver,
            action_ids,
            disc_check,
        },
        &changed_from,
    );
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

pub(super) fn cache_bytes() -> usize {
    CACHE.with(|cell| {
        cell.try_borrow().map_or(0, |m| {
            m.table_bytes()
                .saturating_add(m.iter().fold(0usize, |acc, (k, sc)| {
                    let rows_bytes = sc.rows.table_bytes().saturating_add(sc.rows.iter().fold(
                        0usize,
                        |a, (rk, rv)| {
                            let ids_bytes = rv
                                .action_ids
                                .len()
                                .saturating_mul(std::mem::size_of::<Box<str>>())
                                .saturating_add(
                                    rv.action_ids
                                        .iter()
                                        .fold(0usize, |b, id| b.saturating_add(id.len())),
                                );
                            let group = match &rv.disc_check {
                                RowDiscCheck::Group(d, _) if Rc::strong_count(d) == 1 => d.bytes(),
                                _ => 0,
                            };
                            a.saturating_add(rk.capacity())
                                .saturating_add(ids_bytes)
                                .saturating_add(group)
                        },
                    ));
                    acc.saturating_add(k.1.capacity())
                        .saturating_add(sc.first_id.as_ref().map_or(0, String::capacity))
                        .saturating_add(sc.last_id.as_ref().map_or(0, String::capacity))
                        .saturating_add(rows_bytes)
                }))
        })
    })
}
