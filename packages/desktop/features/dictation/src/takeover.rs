//! Empty-draft dictation stage (`Settings › Experimental › Dictation feedback › Full composer`).
//!
//! Mounted via `ComposerHost::composer_editor_face` only when the draft has no text (and no IME
//! preedit or shell mode). Replaces only the upper prompt input / placeholder area so the composer
//! card's exact frame and resting height, any attachment/quote chips, and the entire bottom
//! toolbar (`+`, agent, model, effort, and `Send`) remain visible and usable.
//!
//! - Before live words arrive (or on levels-only models): shows Hex's wide, centered 240 Hz
//!   braided `DotScope` (`Coalesce` bloom-in, `Flow` while finishing) with zero placeholder or
//!   caret, while the toolbar shows a quiet `×` Cancel (when space allows), `Stop`, and `Send`.
//! - Once streamed `partials` arrive: renders the live transcript (`stable` in `p.text`,
//!   `tentative` in `p.muted`) at the exact same font and `16/12/16/8` inset as `prompt` (so the
//!   finished text lands in place with zero jump), and hands the `DotScope` to the inline toolbar
//!   control beside `Stop` + `Send` (auto-collapsing to `Compact` on narrow widths).

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::{bubble_font, composer_fill};
use rune::{Cx, Direction, El, Span, Spring, SpringPair, TextStyle, Transition, Tx, col, el, icon, text};
use rune_theme_opencode::icons as ic;

use crate::dot_scope::ScopeKind;
use crate::machine::Phase;
use crate::meter::MeterColors;
use crate::view::HEARD_KEY;
use crate::{Dictation, DictationHost, DictationTarget, cancel};

const TRANSCRIPT_MAX_H: f32 = 180.0;
const NARROW_COMPOSER_W: f32 = 500.0;
/// Width of the quiet `×` Cancel button plus its `4 pt` gap before `Stop` / inline `Dot scope`.
pub const CANCEL_CLUSTER_W: f32 = 32.0;

/// Whether `d` is in an active prompt-owned recording or finishing phase eligible for takeover.
pub fn can_takeover(d: &Dictation) -> bool {
    let rec = match &d.phase {
        Phase::Starting { rec, .. } | Phase::Listening { rec, .. } | Phase::Finishing { rec, .. } => rec,
        Phase::Idle | Phase::Ready { .. } | Phase::Failed { .. } => return false,
    };
    matches!(*rec.target, DictationTarget::Prompt { shell: false, .. })
}

/// Whether the active recording has non-empty streamed partial words to display.
pub(crate) fn has_heard_words(d: &Dictation) -> bool {
    match &d.phase {
        Phase::Listening { heard: Some(w), .. } | Phase::Finishing { heard: Some(w), .. } => {
            !w.stable.is_empty() || !w.tentative.is_empty()
        }
        _ => false,
    }
}

/// Whether the wide `DotScope` currently occupies the upper editor area (so the bottom toolbar
/// shows a plain `28×28` `Stop` button instead of a second `DotScope`).
pub(crate) fn shows_upper_scope(host: &dyn DictationHost) -> bool {
    host.dictation_takeover() && !has_heard_words(host.dictation())
}

/// Replaces the empty composer's upper input area while keeping attachments and the bottom toolbar
/// (including `+`, agent, model, effort, and `Send`) intact.
pub fn takeover<H: DictationHost + 'static>(host: &H, p: &Pal) -> Option<El> {
    let d = host.dictation();
    let (rec, heard, slow_start) = match &d.phase {
        Phase::Starting { rec, slow, .. } => (rec, None, *slow),
        Phase::Listening { rec, heard, .. } | Phase::Finishing { rec, heard, .. } => (rec, heard.as_ref(), false),
        Phase::Idle | Phase::Ready { .. } | Phase::Failed { .. } => return None,
    };

    let font = bubble_font(p.dark);
    // Matches `session_view::composer::view::editor_min_h` (`line_px + 16 top + 8 bottom`).
    let min_editor_h = font.line_px() + 24.0;
    let fade = if host.reduced_motion() {
        Transition::none()
    } else {
        Transition::opacity().springs(SpringPair::new(Spring::new(0.14, 0.0), Spring::new(0.14, 0.0)))
    };

    if let Some(w) = heard.filter(|w| !w.stable.is_empty() || !w.tentative.is_empty()) {
        let mut full = String::with_capacity(w.stable.len() + w.tentative.len());
        full.push_str(&w.stable);
        full.push_str(&w.tentative);
        let surface = composer_fill(p);
        let mut label = text(full)
            .key(HEARD_KEY)
            .instant_changes()
            .font(font)
            .color(p.text)
            .wrap_anywhere()
            .w_full()
            .dir(Direction::Auto)
            .dir_by_paragraph()
            .launch_fill(if surface.a >= 1.0 { surface } else { opencode_ui::palette::flat(surface, p.bg_base) })
            .drawn_rect_into(&rec.preview);
        if !w.tentative.is_empty() {
            let start = w.stable.len();
            let end = start + w.tentative.len();
            label = label.spans(vec![Span::new(start, end).color(p.muted)]);
        }
        return Some(
            col()
                .key("dictation-takeover-words")
                .w_full()
                .min_h(min_editor_h)
                .max_h(TRANSCRIPT_MAX_H)
                .pl(16.0)
                .pr(12.0)
                .pt(16.0)
                .pb(8.0)
                .justify_end()
                .clip_soft(0.0)
                .child(label),
        );
    }

    let narrow = rune::memo::layout_with("composer", |r| r[2] < NARROW_COMPOSER_W).unwrap_or(false);
    let kind = if narrow { ScopeKind::TakeoverNarrow } else { ScopeKind::TakeoverWide };
    let (sw, sh) = kind.size();
    d.meter.set_scope_kind(kind);

    let colors = MeterColors::from_pal(p);
    let region = &d.meter.region;
    let scope_host = el()
        .key("mic-meter-host")
        .transition(Transition::none())
        .motion(Spring::NONE)
        .size(sw, sh)
        .retained(region, move |s: &H, _: &mut Cx<H>| s.dictation().meter.render_scope(kind, colors));

    // `12 pt` top pad places the `26 pt` scope optically centered between the card's top border
    // and the top of the `28 pt` toolbar buttons (which sit `8 pt` inside the `44 pt` toolbar).
    let preparing = slow_start.then(|| {
        const CAPTION: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0);
        text(opencode_i18n::t!("rune.dictation.preparing"))
            .key("dictation-takeover-preparing")
            .role("status")
            .font(CAPTION)
            .color(p.muted.alpha(0.75))
    });

    Some(
        col()
            .key("dictation-takeover-stage")
            .inert()
            .w_full()
            .h(min_editor_h)
            .pt(if slow_start { 4.0 } else { 12.0 })
            .items_center()
            .transition(fade)
            .child(scope_host)
            .children(preparing),
    )
}

/// Quiet `28×28` ghost `×` button placed immediately before `Stop` / inline `Dot scope` during
/// empty-draft takeover when the toolbar has room.
pub(crate) fn cancel_button<H: DictationHost + 'static>(p: &Pal) -> El {
    el().key("dictation-cancel")
        .role("button")
        .label_static(opencode_i18n::t!("common.cancel"))
        .help(opencode_i18n::t!("common.cancel"))
        .help_keys(vec![opencode_i18n::t!("common.key.esc").to_owned()])
        .help_above()
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .preserve_focus_on_press(true)
        .tab_index(-1)
        .focus_inset(p)
        .on_press(|s: &mut H, tx: &mut Tx| {
            tx.follow_edge();
            cancel(s);
            let now = tx.clock();
            crate::meter::poll(s, now, tx);
            s.focus_dictation_prompt(tx);
        })
        .child(icon(&ic::CLOSE, 18.0).color(p.icon_muted))
}