//! Non-generic context builders, dynamic hashers, and settled-row cache mechanics
//! outlined from [`super`].

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::{self, Message, ProseText, Transcript};

use super::super::group_hash::plan::Dependencies;
use super::super::group_hash::{BaseStamp, LookStamp};
use super::super::lru::{OwnedSessionKey, SessionKey, prepend_matches, sync_opt_str};
use super::super::{RowContent, RowSpec, TurnRowKind};
use super::{
    CACHE, CacheHit, CacheWrite, CachedRow, RowDiscCheck, SessionRowCache, TAG_TURN_TAIL,
    TableKnobs, TimelineRowCtx, hash_content_ver,
};
use crate::palette::Pal;

pub(super) struct RowCtxInputs<'a> {
    pub(super) render_tier: Option<rune::RenderTier>,
    pub(super) settled_software: bool,
    pub(super) reduced_motion: bool,
    pub(super) smooth_timeline: bool,
    pub(super) tiles: bool,
    pub(super) source_id: u64,
    pub(super) detail: crate::detail::Detail,
    pub(super) script_diffs: bool,
    pub(super) flatten_cm: bool,
    pub(super) wrap_code: bool,
    pub(super) fold_user: bool,
    pub(super) assistive: bool,
    pub(super) screen_reader: bool,
    pub(super) springing: bool,
    pub(super) transcript_media: bool,
    pub(super) sources_enabled: bool,
    pub(super) has_more_above: bool,
    pub(super) dynamic_hash: u64,
    pub(super) sticky: f32,
    pub(super) layout: u64,
    pub(super) fade: f32,
    pub(super) latest_copy: Option<usize>,
    pub(super) highlighted_row: Option<&'a str>,
}

#[inline(never)]
pub(super) fn build_row_ctx(
    inp: RowCtxInputs<'_>,
    p: &Pal,
    k: &rune_knobs::Knobs,
    t: Option<&Transcript>,
) -> TimelineRowCtx {
    let software_decorative_reduced = inp.settled_software && !inp.smooth_timeline;
    let look: LookStamp = (
        p.theme,
        p.generation,
        p.dark,
        p.forced,
        p.readable,
        opencode_ui::readability::stamp(),
        opencode_i18n::locale().id(),
        [
            crate::style::hover_none(),
            inp.settled_software,
            software_decorative_reduced,
            inp.smooth_timeline,
            inp.reduced_motion,
        ],
        inp.source_id,
        [
            rune_kit::syntax::web_ready_generation(),
            rune_kit::mermaid::web_ready_generation(),
        ],
    );
    let geom = [
        crate::style::content_w().to_bits(),
        crate::scroller::device_scale().to_bits(),
    ];
    let fold_sp = crate::disclosure::fold(k);
    let fold = [
        inp.sticky.to_bits(),
        fold_sp.duration.to_bits(),
        k.get(&crate::disclosure::FOLD_FEATHER).to_bits(),
        k.get(&crate::knobs::ROW_GROWTH).to_bits(),
    ];
    let fold_bounce_bits = fold_sp.bounce.to_bits();
    let tile_knobs = if inp.tiles {
        crate::activity::tiles::knobs_stamp(k)
    } else {
        0
    };
    let working_shimmer_knobs = crate::knobs::working_shimmer_knobs(k);
    let turn_flags = [
        inp.script_diffs,
        inp.flatten_cm,
        inp.wrap_code,
        inp.reduced_motion,
        inp.smooth_timeline,
        inp.tiles,
        inp.springing,
    ];
    let experiments_ver = crate::experiments::version_key(k);
    let table_knobs = TableKnobs::read(k, inp.reduced_motion, inp.render_tier);
    let (sources_enabled, sources_icons) = (
        inp.sources_enabled,
        k.get(&crate::knobs::SOURCES_ICONS) > 0.5,
    );
    let media_cfg = crate::media::Config::read(inp.transcript_media, k).stamp();
    let narrow = crate::style::narrow();
    // Omit `latest_copy`, `last_text_part`, and global `springing` from `ctx_hash`: they are
    // validated per-row inside `spec_sig` (`TurnFooter`, `TurnText`, and open/shutting disclosure
    // rows) so streaming transitions or fold-motion toggles never evict settled historical rows.
    let mut h = DefaultHasher::new();
    (
        look,
        geom,
        inp.layout,
        inp.detail,
        fold,
        fold_bounce_bits,
        [
            inp.script_diffs,
            inp.flatten_cm,
            inp.wrap_code,
            inp.reduced_motion,
            inp.smooth_timeline,
            inp.tiles,
        ],
        (tile_knobs, working_shimmer_knobs),
        experiments_ver,
        [
            inp.fold_user,
            inp.assistive,
            inp.screen_reader,
            sources_enabled,
            sources_icons,
            narrow,
            inp.has_more_above,
            inp.settled_software,
            software_decorative_reduced,
        ],
        inp.fade.to_bits(),
        media_cfg,
    )
        .hash(&mut h);
    TimelineRowCtx {
        look,
        geom,
        detail: inp.detail,
        script_diffs: inp.script_diffs,
        flatten_cm: inp.flatten_cm,
        fold,
        fold_bounce_bits,
        turn_flags,
        tile_knobs,
        working_shimmer_knobs,
        experiments_ver,
        table_knobs,
        fold_user: inp.fold_user,
        smooth_timeline: inp.smooth_timeline,
        reduced_motion: inp.reduced_motion,
        software_decorative_reduced,
        assistive: inp.assistive,
        screen_reader: inp.screen_reader,
        wrap_code: inp.wrap_code,
        springing: inp.springing,
        sources_enabled,
        sources_icons,
        media_cfg,
        narrow,
        fade: inp.fade,
        latest_copy: inp.latest_copy,
        last_text_part: t.and_then(super::super::parts::last_text_part),
        highlighted_row: inp.highlighted_row.map(Box::from),
        has_more_above: inp.has_more_above,
        dynamic_hash: inp.dynamic_hash,
        ctx_hash: h.finish(),
    }
}

pub(super) struct DynamicHashInputs<'a> {
    pub(super) code_wrap_stamp: u64,
    pub(super) copied_stamp: u64,
    pub(super) diagram_open_id: Option<u64>,
    pub(super) media_store: &'a crate::images::MediaStore,
    pub(super) session_dir: Option<&'a str>,
    pub(super) code_links_ver: u64,
    pub(super) reply_media_ver: u64,
    pub(super) message_footer_ver: u64,
}

#[inline(never)]
pub(super) fn hash_dynamic(inp: DynamicHashInputs<'_>) -> u64 {
    let mut h = DefaultHasher::new();
    inp.code_wrap_stamp.hash(&mut h);
    inp.copied_stamp.hash(&mut h);
    (
        crate::diagram::shown_id(),
        inp.diagram_open_id,
        rune_kit::mermaid::web_ready_generation(),
    )
        .hash(&mut h);
    let m = inp.media_store;
    (
        m.markdown.version(),
        m.videos.version(),
        m.audio.version(),
        m.media_ui.version(),
        m.media.version(),
        m.viewing.as_ref().map(|v| v.id.as_str()),
    )
        .hash(&mut h);
    super::super::row_height::math_version_tracked().hash(&mut h);
    inp.session_dir.hash(&mut h);
    (
        inp.code_links_ver,
        inp.reply_media_ver,
        inp.message_footer_ver,
        model::prompt_extras_generation(),
    )
        .hash(&mut h);
    h.finish()
}

#[inline(never)]
pub(super) fn sync_session_cache(
    entry: &mut SessionRowCache,
    t: &Transcript,
    version: u64,
    ctx_hash: u64,
    change_since: &dyn Fn(u64) -> Option<(usize, usize)>,
) {
    if entry.ctx_hash != ctx_hash {
        entry.reset(version, ctx_hash, t);
        return;
    }
    if entry.version == version && entry.same_shape(t) {
        return;
    }
    match change_since(entry.version) {
        Some((0, usize::MAX)) => {
            if entry.same_shape(t) {
                entry.version = version;
            } else {
                entry.reset(version, ctx_hash, t);
            }
        }
        Some((by, dirty))
            if prepend_matches(
                t,
                entry.len,
                entry.first_id.as_deref(),
                entry.last_id.as_deref(),
                by,
                dirty,
            ) =>
        {
            // When the prior prefix started mid-turn (no leading `User`), turn-scoped backward
            // scans (footer/sources/media) in that orphan leading turn now reach into `0..by`.
            let seam_end = if matches!(t.messages.get(by), Some(Message::User { .. })) {
                0
            } else {
                t.messages[by..]
                    .iter()
                    .position(|m| matches!(m, Message::User { .. }))
                    .map_or(usize::MAX, |n| by + n + 1)
            };
            if seam_end == usize::MAX {
                entry.reset(version, ctx_hash, t);
                return;
            }
            entry.rows.retain_and_shrink(|_, r| {
                if r.dep_end == 0 {
                    return true;
                }
                let shifted = r.dep_end.saturating_add(by);
                if shifted > seam_end && shifted <= dirty {
                    r.dep_end = shifted;
                    true
                } else {
                    false
                }
            });
            entry.version = version;
            entry.len = t.messages.len();
            sync_opt_str(&mut entry.first_id, t.messages.first().map(Message::id));
            sync_opt_str(&mut entry.last_id, t.messages.last().map(Message::id));
        }
        Some((0, at))
            if at == 0 || entry.first_id.as_deref() == t.messages.first().map(Message::id) =>
        {
            entry.rows.retain_and_shrink(|_, r| r.dep_end <= at);
            entry.version = version;
            entry.len = t.messages.len();
            sync_opt_str(&mut entry.first_id, t.messages.first().map(Message::id));
            sync_opt_str(&mut entry.last_id, t.messages.last().map(Message::id));
        }
        _ => entry.reset(version, ctx_hash, t),
    }
}

pub(super) struct LookupHost<'a> {
    pub(super) source_id: u64,
    pub(super) version: u64,
    pub(super) ctx_hash: u64,
    pub(super) sig: u64,
    pub(super) find_ver: u64,
    pub(super) expanded: &'a crate::disclosure::Disclosures,
    pub(super) change_since: &'a dyn Fn(u64) -> Option<(usize, usize)>,
    pub(super) shell_ver: &'a dyn Fn() -> u64,
    pub(super) script_file_ver: &'a dyn Fn() -> u64,
    pub(super) group_stamp: &'a dyn Fn(&Dependencies) -> u64,
    pub(super) action_stamp: &'a dyn Fn(&[Box<str>]) -> u64,
}

#[inline(never)]
pub(super) fn lookup_cached(
    t: &Transcript,
    row_key: &str,
    host: &LookupHost<'_>,
) -> Option<CacheHit> {
    let lookup_key = (host.source_id, t.session.as_str());
    CACHE.with_borrow_mut(|cache| {
        let entry = cache.get_mut(&lookup_key as &dyn SessionKey)?;
        sync_session_cache(entry, t, host.version, host.ctx_hash, host.change_since);
        let row = entry.rows.get_mut(row_key)?;
        if row.spec_sig != host.sig || row.find_ver != host.find_ver {
            return None;
        }
        if let Some(sv) = row.shell_ver
            && (host.shell_ver)() != sv
        {
            return None;
        }
        if let Some(fv) = row.script_file_ver
            && (host.script_file_ver)() != fv
        {
            return None;
        }
        match &row.disc_check {
            RowDiscCheck::None => {}
            RowDiscCheck::Calls(ds) => {
                if super::super::group_hash::ids_disclosure_stamp(
                    host.expanded,
                    &t.session,
                    None,
                    &row.action_ids,
                    &[],
                ) != *ds
                {
                    return None;
                }
            }
            RowDiscCheck::Group(deps, stamp) => {
                if (host.group_stamp)(deps) != *stamp {
                    return None;
                }
            }
        }
        if !row.action_ids.is_empty() && (host.action_stamp)(&row.action_ids) != row.action_stamp {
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

pub(super) struct StoreHost<'a> {
    pub(super) source_id: u64,
    pub(super) version: Option<u64>,
    pub(super) expanded: &'a crate::disclosure::Disclosures,
    pub(super) sig: &'a dyn Fn() -> Option<u64>,
    pub(super) action_stamp: &'a dyn Fn(&[Box<str>]) -> u64,
    pub(super) change_since: &'a dyn Fn(u64) -> Option<(usize, usize)>,
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn store_with_files(
    host: &StoreHost<'_>,
    t: &Transcript,
    r: &RowSpec,
    ctx_hash: u64,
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
        RowDiscCheck::Calls(super::super::group_hash::ids_disclosure_stamp(
            host.expanded,
            &t.session,
            None,
            &action_ids,
            &[],
        ))
    } else {
        RowDiscCheck::None
    };
    insert(
        host,
        t,
        &r.key,
        ctx_hash,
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

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn store_group(
    host: &StoreHost<'_>,
    t: &Transcript,
    row_key: &str,
    ctx_hash: u64,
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
        host,
        t,
        row_key,
        ctx_hash,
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

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn insert(
    host: &StoreHost<'_>,
    t: &Transcript,
    row_key: &str,
    ctx_hash: u64,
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
    let Some(version) = host.version else {
        return;
    };
    let Some(sig) = (host.sig)() else {
        return;
    };
    let action_stamp = (host.action_stamp)(&action_ids);
    insert_cached(
        t,
        InsertParams {
            source_id: host.source_id,
            version,
            ctx_hash,
            row_key: row_key.to_owned(),
            write,
            ver_hash,
            dep_end,
            sig,
            action_stamp,
            hold_math,
            collect_math,
            shell_ver,
            script_file_ver,
            action_ids,
            disc_check,
        },
        host.change_since,
    );
}

pub(super) struct InsertParams {
    pub(super) source_id: u64,
    pub(super) version: u64,
    pub(super) ctx_hash: u64,
    pub(super) row_key: String,
    pub(super) write: CacheWrite,
    pub(super) ver_hash: u64,
    pub(super) dep_end: usize,
    pub(super) sig: u64,
    pub(super) action_stamp: u64,
    pub(super) hold_math: bool,
    pub(super) collect_math: bool,
    pub(super) shell_ver: Option<u64>,
    pub(super) script_file_ver: Option<u64>,
    pub(super) action_ids: Box<[Box<str>]>,
    pub(super) disc_check: RowDiscCheck,
}

#[inline(never)]
pub(super) fn insert_cached(
    t: &Transcript,
    params: InsertParams,
    change_since: &dyn Fn(u64) -> Option<(usize, usize)>,
) {
    let lookup_key = (params.source_id, t.session.as_str());
    let cached = CachedRow {
        ver_hash: params.ver_hash,
        shape: params.write.shape,
        dep_end: params.dep_end,
        spec_sig: params.sig,
        find_ver: params.write.find_ver,
        action_stamp: params.action_stamp,
        disc_check: params.disc_check,
        shell_ver: params.shell_ver,
        script_file_ver: params.script_file_ver,
        hold_math: params.hold_math,
        collect_math: params.collect_math,
        action_ids: params.action_ids,
    };
    super::super::lru::ensure_rest_hook();
    CACHE.with_borrow_mut(|cache| {
        if let Some(entry) = cache.get_mut(&lookup_key as &dyn SessionKey) {
            sync_session_cache(entry, t, params.version, params.ctx_hash, change_since);
            entry.rows.insert_or_evict(params.row_key, cached);
            return;
        }
        let mut entry = SessionRowCache::new(params.version, params.ctx_hash, t);
        entry.rows.insert_or_evict(params.row_key, cached);
        cache.insert_or_evict(OwnedSessionKey(params.source_id, t.session.clone()), entry);
    });
}

#[inline(never)]
pub(super) fn footer_reply_model(
    t: &Transcript,
    ri: usize,
    narrow: bool,
) -> (Option<i64>, Option<&model::ModelRef>) {
    let started = t.messages[..ri]
        .iter()
        .rposition(|m| matches!(m, Message::User { .. } | Message::Note { .. }))
        .and_then(|i| match &t.messages[i] {
            Message::User { id, .. } => model::user_created(id),
            _ => None,
        });
    let model = if !narrow {
        t.messages[..=ri]
            .iter()
            .rev()
            .find_map(|m| match m {
                Message::Assistant(a) => a.model.as_deref(),
                _ => None,
            })
            .filter(|m| !m.id.is_empty() || !m.provider.is_empty())
    } else {
        None
    };
    (started, model)
}

#[inline(never)]
pub(super) fn footer_reply_agent(t: &Transcript, ri: usize, narrow: bool) -> Option<&str> {
    let from = t.prev_turn_boundary_before(ri).map_or(0, |i| i + 1);
    (!narrow).then(|| t.messages[from..=ri].iter().rev().find_map(|m| match m {
        Message::Assistant(a) => a.agent.as_deref().filter(|a| !a.is_empty()), _ => None,
    })).flatten()
}

pub(super) struct TurnTailHashInputs<'a> {
    pub(super) ctx: &'a TimelineRowCtx,
    pub(super) base: BaseStamp<'a>,
    pub(super) run: &'a str,
    pub(super) copy_id: &'a str,
    pub(super) tail_detail: &'a super::super::TurnTailDetail,
    pub(super) reply: Option<usize>,
    pub(super) anchor: usize,
    pub(super) is_active: bool,
    pub(super) copied: bool,
    pub(super) lane: super::super::tail::Lane,
    pub(super) fade_ver: Option<(
        bool,
        bool,
        bool,
        std::num::NonZeroU64,
        std::num::NonZeroU64,
        std::num::NonZeroU64,
    )>,
    pub(super) sources: Option<crate::sources_chip::Chip>,
    pub(super) favicons: Option<u64>,
    pub(super) meta: Option<u64>,
    pub(super) hint: u64,
    pub(super) footer_ver: u64,
    pub(super) turn_media_ver: Option<u64>,
    pub(super) working: &'a crate::working::Working,
    pub(super) knobs: &'a rune_knobs::Knobs,
}

#[inline(never)]
pub(super) fn hash_turn_tail_ver(t: &Transcript, inp: TurnTailHashInputs<'_>) -> u64 {
    let session = t.session.as_str();
    let interrupted = inp.lane.state == crate::run_state::TurnTailState::Interrupted;
    let (copy_y, footer) = super::super::tail::geometry(
        t,
        inp.reply,
        inp.sources.is_some(),
        interrupted,
        inp.tail_detail.tail,
    );
    let footer_info = (inp.footer_ver != 0)
        .then(|| {
            super::super::tail::turn_footer_info(
                t,
                inp.reply.unwrap_or(inp.anchor),
                inp.lane.state.status().is_none(),
            )
        })
        .flatten();
    let k = inp.knobs;
    let tail_geom = (
        [
            inp.tail_detail.tail.to_bits(),
            copy_y.to_bits(),
            footer.to_bits(),
            crate::knobs::actions_tail(k).duration.to_bits(),
        ],
        crate::knobs::working_knobs_stamp(k),
    );
    // An exiting hint keeps the previous label's footprint past its fade.
    let frozen = (!inp.lane.working && inp.lane.mask.is_some_and(|m| m[0] || inp.hint != 0))
        .then(|| inp.working.fades.activity.borrow());
    let working_ver = (
        inp.working.since(session).map(f64::to_bits),
        inp.working.label(),
        inp.is_active
            .then(|| inp.working.transition_gen_for(session)),
    );
    let ver = (
        inp.ctx.turn(inp.base),
        inp.run,
        inp.copy_id,
        (
            inp.tail_detail.prompt_lead,
            [
                inp.tail_detail.busy,
                inp.reply.is_some(),
                inp.is_active,
                inp.copied,
            ],
        ),
        (inp.lane, working_ver, inp.fade_ver, frozen.as_deref()),
        tail_geom,
        (inp.sources, inp.favicons, inp.meta),
        (inp.hint, inp.footer_ver, footer_info, inp.turn_media_ver),
    );
    hash_content_ver(TAG_TURN_TAIL, ver)
}

#[derive(Clone, Copy)]
pub(super) struct TailHashCall<'a> {
    pub(super) t: &'a Transcript,
    pub(super) ctx: &'a TimelineRowCtx,
    pub(super) base: BaseStamp<'a>,
    pub(super) row_key: &'a str,
    pub(super) reply: Option<usize>,
    pub(super) anchor: usize,
    pub(super) tail_detail: &'a super::super::TurnTailDetail,
}

pub(super) trait SigHashOps: 'static {
    fn can_open_session(&self) -> bool;
    fn session_ref(&self, id: &str) -> Option<crate::session_chips::SessionRef>;
    fn session_title(&self, id: &str) -> Option<String>;
    fn now_minute_ms(&self) -> i64;
    fn active_session_id(&self) -> Option<&str>;
    fn lane_state(&self, c: &TailHashCall<'_>, tk: &str) -> super::super::tail::Lane;
    fn working_state(&self) -> &crate::working::Working;
    fn live_tracks(&self, session: &str, f: &crate::working::Fades, on: bool, landing: bool) -> bool;
    fn extra_stamp(&self, session: &str, row_key: &str) -> u64;
    fn sources_of(&self, t: &Transcript, i: usize) -> Option<crate::sources_chip::Chip>;
    fn markdown_media_version(&self) -> u64;
    fn reply_meta_stamp(&self, t: &Transcript, i: usize) -> u64;
    fn is_copied_prefixed(&self, prefix: &str, suffix: &str) -> bool;
    fn message_footer_version(&self) -> u64;
    fn transcript_media(&self) -> bool;
    fn turn_media_stamp(&self, t: &Transcript, idx: usize, media_cfg: u64, detail: crate::detail::Detail) -> u64;
    fn knobs(&self) -> &rune_knobs::Knobs;
}

const _: Option<&dyn SigHashOps> = None;

#[inline(never)]
pub(super) fn user_mentions_hash(s: &dyn SigHashOps, id: &str, text: &ProseText) -> u64 {
    let mentions = opencode_kit::mention::user_mentions(id);
    let has_ses = text.len() <= crate::user_markdown::MAX_USER_MARKDOWN_BYTES && text.may_have_session_id();
    if mentions.is_empty() && !has_ses {
        return 0;
    }
    let mut h = DefaultHasher::new();
    mentions.len().hash(&mut h);
    for m in mentions.iter() {
        (m.range.start, m.range.end, m.kind).hash(&mut h);
    }
    if has_ses {
        s.can_open_session().hash(&mut h);
        text.with_str(|body| {
            let resolve = |sid: &str| {
                let info = s.session_ref(sid);
                let title = info
                    .as_ref()
                    .map(|i| i.title.as_str())
                    .filter(|t| !t.trim().is_empty())
                    .map(str::to_owned)
                    .or_else(|| s.session_title(sid));
                (info, title)
            };
            let mut has_md_ses = false;
            for (r, sid) in opencode_kit::mention::session_tokens(body) {
                let (_, title) = resolve(sid);
                (0u8, r.start, r.end, sid, title).hash(&mut h);
            }
            for (r, sid) in opencode_kit::mention::find_session_ids(body) {
                has_md_ses = true;
                let (info, title) = resolve(sid);
                (1u8, r.start, r.end, sid, title, info.as_ref().map(|i| (i.parent.as_deref(), i.busy, i.updated)))
                    .hash(&mut h);
            }
            for (r, sid) in opencode_kit::mention::plain_session_ids(body) {
                let (_, title) = resolve(sid);
                (2u8, r.start, r.end, sid, title).hash(&mut h);
            }
            if has_md_ses && crate::user_markdown::active_on_prose(text) {
                s.now_minute_ms().hash(&mut h);
            }
        });
    }
    h.finish().max(1)
}

#[inline(never)]
pub(super) fn turn_tail_ver_hash(s: &dyn SigHashOps, c: &TailHashCall<'_>) -> u64 {
    let TailHashCall { t, ctx, base, row_key, reply, anchor, tail_detail } = *c;
    let run = &tail_detail.run;
    let session = t.session.as_str();
    let copy_id = t.messages[reply.unwrap_or(anchor)].id();
    let is_active = s.active_session_id() == Some(session);
    let (mut tk_buf, mut tk_owned) = ([0u8; 160], String::new());
    let tk = super::super::row_build::stack_turn_key(&mut tk_buf, &mut tk_owned, session, run);
    let lane = s.lane_state(c, tk);
    let interrupted = lane.state == crate::run_state::TurnTailState::Interrupted;
    let shown = lane.copy;
    let footer_vis = lane.mask.is_some_and(|m| m[1] || m[2]);
    let w = s.working_state();
    let fade_ver = lane.mask.map(|[drawn, _, _]| {
        let f = &w.fades;
        let landing = row_key.strip_prefix("tail-").is_some_and(|turn| f.launched(turn));
        let status = s.live_tracks(session, f, lane.working || drawn, landing);
        let footer = s.live_tracks(session, f, lane.state.status().is_some(), landing);
        (landing, status, footer, f.working.id(), f.interrupted.id(), f.footer.id())
    });
    let hint = s.extra_stamp(session, row_key);
    let sources = (ctx.sources_enabled && !interrupted)
        .then(|| reply.and_then(|i| s.sources_of(t, i)))
        .flatten();
    let favicons = (sources.is_some() && ctx.sources_icons).then(|| s.markdown_media_version());
    let meta = reply
        .filter(|_| shown || interrupted || footer_vis)
        .map(|i| s.reply_meta_stamp(t, i));
    let copied = s.is_copied_prefixed("copy-", copy_id);
    let footer_ver = s.message_footer_version();
    let turn_media_ver = (shown && !interrupted && s.transcript_media())
        .then(|| s.turn_media_stamp(t, reply.unwrap_or(anchor), ctx.media_cfg, ctx.detail));
    hash_turn_tail_ver(
        t,
        TurnTailHashInputs {
            ctx, base, run, copy_id, tail_detail, reply, anchor, is_active, copied, lane, fade_ver,
            sources, favicons, meta, hint, footer_ver, turn_media_ver, working: w, knobs: s.knobs(),
        },
    )
}
