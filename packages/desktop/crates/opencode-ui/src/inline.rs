//! Composable horizontal inline text slot (`InlineSwap`): smooth width glide + soft trailing
//! linear edge + genuine `Live::pulse` horizontal dissolve (zero vertical tumbling, zero pop).
//!
//! Two transition modes:
//! - **Prefix extension/contraction** (`" file"` <-> `" files"`, `" search"` <-> `" searches"`):
//!   the shared prefix stays rock-solid at 100% opacity while ONLY the added/removed suffix
//!   (`"s"` / `"es"`) fades smoothly `0 -> 1` (180 ms) or `1 -> 0` (110 ms) via `Live::pulse`
//!   as the slot width glides on `SLIDE`.
//! - **Full word swap** (`"Explored"` -> `"Ran"` -> `"Edited"`, `"files"` -> `"reads"`, `"·"` <-> `","`):
//!   baseline horizontal dissolve (`110 ms EXIT` out, `55 ms` hold, `180 ms EASE_OUT` in) via
//!   `Live::pulse` while the slot width glides smoothly on `SLIDE`.

use std::cell::RefCell;
use std::time::Duration;

use rune::{Anim, Color, Curve, Easing, El, Live, TextStyle, Transition, el, row, text};

use crate::roll::{EDGE_X, RollStore, SLIDE};

const SWAP_OUT: f32 = 0.08;
const SWAP_IN: f32 = 0.16;
const SWAP_IN_HOLD: Duration = Duration::from_millis(65);
const SUFFIX_IN: f32 = 0.18;
const MAX_RETAINED_CAP: usize = 512;

fn trim_slot_str(buf: &mut String) {
    if buf.capacity() > MAX_RETAINED_CAP && buf.len() < MAX_RETAINED_CAP / 4 {
        buf.shrink_to(MAX_RETAINED_CAP / 4);
    }
}

#[derive(Clone)]
struct Memory {
    base: String,
    added: String,
    outgoing: String,
    outgoing_x: f32,
    full: String,
    in_op: Live<f32>,
    out_op: Live<f32>,
    seen: bool,
}

impl Default for Memory {
    fn default() -> Self {
        Self {
            base: String::new(),
            added: String::new(),
            outgoing: String::new(),
            outgoing_x: 0.0,
            full: String::new(),
            in_op: Live::new(1.0),
            out_op: Live::new(0.0),
            seen: false,
        }
    }
}

thread_local! {
    static SLOTS: RefCell<RollStore<Memory>> = RefCell::new(RollStore::default());
}

/// Composable horizontal inline text slot with smooth width glide, suffix fade, and soft linear trailing edge.
pub struct InlineSwap {
    key: String,
    text: String,
    font: TextStyle,
    color: Color,
    lead: f32,
    trail: f32,
    extend: bool,
    reduced: bool,
}

impl InlineSwap {
    #[inline]
    pub fn new(key: impl Into<String>, text: impl Into<String>, font: TextStyle, color: Color) -> Self {
        Self::new_inner(key.into(), text.into(), font, color)
    }

    #[inline(never)]
    fn new_inner(key: String, text: String, font: TextStyle, color: Color) -> Self {
        Self {
            key,
            text,
            font,
            color,
            lead: 0.0,
            trail: 0.0,
            extend: false,
            reduced: false,
        }
    }

    pub fn lead(mut self, px: f32) -> Self {
        self.lead = px.max(0.0);
        self
    }

    pub fn trail(mut self, px: f32) -> Self {
        self.trail = px.max(0.0);
        self
    }

    /// Prefix-related updates (`" file"` <-> `" files"`) keep the shared prefix rock-solid at
    /// 100% opacity and softly dissolve only the added/removed suffix as width glides.
    pub fn extend(mut self, on: bool) -> Self {
        self.extend = on;
        self
    }

    pub fn reduced(mut self, on: bool) -> Self {
        self.reduced = on;
        self
    }

    pub fn build(self) -> El {
        let line = self.font.line_px();
        if self.reduced {
            SLOTS.with(|cell| cell.borrow_mut().remove(&self.key));
            let content = row()
                .key("base")
                .h(line)
                .center_y()
                .transition(Transition::none())
                .child(text(self.text.clone()).key("a").font(self.font).color(self.color));
            let content = if cfg!(not(target_arch = "wasm32")) { content.a11y_hidden() } else { content };
            return crate::drum::apply_a11y(row().key(self.key), self.text)
                .h(line)
                .pl(self.lead)
                .pr(self.trail)
                .center_y()
                .child(content);
        }
        let measure = |s: &str| {
            if s.is_empty() { 0.0 } else { rune::text::measure(s, &[], self.font, None).0 }
        };
        let text_w = measure(&self.text);
        let content_w = self.lead + text_w + self.trail;
        let box_w = content_w + EDGE_X;

        let (base, added, outgoing, outgoing_x, is_suffix_anim, just_activated, in_op, out_op) = SLOTS.with(|cell| {
            cell.borrow_mut().update(&self.key, |next| {
                let was_stationary = next.seen && next.outgoing.is_empty() && next.added.is_empty();
                let mut suffix_mode = false;
                if !next.seen {
                    next.seen = true;
                    next.base.clone_from(&self.text);
                    next.added.clear();
                    next.outgoing.clear();
                    next.outgoing_x = 0.0;
                    next.full.clone_from(&self.text);
                    let _ = next.in_op.snap(1.0);
                    let _ = next.out_op.snap(0.0);
                } else if next.full != self.text {
                    if self.extend && !next.full.trim().is_empty() && self.text.starts_with(&next.full) {
                        // Growing prefix (" file" -> " files"): keep " file" at 100%, pulse "s" 0 -> 1!
                        suffix_mode = true;
                        next.base.clone_from(&next.full);
                        self.text[next.full.len()..].clone_into(&mut next.added);
                        next.outgoing.clear();
                        next.outgoing_x = 0.0;
                        next.full.clone_from(&self.text);
                        let _ = next.out_op.snap(0.0);
                        let _ = next.in_op.pulse(0.0, 1.0, Duration::ZERO);
                    } else if self.extend && !self.text.trim().is_empty() && next.full.starts_with(&self.text) {
                        // Shrinking prefix (" files" -> " file"): keep " file" at 100%, pulse "s" 1 -> 0!
                        suffix_mode = true;
                        next.base.clone_from(&self.text);
                        next.added.clear();
                        next.full[self.text.len()..].clone_into(&mut next.outgoing);
                        next.outgoing_x = measure(&self.text);
                        next.full.clone_from(&self.text);
                        let _ = next.in_op.snap(1.0);
                        let _ = next.out_op.pulse(1.0, 0.0, Duration::ZERO);
                    } else {
                        // Full horizontal word swap ("Explored" -> "Ran" -> "Edited", "files" -> "reads")
                        next.outgoing.clone_from(&next.full);
                        next.full.clone_from(&self.text);
                        next.outgoing_x = 0.0;
                        next.base.clear();
                        next.added.clone_from(&self.text);
                        let _ = next.out_op.pulse(1.0, 0.0, Duration::ZERO);
                        let _ = next.in_op.pulse(0.0, 1.0, SWAP_IN_HOLD);
                    }
                    trim_slot_str(&mut next.base);
                    trim_slot_str(&mut next.added);
                    trim_slot_str(&mut next.outgoing);
                    trim_slot_str(&mut next.full);
                } else {
                    suffix_mode = !next.base.is_empty() && (!next.added.is_empty() || !next.outgoing.is_empty());
                }
                let just_activated = was_stationary && (!next.outgoing.is_empty() || !next.added.is_empty());
                (
                    next.base.clone(),
                    next.added.clone(),
                    next.outgoing.clone(),
                    next.outgoing_x,
                    suffix_mode,
                    just_activated,
                    next.in_op.clone(),
                    next.out_op.clone(),
                )
            })
        });

        let stationary = outgoing.is_empty() && added.is_empty();
        // While stationary, `base` was never split and equals `self.text`.
        let base_w = if stationary { text_w } else { measure(&base) };
        let layer = |key: &'static str, x: f32, w: f32, body: String| {
            row()
                .key(key)
                .absolute(self.lead + x, 0.0)
                .w(w)
                .h(line)
                .center_y()
                .transition(Transition::none())
                .child(text(body).key("a").font(self.font).color(self.color))
        };
        let base_layer = layer("base", 0.0, base_w, base);
        let mut inner = el()
            .key("slot")
            .w_full()
            .h(line)
            .transition(Transition::none())
            .child(base_layer);
        if !stationary {
            let in_rest = if is_suffix_anim {
                Anim::from(Curve::tween(SUFFIX_IN, Easing::EASE_OUT))
            } else {
                Anim::from(Curve::tween(SWAP_IN, Easing::EASE_OUT))
            };
            let out_rest = Anim::from(Curve::tween(SWAP_OUT, Easing::EXIT));
            let bind_opacity = |el: El, op: Live<f32>, rest: Anim| {
                let mut el = el.live_opacity(op.smooth_with(Anim::INSTANT).rest_with(rest));
                // A fresh `Bound::new` starts with `seen: None` and snaps straight to `rest`.
                // Arm `seen` on first activation so the initial swap replays its `Live::pulse`
                // while landing commits still clear `seen` in `carry_live_bindings`.
                if just_activated {
                    let mut bound = rune::live::Bound::new(
                        op.smooth_with(Anim::INSTANT).rest_with(rest),
                        rune::live::Property::Opacity,
                    );
                    bound.mark_pending_set();
                    el.bind_live(bound);
                }
                el
            };
            let out_layer = bind_opacity(
                layer("out", outgoing_x, measure(&outgoing), outgoing).frame_motion(Anim::INSTANT),
                out_op,
                out_rest,
            )
            .a11y_hidden();
            let in_layer = bind_opacity(
                layer("in", base_w, measure(&added), added).frame_motion(Anim::INSTANT),
                in_op,
                in_rest,
            );
            inner = inner.child(out_layer).child(in_layer);
        }

        // Keep `pr(EDGE_X).mr(-EDGE_X)` on an inner overlay wrapper so the keyed outer box stays
        // `content_w` across animating, reduced, and settled states. While stationary, the text has
        // never changed so all glyphs stay clear of the `EDGE_X` pad and hard `.clip_x()` matches
        // `.clip_fade_x_linear(0.0, EDGE_X)` without propagating a soft-fade ramp.
        let clip = row()
            .key("clip")
            .w(box_w)
            .h(line)
            .pr(EDGE_X)
            .mr(-EDGE_X)
            .motion(SLIDE)
            .animated_changes()
            .transition(Transition::none());
        let clip = if stationary { clip.clip_x() } else { clip.clip_fade_x_linear(0.0, EDGE_X) }.child(inner);

        let clip = if cfg!(not(target_arch = "wasm32")) { clip.a11y_hidden() } else { clip };
        crate::drum::apply_a11y(row().key(self.key), self.text)
            .w(content_w)
            .h(line)
            .motion(SLIDE)
            .animated_changes()
            .child(clip)
    }
}
