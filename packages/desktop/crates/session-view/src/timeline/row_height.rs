//! Resting-height seeds are opt-in per row. Prose dominates remount cost; folding tool,
//! prompt, footer and Working rows deliberately use Rune's estimate until laid out.
//! Never key a historical row on the transcript revision or another tab's disclosures.
use std::hash::{DefaultHasher, Hash, Hasher};
use opencode_kit::model::{Message, Part, Transcript};
use crate::{TimelineHost, palette::Pal};
use super::{RowContent, RowSpec};

pub(super) fn layout<S: TimelineHost>(s: &S, p: &Pal, id: &str) -> u64 {
    let max_w = crate::style::content_w();
    // Track the host frame even while this tab's scroll is mounted. A lazy fallback drops
    // that layout dependency until remount and causes extra region/layout passes on switches.
    // Keep the actual viewport width in the seed key so narrower panes still invalidate it.
    let frame_w = s.timeline_frame().and_then(|k| rune::memo::layout_with(k, |r| r[2]));
    let viewport_w = rune::memo::layout_with(&format!("scroll-{id}"), |r| r[2]).or(frame_w);
    let col_w = viewport_w.map(|w| (w - crate::style::sides()).clamp(0.0, max_w));
    let mut h = DefaultHasher::new();
    (
        s.transcript_source_id(),
        s.content_width().to_bits(),
        max_w.to_bits(),
        col_w.map(f32::to_bits),
        crate::scroller::device_scale().to_bits(),
        p.generation,
        p.readable,
        opencode_ui::readability::stamp(),
        opencode_i18n::locale().id(),
        s.timeline_detail(),
        s.wrap_code_blocks(),
    )
        .hash(&mut h);
    for (key, value) in &s.knobs().values { (key, value.to_bits()).hash(&mut h); }
    h.finish()
}

pub(super) fn shape<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: u64) -> Option<u64> {
    let RowContent::TurnText { message, part, live: false, pt } = &r.content else { return None };
    if r.streaming || crate::disclosure::is_shutting(s, &r.key) { return None; }
    let Message::Assistant(a) = t.messages.get(*message)? else { return None };
    if s.line_hold().paced(&t.session, &a.id, *part).is_some() { return None; }
    // The current turn may still be landing after the final token. Older turns keep
    // their seeds while it does so.
    if let Some(prompt) = t.messages[..*message].iter().rev().find(|m| matches!(m, Message::User { .. }))
        && s.working_state().is_settling(&t.session, prompt.id()) { return None; }
    let Part::Text { text: body } = a.parts.get(*part)? else { return None };
    let mut h = DefaultHasher::new();
    (layout, &t.session, &r.key, &a.id, part, body, pt.to_bits(), r.room_under(s).to_bits(),
        s.diagrams().hidden_in(body), s.expanded().stamp(&r.key)).hash(&mut h);
    // Same row-local keys as the Markdown element memo, without sorting/copying strings.
    let overrides = s.code_wrap_overrides().map_or(0u64, |overrides| {
        overrides.iter().filter(|(key, _)| key.strip_prefix(r.key.as_str()).is_some_and(|rest|
            rest.starts_with(':') || rest.starts_with("-md-") || rest.starts_with("-v-")))
            .fold(0u64, |sum, pair| {
                let mut one = DefaultHasher::new();
                pair.hash(&mut one);
                sum.wrapping_add(one.finish())
            })
    });
    overrides.hash(&mut h);
    // Async media/math can resize text without a transcript edit.
    (s.media_store().markdown.version(), s.media_store().videos.version(),
        rune_kit::math::version(&r.key)).hash(&mut h);
    Some(h.finish())
}
