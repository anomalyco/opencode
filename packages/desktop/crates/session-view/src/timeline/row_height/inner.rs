//! Non-generic layout, resting-height shape, version-stamp, and estimate helpers
//! outlined from [`super`].

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{Message, Part, ProseText, ToolStatus, Transcript};

use super::super::group_hash;
use super::super::stamp_cache;
use super::super::{Projection, RowContent, RowSpec, TurnRowKind};
use super::{
    LayoutInfo, MIN_ESTIMATE_COL_W, finalize_estimate, math_version, record_math_read, summary,
};
use crate::TimelineHost;
use crate::detail::{Category, Detail};
use crate::diagram::Diagrams;
use crate::disclosure::{Disclosure, Disclosures};
use crate::images::MediaStore;
use crate::line_reveal::Hold;
use crate::media::index::ReplyIndex;
use crate::palette::Pal;
use crate::recall::Marks;
use crate::timeline::user_markdown::UserMarkdownScan;
use crate::turns::{Calls, Loc, Step};
use crate::working::Working;

/// Object-safe host boundary for non-generic row-height helpers in this module.
pub(super) trait Host {
    fn timeline_frame(&self) -> Option<&'static str>;
    fn is_primary_session(&self, session: &str) -> bool;
    fn transcript_source_id(&self) -> u64;
    fn timeline_detail(&self) -> Detail;
    fn wrap_code_blocks(&self) -> bool;
    fn code_blocks_version(&self) -> u64;
    fn timeline_tiles(&self) -> bool;
    fn content_width(&self) -> f32;
    fn media_store(&self) -> &MediaStore;
    fn fold_user_messages(&self) -> bool;
    fn assistive(&self) -> bool;
    fn session_directory(&self, session: &str) -> Option<&str>;
    fn expanded(&self) -> &Disclosures;
    fn working_state(&self) -> &Working;
    fn line_hold(&self) -> &Hold;
    fn code_wrap_session_stamp(&self, session: &str) -> u64;
    fn transcript_media(&self) -> bool;
    fn reply_media_version(&self, session: &str) -> u64;
    fn user_glow_at(&self, id: &str) -> Option<f64>;
    fn viewport_for_prose(&self, session: &str, text: &ProseText, scan: UserMarkdownScan) -> f32;
    fn diagrams(&self) -> &Diagrams;
    fn code_wrap_row_info(&self, row_key: &str) -> (u64, bool);
    fn user_status_version(&self, id: &str) -> u64;
    fn full_codemode(&self, session: &str) -> bool;
    fn flatten_code_mode(&self) -> bool;
    fn has_open_fallback(&self, session: &str, steps: &[Step<'_>]) -> bool;
    fn reply_index(&self, session: &str) -> Option<&ReplyIndex>;
    fn mcp_apps_enabled(&self, session: &str) -> bool;
    fn app_height(&self, session: &str, steps: &[Step<'_>]) -> f32;
    fn estimate_files_row_lower_bound(&self, session: &str, steps: &[Step<'_>]) -> Option<f32>;
}

impl<S: TimelineHost> Host for S {
    fn timeline_frame(&self) -> Option<&'static str> {
        <S as TimelineHost>::timeline_frame(self)
    }
    fn is_primary_session(&self, session: &str) -> bool {
        crate::genui::is_primary_session(self, Some(session))
    }
    fn transcript_source_id(&self) -> u64 {
        <S as TimelineHost>::transcript_source_id(self)
    }
    fn timeline_detail(&self) -> Detail {
        <S as TimelineHost>::timeline_detail(self)
    }
    fn wrap_code_blocks(&self) -> bool {
        <S as TimelineHost>::wrap_code_blocks(self)
    }
    fn code_blocks_version(&self) -> u64 {
        <S as TimelineHost>::code_blocks_version(self)
    }
    fn timeline_tiles(&self) -> bool {
        <S as TimelineHost>::timeline_tiles(self)
    }
    fn content_width(&self) -> f32 {
        <S as TimelineHost>::content_width(self)
    }
    fn media_store(&self) -> &MediaStore {
        <S as TimelineHost>::media_store(self)
    }
    fn fold_user_messages(&self) -> bool {
        <S as TimelineHost>::fold_user_messages(self)
    }
    fn assistive(&self) -> bool {
        <S as TimelineHost>::assistive(self)
    }
    fn session_directory(&self, session: &str) -> Option<&str> {
        <S as TimelineHost>::session_directory(self, session)
    }
    fn expanded(&self) -> &Disclosures {
        <S as TimelineHost>::expanded(self)
    }
    fn working_state(&self) -> &Working {
        <S as TimelineHost>::working_state(self)
    }
    fn line_hold(&self) -> &Hold {
        <S as TimelineHost>::line_hold(self)
    }
    fn code_wrap_session_stamp(&self, session: &str) -> u64 {
        <S as TimelineHost>::code_wrap_session_stamp(self, session)
    }
    fn transcript_media(&self) -> bool {
        <S as TimelineHost>::transcript_media(self)
    }
    fn reply_media_version(&self, session: &str) -> u64 {
        <S as TimelineHost>::reply_media_version(self, session)
    }
    fn user_glow_at(&self, id: &str) -> Option<f64> {
        <S as TimelineHost>::user_glow_at(self, id)
    }
    fn viewport_for_prose(&self, session: &str, text: &ProseText, scan: UserMarkdownScan) -> f32 {
        crate::fold::viewport_for_prose(self, session, text, scan)
    }
    fn diagrams(&self) -> &Diagrams {
        <S as TimelineHost>::diagrams(self)
    }
    fn code_wrap_row_info(&self, row_key: &str) -> (u64, bool) {
        <S as TimelineHost>::code_wrap_row_info(self, row_key)
    }
    fn user_status_version(&self, id: &str) -> u64 {
        <S as TimelineHost>::user_status_version(self, id)
    }
    fn full_codemode(&self, session: &str) -> bool {
        <S as TimelineHost>::full_codemode(self, session)
    }
    fn flatten_code_mode(&self) -> bool {
        <S as TimelineHost>::flatten_code_mode(self)
    }
    fn has_open_fallback(&self, session: &str, steps: &[Step<'_>]) -> bool {
        crate::tools::script::has_open_fallback(self, session, steps)
    }
    fn reply_index(&self, session: &str) -> Option<&ReplyIndex> {
        <S as TimelineHost>::reply_index(self, session)
    }
    fn mcp_apps_enabled(&self, session: &str) -> bool {
        <S as TimelineHost>::mcp_apps_enabled(self, session)
    }
    fn app_height(&self, session: &str, steps: &[Step<'_>]) -> f32 {
        crate::turns::heights::app_height(self, session, steps)
    }
    fn estimate_files_row_lower_bound(&self, session: &str, steps: &[Step<'_>]) -> Option<f32> {
        crate::tools::script::estimate_files_row_lower_bound(self, session, steps)
    }
}

#[inline]
fn is_shutting(expanded: &Disclosures, key: &str) -> bool {
    matches!(expanded.get(key), Some(Disclosure::Shutting { .. }))
}

/// Clamp to the reading column; narrower panes floor to 4 pt buckets, invalid widths to zero.
fn col_bucket(r: [f32; 4]) -> u32 {
    let (max_w, sides) = (crate::style::content_w(), crate::style::sides());
    if !r[2].is_finite() || !max_w.is_finite() || !sides.is_finite() || max_w <= 0.0 {
        return 0;
    }
    let raw = r[2] - sides;
    if raw <= 0.0 {
        return 0;
    }
    if opencode_ui::readability::table_width() != opencode_ui::readability::TableWidth::Column {
        return if raw >= max_w && (raw / 4.0).floor() * 4.0 <= max_w {
            u32::MAX
        } else {
            (raw / 4.0).floor() as u32
        };
    }
    let w = raw.min(max_w);
    if w >= max_w {
        u32::MAX
    } else {
        (w / 4.0).floor() as u32
    }
}

/// 4 pt bucketed column width for wrap-sensitive `Calls::Files` height-shape checks.
#[inline(never)]
pub(super) fn files_col_bucket(s: &dyn Host, session: &str) -> Option<u32> {
    if !s.is_primary_session(session) {
        return opencode_ui::virtual_key::with_prefixed_key("scroll-", session, |key| {
            rune::memo::layout_with(key, col_bucket)
        });
    }
    rune::memo::layout_with(super::ESTIMATE_WIDTH_KEY, col_bucket)
        .or_else(|| rune::memo::layout_with("timeline", col_bucket))
        .or_else(|| {
            s.timeline_frame()
                .and_then(|f| rune::memo::layout_with(f, col_bucket))
        })
}

/// Upper bucket edge keeps settled wrap estimates conservative; skip sub-160 pt columns.
fn col_width_from_bucket(bucket: Option<u32>, max_w: f32) -> Option<f32> {
    if !max_w.is_finite() || max_w < MIN_ESTIMATE_COL_W {
        return None;
    }
    let w = match bucket {
        // Unmeasured first cold paint: every row is capped at `max_w` (`wrap.rs`).
        None | Some(u32::MAX) => max_w,
        Some(0) => return None,
        // Add a full 4 pt bucket so reconstructed width is always `>= actual_w`.
        Some(b) => ((b as f32) * 4.0 + 4.0).min(max_w),
    };
    (w.is_finite() && w >= MIN_ESTIMATE_COL_W).then_some(w)
}

#[inline(never)]
pub(super) fn layout(s: &dyn Host, p: &Pal, scroll_key: &str, primary: bool) -> LayoutInfo {
    let (max_w, sides) = (crate::style::content_w(), crate::style::sides());
    // Both horizontal dividers publish the same fixed estimate width during a drag.
    // Keep the live rect available for release/cancel without tracking its changes.
    let held = primary.then(|| rune::memo::layout_with(super::ESTIMATE_WIDTH_KEY, col_bucket)).flatten();
    if held.is_some() {
        let _ = super::keep_layout_rect("timeline");
    }
    let bucket = if primary {
        held.or_else(|| rune::memo::layout_with("timeline", col_bucket))
            .or_else(|| rune::memo::layout_with(s.timeline_frame().unwrap_or(scroll_key), col_bucket))
    } else {
        rune::memo::layout_with(scroll_key, col_bucket)
    };
    let mut h = DefaultHasher::new();
    (
        s.transcript_source_id(),
        crate::scroller::device_scale().to_bits(),
        p.generation,
        p.readable,
        opencode_ui::readability::stamp(),
        opencode_i18n::locale().id(),
        s.timeline_detail(),
        [s.wrap_code_blocks(), s.timeline_tiles()],
    )
        .hash(&mut h);
    let widthless = h.finish();
    (
        [
            s.content_width().to_bits(),
            max_w.to_bits(),
            sides.to_bits(),
        ],
        held.is_some(),
        bucket,
    )
        .hash(&mut h);
    LayoutInfo {
        hash: h.finish(),
        widthless,
        col_w: col_width_from_bucket(bucket, max_w),
    }
}

#[inline(never)]
pub(super) fn heights_version(
    s: &dyn Host,
    session: &str,
    specs: &Projection,
    marks: &Marks,
    layout: u64,
) -> u64 {
    let _paused = rune::tracked::Paused::new();
    let media = s.media_store();
    let stable_len = specs.stable_rows.min(specs.len());
    let has_stable = specs.stable_rows > 0;
    let mut h = DefaultHasher::new();
    (
        (s.transcript_source_id(), session, specs.heights_generation),
        (
            layout,
            marks.resting_stamp(),
            [
                crate::style::narrow(),
                s.fold_user_messages(),
                s.assistive(),
            ],
        ),
        (
            opencode_kit::model::prompt_extras_generation(),
            crate::diagram::shown_id(),
            rune_kit::mermaid::web_ready_generation(),
        ),
        (
            media.markdown.version(),
            media.videos.version(),
            math_version(),
            rune::text::font_epoch(),
            s.session_directory(session),
        ),
        (
            s.expanded().session_stamp(session),
            stable_len,
            if has_stable { s.working_state().settling_row_keys_stamp(session) } else { 0 },
            if has_stable { s.line_hold().paced_keys_stamp(session) } else { 0 },
            s.code_wrap_session_stamp(session),
        ),
        s.transcript_media().then(|| s.reply_media_version(session)),
    )
        .hash(&mut h);
    h.finish()
}

/// Zero-alloc order-independent stamp of `quote-open:{id}:*` disclosures; `None` while any
/// matching quote card is still springing shut.
fn quote_open_stamp(expanded: &Disclosures, id: &str) -> Option<u64> {
    if expanded.none_touched() {
        return Some(0);
    }
    let mut sum = 0u64;
    for (k, _) in expanded.touched() {
        let matched = k
            .strip_prefix("quote-open:")
            .and_then(|rest| rest.strip_prefix(id))
            .is_some_and(|rest| rest.starts_with(':'));
        if !matched {
            continue;
        }
        let Some(state) = expanded.get(k) else {
            continue;
        };
        if matches!(state, Disclosure::Shutting { .. }) {
            return None;
        }
        let mut h = DefaultHasher::new();
        (k, std::mem::discriminant(&state)).hash(&mut h);
        sum = sum.wrapping_add(h.finish());
    }
    Some(sum)
}

#[inline(never)]
pub(super) fn shape(
    s: &dyn Host,
    t: &Transcript,
    r: &RowSpec,
    layout: LayoutInfo,
    prefix: bool,
) -> Option<u64> {
    if let RowContent::User {
        message,
        above,
        below,
        top,
    } = &r.content
    {
        let Message::User { id, text, .. } = t.messages.get(*message)? else {
            return None;
        };
        if s.user_glow_at(id).is_some()
            || !opencode_kit::model::user_comments(id).is_empty()
            || !opencode_kit::mention::user_mentions(id).is_empty()
            || (text.len() <= crate::user_markdown::MAX_USER_MARKDOWN_BYTES && text.may_have_session_id())
        {
            return None;
        }
        let expanded = s.expanded();
        let prompt_state = expanded.get_prefixed(crate::fold::KEY_PREFIX, id);
        if matches!(prompt_state, Some(Disclosure::Shutting { .. })) {
            return None;
        }
        let open = prompt_state == Some(Disclosure::Open);
        let fold_user = s.fold_user_messages();
        let user_md = crate::user_markdown::enabled();
        let quotes = quote_open_stamp(expanded, id)?;
        let (viewport, md_shape) = if fold_user || user_md {
            let scan = crate::user_markdown::scan_prose(text);
            let viewport = if fold_user && crate::fold::needs_viewport_scan(scan, text.len()) {
                s.viewport_for_prose(&t.session, text, scan)
            } else {
                crate::fold::default_viewport()
            };
            let md_shape = (user_md && scan.has_markdown()).then(|| {
                let math_v = if scan.has_math() {
                    record_math_read();
                    rune_kit::math::version(&r.key)
                } else {
                    0
                };
                let hidden = (scan.has_mermaid() && s.diagrams().is_open())
                    .then(|| text.with_str(|b| s.diagrams().hidden_in(b)))
                    .flatten();
                (
                    s.code_wrap_row_info(&r.key).0,
                    scan.has_code_block().then(|| s.code_blocks_version()),
                    hidden,
                    scan.has_mermaid()
                        .then(rune_kit::mermaid::web_ready_generation),
                    s.media_store().markdown.version(),
                    math_v,
                )
            });
            (viewport, md_shape)
        } else {
            (crate::fold::default_viewport(), None)
        };
        let mut h = DefaultHasher::new();
        (
            layout.hash,
            &t.session,
            &r.key,
            id.as_str(),
            text,
            [*above, *below, fold_user, open, s.assistive()],
            [top.to_bits(), viewport.to_bits()],
            quotes,
            s.user_status_version(id),
            md_shape,
        )
            .hash(&mut h);
        return Some(h.finish());
    }
    if let RowContent::Turn {
        start, pt, detail, ..
    } = &r.content
    {
        if r.streaming || detail.live {
            return None;
        }
        let TurnRowKind::Calls {
            kind: Calls::Files,
            after_changes,
            script_loc,
            group,
        } = &detail.kind
        else {
            return None;
        };
        let (script_diffs, flatten_cm) = (s.full_codemode(&t.session), s.flatten_code_mode());
        let eff_script = script_loc.filter(|_| script_diffs && !flatten_cm);
        let last_entry = group.last()?.entry;
        let hi_entry = eff_script.map_or(last_entry, |sl| sl.entry.max(last_entry));
        let slice = t
            .messages
            .get(*start..(*start + hi_entry as usize + 1).min(t.messages.len()))?;
        let steps = group_hash::steps_from_locs(group, slice, script_diffs)?;
        let expanded = s.expanded();
        if steps.iter().any(|st| {
            st.tool_ref()
                .is_some_and(|tp| *tp.status != ToolStatus::Completed)
        }) || s.has_open_fallback(&t.session, &steps)
            || group_hash::steps_has_shutting_disclosure(expanded, &t.session, &steps)
        {
            return None;
        }
        let mut h = DefaultHasher::new();
        let mut script_step = None;
        if let Some(sl) = eff_script {
            let st = sl.step(slice, script_diffs)?;
            let tp = st.tool_ref()?;
            if *tp.status != ToolStatus::Completed
                || expanded.any_shutting_parts("tool:", tp.id, "")
            {
                return None;
            }
            (
                tp.id,
                tp.summary().metadata_hash,
                tp.summary().input.input_hash,
                expanded.stamp_parts("tool:", tp.id, ""),
            )
                .hash(&mut h);
            script_step = Some(st);
        }
        let disc = group_hash::steps_disclosure_stamp(expanded, &t.session, &steps);
        let session_dir = s.session_directory(&t.session);
        let wraps = stamp_cache::files_steps_wrap(
            &steps,
            script_step.as_ref(),
            expanded,
            s.timeline_detail().expanded(Category::Edit),
            session_dir,
        );
        let (layout_h, col_w) = if wraps {
            (layout.hash, files_col_bucket(s, &t.session))
        } else {
            (layout.widthless, None)
        };
        (
            (
                layout_h,
                col_w,
                rune::text::font_epoch(),
                &t.session,
                &r.key,
                slice.first().map(|m| if m.id().is_empty() { Err(*start) } else { Ok(m.id()) }),
                pt.to_bits(),
            ),
            (
                *after_changes,
                eff_script,
                group.as_ref(),
                script_diffs,
                flatten_cm,
                session_dir,
                disc,
            ),
        )
            .hash(&mut h);
        for st in &steps {
            if let Some(tp) = st.tool_ref() {
                (tp.summary().metadata_hash, tp.summary().input.input_hash).hash(&mut h);
            } else if let Step::Change { file, payload, .. } = st {
                (
                    payload.summary().metadata_hash,
                    payload.summary().input.input_hash,
                    &*file.file,
                    file.raw_index,
                    file.is_card(),
                )
                    .hash(&mut h);
            }
        }
        return Some(h.finish());
    }
    let RowContent::TurnText {
        message,
        part,
        live: false,
        pt,
        ..
    } = &r.content
    else {
        return None;
    };
    if r.streaming || is_shutting(s.expanded(), &r.key) {
        return None;
    }
    let Message::Assistant(a) = t.messages.get(*message)? else {
        return None;
    };
    {
        let _paused = prefix.then(rune::tracked::Paused::new);
        if !s.line_hold().is_empty() && s.line_hold().paced(&t.session, &a.id, *part).is_some() {
            return None;
        }
        if s.working_state().is_settling_row_key(&t.session, &r.key) {
            return None;
        }
    }
    let Part::Text { text: body } = a.parts.get(*part)? else {
        return None;
    };
    // Read precomputed `SettledProse` flags and seeded XXH3 hash directly (invariant across
    // `Live -> Settled`, matching `RowContent::User`) so recalled height checks skip decompression
    // and never touch or evict `TEXT_SCANS`.
    let mut h = DefaultHasher::new();
    let hidden_diagram = (body.may_have_fence() && s.diagrams().is_open())
        .then(|| body.with_str(|b| s.diagrams().hidden_in(b)))
        .flatten();
    let mermaid_gen = body
        .may_have_mermaid()
        .then(rune_kit::mermaid::web_ready_generation);
    (
        layout.hash,
        &t.session,
        &r.key,
        &a.id,
        part,
        body.content_hash(),
        body.len(),
        pt.to_bits(),
        (hidden_diagram, mermaid_gen, body.may_have_fence().then(|| s.code_blocks_version())),
        s.expanded().stamp(&r.key),
    )
        .hash(&mut h);
    // Same row-local keys as the Markdown element memo, without sorting/copying strings.
    s.code_wrap_row_info(&r.key).0.hash(&mut h);
    // Async media/math can resize text without a transcript edit.
    let math_ver = if body.may_have_math() {
        record_math_read();
        rune_kit::math::version(&r.key)
    } else {
        0
    };
    (
        s.media_store().markdown.version(),
        s.media_store().videos.version(),
        math_ver,
    )
        .hash(&mut h);
    // A clip's tile shows once its file is known to be there, which makes its row taller.
    (s.transcript_media()
        && (body.may_have_inline_media()
            || s.reply_index(&t.session).is_some_and(|i| i.contains(&a.id))))
    .then(|| s.reply_media_version(&t.session))
    .hash(&mut h);
    Some(h.finish())
}

#[inline(never)]
pub(super) fn estimates_version(
    s: &dyn Host,
    session: &str,
    specs: &Projection,
    layout: u64,
    settling: Option<&str>,
) -> u64 {
    let _paused = rune::tracked::Paused::new();
    let mut h = DefaultHasher::new();
    (
        s.transcript_source_id(),
        session,
        specs.heights_generation,
        layout,
        s.session_directory(session),
        s.expanded().file_diff_stamp(),
        crate::style::narrow(),
        s.fold_user_messages(),
        s.wrap_code_blocks(),
        settling,
    )
        .hash(&mut h);
    h.finish()
}

#[inline(never)]
pub(super) fn estimate(
    s: &dyn Host,
    t: &Transcript,
    r: &RowSpec,
    col_w: f32,
    fold_user: bool,
    wrap_code: bool,
    settling_row: Option<&str>,
) -> Option<f32> {
    if !col_w.is_finite() || col_w < MIN_ESTIMATE_COL_W {
        return None;
    }
    match &r.content {
        RowContent::User { message, .. } => match t.messages.get(*message)? {
            Message::User { id, text, .. } => {
                summary::cached_user_estimate(id, text, col_w, fold_user)
            }
            _ => None,
        },
        RowContent::TurnText {
            message,
            part,
            live: false,
            ..
        } => {
            if r.streaming || settling_row == Some(r.key.as_str()) {
                return None;
            }
            let Message::Assistant(a) = t.messages.get(*message)? else {
                return None;
            };
            let Part::Text { text: body } = a.parts.get(*part)? else {
                return None;
            };
            if body.is_empty() || is_shutting(s.expanded(), &r.key) {
                return None;
            }
            let hold = s.line_hold();
            if !hold.is_empty() && hold.paced(&t.session, &a.id, *part).is_some() {
                return None;
            }
            let effective_wrap = wrap_code && !s.code_wrap_row_info(&r.key).1;
            let col_w_tenths = (col_w * 10.0).ceil() as usize;
            (col_w_tenths > 0)
                .then(|| {
                    summary::cached_markdown_estimate(
                        a.part_gen(*part),
                        body,
                        col_w_tenths,
                        effective_wrap,
                    )
                })
                .flatten()
        }
        RowContent::Turn { start, detail, .. } if !r.streaming && !detail.live => {
            if detail.has_mcp_app && s.mcp_apps_enabled(&t.session) {
                let locs: &[Loc] = match &detail.kind {
                    TurnRowKind::Calls { group, .. } => group,
                    TurnRowKind::Group { group, .. } => group,
                    _ => return None,
                };
                let steps = group_hash::steps_from_locs(
                    locs,
                    t.messages.get(*start..)?,
                    s.full_codemode(&t.session),
                )?;
                let height = s.app_height(&t.session, &steps);
                return (height > 0.0)
                    .then_some(height + 28.0)
                    .and_then(finalize_estimate);
            }
            let TurnRowKind::Calls {
                kind: Calls::Files,
                group,
                ..
            } = &detail.kind
            else {
                return None;
            };
            let last = group.last()?;
            let slice = t
                .messages
                .get(*start..(*start + last.entry as usize + 1).min(t.messages.len()))?;
            let steps = group_hash::steps_from_locs(group, slice, s.full_codemode(&t.session))?;
            s.estimate_files_row_lower_bound(&t.session, &steps)
                .and_then(finalize_estimate)
        }
        _ => None,
    }
}
