//! Rendering for the toast notification stack (`Toast.Region` / `.toast-v2`), composer/dock
//! clearance placement, card chrome, and action buttons.

use std::borrow::Cow;

use crate::focus::FocusExt as _;
use crate::palette::{Elevate as _, Pal};
use crate::virtual_key::format_index_key;
use rune::{
    Anim, Color, Edge, El, Icon, Shadow, Spring, SpringPair, TextStyle, Transition, Tx, col, el,
    icon, row, spacer, text,
};
use super::state::{dismiss_id, sync_wake};
use super::{
    CONTENT_FADE, ComposerClearance, Entry, FADE, MOVE, STACK, ToastAction, ToastButton, ToastHost,
};

const TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
const DESC: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
const PROGRESS_DESC: TextStyle = DESC.features("\"tnum\"");

// `packages/ui/src/feedback/toast/toast.css` keeps removal and stack movement animated.
// Enter and leave from the lower edge; Rune reduces travel to a fade under Reduce Motion.
fn presence_transition() -> Transition {
    if crate::style::settled_software() {
        return Transition::none();
    }
    Transition::move_edge(Edge::Bottom)
        .combined(Transition::opacity())
        .springs(SpringPair {
            enter: Spring::new(0.3, 0.0),
            exit: Spring::new(0.25, 0.0),
        })
}

/// Sonner's close glyph, which `toast.css` draws at 16 px: two strokes 6 to 18 across 24, 1.5
/// wide with round caps.
static CLOSE: Icon = Icon {
    name: "toast-close",
    view: 24.0,
    body: r#"<path d="M18 6L6 18M6 6L18 18" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

#[inline(never)]
fn stack_shell(w: f32) -> El {
    // Focusable outside the Tab order, so the hotkey can focus it and Escape there reaches it;
    // a press on a toast focuses it as one on a toast's `li` does.
    el().key(STACK)
        // When the last toast leaves, its parent carries the exit instead of the card.
        .transition(presence_transition())
        .role("region")
        .label_static("Notifications alt+T")
        .w(w)
        .focusable(true)
        .tab_index(-1)
}

const STATUS_TOAST_PREFIX: &[u8] = b"status-toast-";
const INLINE_TOAST_HEIGHTS: usize = 16;

/// Formats `"status-toast-{id}"` or `"upload-toast"` into `buf` without heap allocation.
/// `"status-toast-"` (13 bytes) plus at most 20 decimal digits for `u64` is 33 bytes (`<= 36`),
/// preserving the full 64-bit id without narrowing to `usize` (32-bit on `wasm32`).
fn format_toast_key(id: u64, is_status: bool, buf: &mut [u8; 36]) -> &str {
    if !is_status {
        return "upload-toast";
    }
    let mut n = id;
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let start = pos - STATUS_TOAST_PREFIX.len();
    buf[start..pos].copy_from_slice(STATUS_TOAST_PREFIX);
    std::str::from_utf8(&buf[start..]).unwrap_or("")
}

#[inline(never)]
fn place_toast_card(
    card: El,
    key: &str,
    w: f32,
    order: i16,
    (lift, height, scale, visible, content): (f32, f32, f32, bool, bool),
    pulse: Option<(f32, Anim)>,
) -> El {
    let mut card = card
        .key(key)
        .w(w)
        .pin(Some(0.0), None, None, Some(0.0))
        .paint_order(order);
    if !content {
        // Behind the front one, as tall as it (`--front-toast-height`).
        card = card.h(height).clip_soft(0.0);
    }
    if !content || !visible {
        // Keep collapsed back-of-stack and overflow cards visually stacked while excluding their
        // hidden content and controls from focus, hit-testing, and the accessibility tree.
        card = card.inert().a11y_hidden();
    }
    let (pulse_scale, scale_motion) = pulse.unwrap_or((1.0, MOVE));
    card.offset(0.0, -lift)
        .transition(presence_transition())
        .offset_motion(MOVE)
        .scale(scale * pulse_scale)
        .scale_motion(scale_motion)
        .opacity(if visible { 1.0 } else { 0.0 })
        .opacity_motion(FADE)
}

#[inline(never)]
fn finish_toast_stack(
    stack: El,
    narrow: bool,
    width: f32,
    w: f32,
    reach: f32,
    clearance: ComposerClearance,
) -> El {
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let bottom = if narrow {
        clearance_bottom(clearance, 16.0, 16.0, w, reach)
    } else if width > 600.0 && crate::glass::is_active() {
        let left = if rtl { 32.0 } else { width - 32.0 - w };
        clearance_bottom(clearance, 32.0, left, w, reach)
    } else {
        32.0
    };
    let stack = stack.h(reach.max(1.0));
    let pinned = if narrow {
        stack.pin(Some(16.0), None, None, Some(bottom))
    } else if rtl {
        stack.pin(Some(32.0), None, None, Some(bottom))
    } else {
        stack.pin(None, None, Some(32.0), Some(bottom))
    };
    pinned.unmirrored().raise()
}

mod ops {
    use crate::palette::Pal;
    use rune::{Anim, El, Tx};
    use rune_kit::ToastEvent;

    use super::super::Shown;
    use super::super::state::{stack_key, step};
    use super::{ComposerClearance, MOVE, ToastHost, card, lookup_height};

    pub(super) struct CardPlacement {
        pub(super) lift: f32,
        pub(super) height: f32,
        pub(super) scale: f32,
        pub(super) visible: bool,
        pub(super) content: bool,
    }

    pub(super) trait ViewOps {
        fn entry_count(&self) -> usize;
        fn entry_meta(&self, index: usize) -> Option<(u64, bool)>;
        fn viewport_width(&self) -> f32;
        fn place(&self, id: u64, heights: &[(u64, f32)]) -> Option<CardPlacement>;
        fn render_card(&self, p: &Pal, index: usize, content_shows: bool) -> Option<(El, bool)>;
        fn pulse_of(&self, id: u64) -> Option<(f32, Anim)>;
        fn composer_clearance(&self) -> ComposerClearance;
        fn wire_key(&self, stack: El) -> El;
        fn wire_hover(&self, stack: El) -> El;
    }

    const _: Option<&dyn ViewOps> = None;

    impl<S: ToastHost> ViewOps for S {
        fn entry_count(&self) -> usize {
            self.toast().stack.entries().len()
        }
        fn entry_meta(&self, index: usize) -> Option<(u64, bool)> {
            let e = self.toast().stack.entries().get(index)?;
            Some((e.id, matches!(e.options, Shown::Status(_))))
        }
        fn viewport_width(&self) -> f32 {
            ToastHost::viewport_width(self)
        }
        fn place(&self, id: u64, heights: &[(u64, f32)]) -> Option<CardPlacement> {
            let at = self
                .toast()
                .stack
                .place(id, |entry_id| lookup_height(heights, entry_id))?;
            Some(CardPlacement {
                lift: at.lift,
                height: at.height,
                scale: at.scale,
                visible: at.visible,
                content: at.content,
            })
        }
        fn render_card(&self, p: &Pal, index: usize, content_shows: bool) -> Option<(El, bool)> {
            let e = self.toast().stack.entries().get(index)?;
            match &e.options {
                Shown::Status(entry) => Some((card(self, p, entry, content_shows), true)),
                Shown::Uploads => Some((ToastHost::uploads_card(self, p, content_shows)?, false)),
            }
        }
        fn pulse_of(&self, id: u64) -> Option<(f32, Anim)> {
            self.toast().pulse.of(id)
        }
        fn composer_clearance(&self) -> ComposerClearance {
            ToastHost::composer_clearance(self)
        }
        fn wire_key(&self, stack: El) -> El {
            stack.on_key(stack_key::<S>)
        }
        fn wire_hover(&self, stack: El) -> El {
            stack.on_hover_change(on_stack_hover::<S>)
        }
    }

    #[inline(never)]
    fn on_stack_hover<S: ToastHost>(s: &mut S, inside: bool, tx: &mut Tx) {
        let now = s.clock();
        let event = if inside {
            ToastEvent::PointerOver { now }
        } else {
            ToastEvent::PointerLeft { now }
        };
        let was = s.toast().stack.stack();
        step(s, event, Some(tx));
        if s.toast().stack.stack() != was {
            // Every toast moves and resizes on Sonner's curve (`toast.css`).
            tx.motion_curve(MOVE);
        }
    }
}

#[inline(never)]
fn lookup_height(heights: &[(u64, f32)], id: u64) -> f32 {
    heights
        .iter()
        .find_map(|&(entry_id, h)| (entry_id == id).then_some(h))
        .unwrap_or(0.0)
}

#[inline(never)]
fn view_ops(s: &dyn ops::ViewOps, p: &Pal) -> Option<El> {
    let count = s.entry_count();
    if count == 0 {
        return None;
    }
    let mut key_buf = [0u8; 36];
    let mut inline_heights = [(0u64, 0.0f32); INLINE_TOAST_HEIGHTS];
    let mut overflow_heights: Vec<(u64, f32)> = Vec::new();
    let heights_mut: &mut [(u64, f32)] = if count <= INLINE_TOAST_HEIGHTS {
        &mut inline_heights[..count]
    } else {
        overflow_heights.resize(count, (0, 0.0));
        &mut overflow_heights
    };
    for (order, slot) in heights_mut.iter_mut().enumerate() {
        let Some((id, is_status)) = s.entry_meta(order) else {
            continue;
        };
        let h = rune::memo::layout_size(format_toast_key(id, is_status, &mut key_buf))
            .map_or(0.0, |[_, h]| h);
        *slot = (id, h);
    }
    let heights: &[(u64, f32)] = heights_mut;
    let width = s.viewport_width();
    let narrow = width > 0.0 && width <= 600.0;
    let w = if narrow {
        (width - 32.0).max(0.0)
    } else {
        320.0
    };
    let mut reach = 0.0f32;
    let mut stack = s.wire_key(stack_shell(w));
    for (order, &(id, _)) in heights.iter().enumerate() {
        let Some(at) = s.place(id, heights) else {
            continue;
        };
        let Some((card, is_status)) = s.render_card(p, order, at.content) else {
            continue;
        };
        if at.visible {
            reach = reach.max(
                at.lift
                    + if at.content {
                        at.height
                    } else {
                        at.height * at.scale + (1.0 - at.scale) * at.height * 0.5
                    },
            );
        }
        stack = stack.child(place_toast_card(
            card,
            format_toast_key(id, is_status, &mut key_buf),
            w,
            order as i16,
            (at.lift, at.height, at.scale, at.visible, at.content),
            s.pulse_of(id),
        ));
    }
    let stack = s.wire_hover(stack);
    Some(finish_toast_stack(
        stack,
        narrow,
        width,
        w,
        reach,
        s.composer_clearance(),
    ))
}

/// Match Electron's fixed bottom corner on desktop (`packages/ui/src/feedback/toast/toast.tsx`).
/// At 600 pt or narrower the stack spans the window with 16 pt margins. Only there do we
/// lift it above the composer so the full-width toast doesn't block Send.
pub fn view<S: ToastHost>(s: &S, p: &Pal) -> Option<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        view_ops(s, p)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    super::split::view(s, p)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn view_ready<S: ToastHost>(s: &S, p: &Pal) -> Option<El> {
    view_ops(s, p)
}

fn rect_identity(r: [f32; 4]) -> [f32; 4] {
    r
}

fn rect_top(r: [f32; 4]) -> f32 {
    r[1]
}

#[inline(never)]
fn clearance_bottom(clearance: ComposerClearance, base: f32, left_offset: f32, w: f32, reach: f32) -> f32 {
    if clearance == ComposerClearance::None {
        return base;
    }
    let Some([wx, wy, _, wh]) = rune::memo::layout_with("window", rect_identity) else {
        return base;
    };
    let Some([cx, cy, cw, ch]) = rune::memo::layout_with("composer", rect_identity) else {
        return base;
    };
    let left = wx + left_offset;
    if left >= cx + cw || left + w <= cx {
        return base;
    }
    let top_y = if clearance == ComposerClearance::Session {
        rune::memo::layout_with("composer-dock", rect_top)
            .or_else(|| rune::memo::layout_with("dock", rect_top))
            .map_or(cy, |dy| cy.min(dy))
    } else {
        cy
    };
    if clearance == ComposerClearance::Draft {
        let toast_h = reach.max(64.0);
        if !((wy + wh - base) > top_y && (wy + wh - base - toast_h) < cy + ch) {
            return base;
        }
    }
    base.max(wy + wh - top_y + 8.0)
}

#[inline(never)]
fn close_button_face(p: &Pal) -> El {
    row()
        .key("toast-dismiss")
        .role("button")
        .label_static(opencode_i18n::t!("ui.common.dismiss"))
        .help(opencode_i18n::t!("ui.common.dismiss"))
        .size(20.0, 20.0)
        .radius(4.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        // A click leaves focus where it was (the composer): the button leaves with its toast,
        // and focus taken by it, or by the stack around it, would fall to an unrelated control.
        .preserve_focus_on_press(true)
        .hover_group()
        // `icon-muted` at rest, `icon-base` under the pointer.
        .child(icon(&CLOSE, 16.0).color(p.icon_muted))
        .child(
            icon(&CLOSE, 16.0)
                .color(p.icon)
                .absolute(2.0, 2.0)
                .group_opacity(0.0, 1.0),
        )
}

#[inline(never)]
fn card_lead_el(p: &Pal, loading: bool, glyph: Option<&'static Icon>) -> Option<El> {
    // Work under way shows the app's loader where a glyph goes.
    if loading {
        Some(
            el().key("toast-icon").w(16.0).h(20.0).center().child(
                crate::widgets::loader()
                    .size(14.0)
                    .build(&crate::palette::kit(p)),
            ),
        )
    } else {
        glyph.map(|g| {
            el().key("toast-icon")
                .w(16.0)
                .h(20.0)
                .center()
                .child(icon(g, 16.0).color(p.icon))
        })
    }
}

#[inline(never)]
fn assemble_one_line_body(
    p: &Pal,
    title: &str,
    content_shows: bool,
    lead: Option<El>,
    action_btn: El,
    close: El,
) -> El {
    let title = text(title)
        .key("toast-title")
        .font(TITLE)
        .color(p.text)
        .help_when_truncated(title)
        .truncate()
        .grow(1.0)
        .shrink()
        .min_w(0.0);
    row()
        .key("toast-head")
        .w_full()
        .center_y()
        .gap(8.0)
        .opacity(if content_shows { 1.0 } else { 0.0 })
        .opacity_motion(CONTENT_FADE)
        .children(lead.map(|l| l.mr(4.0)))
        .child(title)
        .child(action_btn)
        .child(close)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn assemble_card_body(
    p: &Pal,
    title: &str,
    description: Option<&str>,
    quote: Option<&str>,
    next: Option<&str>,
    has_progress: bool,
    content_shows: bool,
    lead: Option<El>,
    action_btn: Option<El>,
    extra_btns: Vec<El>,
    close: El,
) -> El {
    // Unlike toast.css's single-line title, a warning must keep its complete explanation.
    let desc_font = if has_progress { PROGRESS_DESC } else { DESC };
    let mut content = col()
        .key("toast-content")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(4.0)
        .child(
            text(title)
                .key("toast-title")
                .font(TITLE)
                .color(p.text)
                .wrap_anywhere()
                .w_full(),
        )
        .children(description.map(|desc| {
            text(desc)
                .key("toast-description")
                .font(desc_font)
                .color(p.muted)
                .wrap_anywhere()
                .w_full()
        }))
        // The server's words, set apart by a rule as a quotation is, in the text colour: theirs.
        .children(quote.map(|q| {
            el().key("toast-quote")
                .role("note")
                .w_full()
                .pl(9.0)
                .py(1.0)
                .border_sides([0.0, 0.0, 0.0, 2.0], p.border)
                .child(text(q).font(DESC).color(p.text).wrap_anywhere().w_full())
        }))
        .children(next.map(|n| {
            text(n)
                .key("toast-next")
                .font(DESC)
                .color(p.muted)
                .wrap_anywhere()
                .w_full()
                .mt(4.0)
        }));
    if let Some(btn) = action_btn {
        content = content.child(
            row()
                .key("toast-actions")
                .mt(8.0)
                .gap(8.0)
                .child(btn)
                .child(spacer().fill(Color::TRANSPARENT)),
        );
    } else if !extra_btns.is_empty() {
        content = content.child(
            row()
                .key("toast-actions")
                .mt(8.0)
                .gap(8.0)
                .wrap()
                .children(extra_btns),
        );
    }
    row()
        .key("toast-head")
        .w_full()
        .gap(12.0)
        .opacity(if content_shows { 1.0 } else { 0.0 })
        .opacity_motion(CONTENT_FADE)
        .children(lead)
        .child(content)
        .child(close)
}

/// The card (`.toast-v2`): 12 in, its icon's, content's and close button's columns 12 apart,
/// the actions 12 under the content in its column; a title with one action is a single 40 pt
/// line instead, the action beside the words. Behind the front toast of a collapsed stack
/// its contents hide (`[data-expanded="false"][data-front="false"] > *`).
fn card<S: ToastHost>(s: &S, p: &Pal, entry: &Entry<S::CustomAction>, content_shows: bool) -> El {
    let id = entry.id;
    let close = close_button_face(p).on_press(move |s: &mut S, tx: &mut Tx| {
        dismiss_id(s, id);
        // `ToastOptions.onDismiss`: the person closed it.
        s.on_dismissed(id, tx);
        sync_wake(s, tx);
        tx.animated();
    });
    let action_btn = entry
        .action
        .as_ref()
        .map(|action| action_button(s, p, id, action));
    let lead = card_lead_el(p, entry.loading, entry.icon);

    // A title and one action ("Removed from queue", Undo) is one line: the button beside the
    // words rather than under them, so the toast is as short as what it says (deliberate
    // difference: official stacks every action under the content).
    let one_line = entry.description.is_none()
        && entry.quote.is_none()
        && entry.next.is_none()
        && entry.buttons.is_empty();
    let action_btn = match (one_line, action_btn) {
        (true, Some(btn)) => {
            let body = assemble_one_line_body(p, &entry.title, content_shows, lead, btn, close);
            return frame::<S>(p, entry, body).py(8.0).pl(14.0).pr(8.0);
        }
        (_, action_btn) => action_btn,
    };

    let extra_btns = if action_btn.is_none() && !entry.buttons.is_empty() {
        entry
            .buttons
            .iter()
            .enumerate()
            .map(|(i, b)| extra_button::<S>(p, id, i, b))
            .collect()
    } else {
        Vec::new()
    };
    let body = assemble_card_body(
        p,
        &entry.title,
        entry.description.as_deref(),
        entry.quote.as_deref(),
        entry.next.as_deref(),
        entry.progress.is_some(),
        content_shows,
        lead,
        action_btn,
        extra_btns,
        close,
    );
    frame::<S>(p, entry, body).padding(12.0)
}

#[inline(never)]
fn frame_base(p: &Pal, title: &str, body: El, progress: Option<f32>) -> El {
    // A group named by its title: what it says reaches a reader once, through the announcement
    // `show` makes, not as a live region that also reads its buttons as part of the message.
    let base = col().role("group").label(title).radius(8.0);
    let shell = if crate::glass::is_active() {
        crate::glass::apply(base, crate::glass::GlassTier::Popover)
    } else {
        base.fill(p.layer1).elevate(p.floating)
    };
    shell
        .transition(Transition::none())
        .motion(Spring::NONE)
        .child(body)
        .children(progress.map(|fraction| progress_bar(p, title, fraction)))
}

/// The card's surface around `body`; each layout sets its own padding.
fn frame<S: ToastHost>(p: &Pal, entry: &Entry<S::CustomAction>, body: El) -> El {
    frame_base(p, &entry.title, body, entry.progress).on_background_press(|_: &mut S| {})
}

/// `rune_kit::Toast::progress`'s bar: 3 pt along the card's bottom edge, inside its rounded
/// corners, on the kit's track. Filled in `icon-base`, the progress ring's ink
/// (`ui.progressCircle`): the kit's active border barely shows on the dark toast.
#[inline(never)]
fn progress_bar(p: &Pal, title: &str, fraction: f32) -> El {
    let clamped = if fraction.is_nan() || fraction <= 0.0 {
        0.0
    } else {
        fraction.min(1.0)
    };
    let percent = (f64::from(clamped) * 100.0).round();
    let fill = el()
        .key("toast-progress-fill")
        .h_full()
        .w_frac(clamped)
        .fill(p.icon)
        .a11y_hidden();
    let track_fill = if crate::glass::is_active() { p.layer2 } else { crate::palette::kit(p).c.surface_base };
    let track = row()
        .key("toast-progress")
        .role("progressbar")
        .label(title)
        .range_value(percent, 0.0, 100.0)
        .a11y_value(opencode_i18n::percent(f64::from(clamped)))
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .h(3.0)
        .fill(track_fill)
        .child(fill);
    el().key("toast-progress-clip")
        .role("none")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .clip_rounded(8.0)
        .child(track)
}

#[inline(never)]
fn toast_button_face(p: &Pal, key: &str, label: Cow<'_, str>, secondary: bool) -> El {
    let text_el = text(&*label).font(TITLE).color(p.text);
    let base = row()
        .key(key)
        .role("button")
        .label(label.into_owned())
        .h(24.0)
        .px(9.0)
        .radius(4.0)
        .center();
    let styled = if secondary {
        base
    } else {
        base.fill(neutral_fill(p)).elevate(neutral_lift(p))
    };
    styled
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .child(text_el)
}

fn action_button<S: ToastHost>(
    s: &S,
    p: &Pal,
    id: u64,
    action: &ToastAction<S::CustomAction>,
) -> El {
    let (key, label) = match action {
        ToastAction::Reveal(label, _) => ("toast-reveal", Cow::Borrowed(label.as_str())),
        ToastAction::CopyDetails(_) => (
            "toast-copy-details",
            Cow::Borrowed(opencode_i18n::t!("rune.error.copyDetails")),
        ),
        ToastAction::Custom(custom) => {
            let meta = s.custom_action_meta(custom);
            (meta.key, Cow::Owned(meta.label))
        }
    };
    let action = action.clone();
    toast_button_face(p, key, label, false).on_press(move |s: &mut S, tx: &mut Tx| {
        match action.clone() {
            ToastAction::Reveal(_, path) => {
                dismiss_id(s, id);
                s.reveal_path(&path);
            }
            ToastAction::CopyDetails(details) => {
                dismiss_id(s, id);
                tx.copy_rich(rune::ClipboardContent::new(details));
            }
            ToastAction::Custom(custom) => s.on_custom_action(id, custom, tx),
        }
        sync_wake(s, tx);
    })
}

/// A button in a multi-button toast's action row (`button-v2` small, neutral or ghost, 13/530).
fn extra_button<S: ToastHost>(
    p: &Pal,
    id: u64,
    i: usize,
    button: &ToastButton<S::CustomAction>,
) -> El {
    let mut key_buf = [0u8; 32];
    let key = button.key.map_or_else(
        || format_index_key(b"toast-action-", i, &mut key_buf),
        Cow::Borrowed,
    );
    let action = button.action.clone();
    toast_button_face(p, &key, Cow::Borrowed(button.label.as_str()), button.secondary).on_press(
        move |s: &mut S, tx: &mut Tx| {
            let was = s.toast().stack.stack();
            s.on_custom_action(id, action.clone(), tx);
            sync_wake(s, tx);
            if s.toast().stack.stack() != was {
                tx.motion_curve(MOVE);
            }
        },
    )
}

/// `button-v2` neutral at size small (`button.css`). Dark's fill is `alpha-light-6` over the
/// toast, which the theme's token flattened over `bg-base` isn't.
fn neutral_fill(p: &Pal) -> Color {
    if !crate::glass::is_active() && p.dark && p.theme == 0 {
        Color::WHITE.alpha(0.06)
    } else {
        p.q.neutral
    }
}

/// `--v2-elevation-button-neutral`: a drop and the 0.5px ring outside the button, and in dark the
/// 0.5px lit top edge (`theme.css`).
pub fn neutral_lift(p: &Pal) -> [Shadow; 4] {
    let (y, blur) = if p.dark { (1.0, 2.0) } else { (1.0, 1.5) };
    let top = if p.dark {
        Shadow {
            y: -0.5,
            color: Color::WHITE.alpha(0.1),
            ..Shadow::default()
        }
    } else {
        Shadow::default()
    };
    [
        Shadow {
            y,
            blur,
            color: p.q.neutral_shadow,
            ..Shadow::default()
        },
        Pal::ring_out(p.q.neutral_ring),
        top,
        Shadow::default(),
    ]
}
