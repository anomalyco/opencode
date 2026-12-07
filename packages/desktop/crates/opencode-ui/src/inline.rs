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
use std::collections::HashMap;
use std::time::Duration;

use rune::{Anim, Color, Curve, Easing, El, Live, TextStyle, Transition, el, row, text};

use crate::roll::{EDGE_X, SLIDE};

const MAX_SLOTS: usize = 512;
const SWAP_OUT: f32 = 0.08;
const SWAP_IN: f32 = 0.16;
const SWAP_IN_HOLD: Duration = Duration::from_millis(65);
const SUFFIX_IN: f32 = 0.18;
/// Vertical ink clearance above and below `line` (compensated by negative `mt`/`mb`, mirroring
/// `Drum::WORD_PAD`) so the horizontal trailing clip never shaves ascenders or descenders.
const INK_PAD_Y: f32 = 4.0;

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
    used: u64,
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
            used: 0,
        }
    }
}

#[derive(Default)]
struct Store {
    slots: HashMap<String, Memory>,
    tick: u64,
}

impl Store {
    fn evict(&mut self, keep: &str) {
        if self.slots.len() <= MAX_SLOTS {
            return;
        }
        let mut order: Vec<(u64, String)> = self
            .slots
            .iter()
            .filter(|(k, _)| k.as_str() != keep)
            .map(|(k, m)| (m.used, k.clone()))
            .collect();
        order.sort_unstable();
        let target = MAX_SLOTS * 3 / 4;
        for (_, k) in order {
            if self.slots.len() <= target {
                break;
            }
            self.slots.remove(&k);
        }
    }
}

thread_local! {
    static SLOTS: RefCell<Store> = RefCell::new(Store::default());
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
    pub fn new(key: impl Into<String>, text: impl Into<String>, font: TextStyle, color: Color) -> Self {
        Self {
            key: key.into(),
            text: text.into(),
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
            SLOTS.with(|cell| {
                cell.borrow_mut().slots.remove(&self.key);
            });
            let content = row()
                .key("base")
                .h(line)
                .center_y()
                .child(text(self.text.clone()).key("a").font(self.font).color(self.color));
            return row()
                .key(self.key)
                .role("text")
                .label(self.text)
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
        let box_h = line + 2.0 * INK_PAD_Y;

        let (base, added, outgoing, outgoing_x, is_suffix_anim, in_op, out_op) = SLOTS.with(|cell| {
            let mut store = cell.borrow_mut();
            store.tick += 1;
            let tick = store.tick;
            let mem = store.slots.entry(self.key.clone()).or_default();
            mem.used = tick;
            let previous = rune::memo::snapshot(&self.key, mem);
            let mut next = (*previous).clone();
            next.used = tick;

            let mut suffix_mode = false;
            if !next.seen {
                next.seen = true;
                next.base = self.text.clone();
                next.added.clear();
                next.outgoing.clear();
                next.outgoing_x = 0.0;
                next.full = self.text.clone();
                let _ = next.in_op.snap(1.0);
                let _ = next.out_op.snap(0.0);
            } else if next.full != self.text {
                if self.extend && !next.full.trim().is_empty() && self.text.starts_with(&next.full) {
                    // Growing prefix (" file" -> " files"): keep " file" at 100%, pulse "s" 0 -> 1!
                    suffix_mode = true;
                    next.base = next.full.clone();
                    next.added = self.text[next.full.len()..].to_owned();
                    next.outgoing.clear();
                    next.outgoing_x = 0.0;
                    next.full = self.text.clone();
                    let _ = next.out_op.snap(0.0);
                    let _ = next.in_op.pulse(0.0, 1.0, Duration::ZERO);
                } else if self.extend && !self.text.trim().is_empty() && next.full.starts_with(&self.text) {
                    // Shrinking prefix (" files" -> " file"): keep " file" at 100%, pulse "s" 1 -> 0!
                    suffix_mode = true;
                    next.base = self.text.clone();
                    next.added.clear();
                    next.outgoing = next.full[self.text.len()..].to_owned();
                    next.outgoing_x = measure(&self.text);
                    next.full = self.text.clone();
                    let _ = next.in_op.snap(1.0);
                    let _ = next.out_op.pulse(1.0, 0.0, Duration::ZERO);
                } else {
                    // Full horizontal word swap ("Explored" -> "Ran" -> "Edited", "files" -> "reads")
                    next.outgoing = std::mem::replace(&mut next.full, self.text.clone());
                    next.outgoing_x = 0.0;
                    next.base.clear();
                    next.added = self.text.clone();
                    let _ = next.out_op.pulse(1.0, 0.0, Duration::ZERO);
                    let _ = next.in_op.pulse(0.0, 1.0, SWAP_IN_HOLD);
                }
            } else {
                suffix_mode = !next.base.is_empty() && (!next.added.is_empty() || !next.outgoing.is_empty());
            }

            let out = (
                next.base.clone(),
                next.added.clone(),
                next.outgoing.clone(),
                next.outgoing_x,
                suffix_mode,
                next.in_op.clone(),
                next.out_op.clone(),
            );
            *mem = next;
            store.evict(&self.key);
            out
        });

        let in_rest = if is_suffix_anim {
            Anim::from(Curve::tween(SUFFIX_IN, Easing::EASE_OUT))
        } else {
            Anim::from(Curve::tween(SWAP_IN, Easing::EASE_OUT))
        };
        let out_rest = Anim::from(Curve::tween(SWAP_OUT, Easing::EXIT));

        let base_w = measure(&base);
        let added_w = measure(&added);
        let out_w = measure(&outgoing);

        let base_layer = row()
            .key("base")
            .absolute(self.lead, 0.0)
            .w(base_w)
            .h(line)
            .center_y()
            .transition(Transition::none())
            .child(text(base).key("a").font(self.font).color(self.color));

        let out_layer = row()
            .key("out")
            .absolute(self.lead + outgoing_x, 0.0)
            .w(out_w)
            .h(line)
            .center_y()
            .frame_motion(Anim::INSTANT)
            .live_opacity(out_op.smooth_with(Anim::INSTANT).rest_with(out_rest))
            .transition(Transition::none())
            .child(text(outgoing).key("a").font(self.font).color(self.color));

        let in_layer = row()
            .key("in")
            .absolute(self.lead + base_w, 0.0)
            .w(added_w)
            .h(line)
            .center_y()
            .frame_motion(Anim::INSTANT)
            .live_opacity(in_op.smooth_with(Anim::INSTANT).rest_with(in_rest))
            .transition(Transition::none())
            .child(text(added).key("a").font(self.font).color(self.color));

        let inner = el()
            .key("slot")
            .w_full()
            .h(line)
            .child(base_layer)
            .child(out_layer)
            .child(in_layer);

        row()
            .key(self.key)
            .role("text")
            .label(self.text)
            .w(box_w)
            .h(box_h)
            .py(INK_PAD_Y)
            .mt(-INK_PAD_Y)
            .mb(-INK_PAD_Y)
            .pr(EDGE_X)
            .mr(-EDGE_X)
            .motion(SLIDE)
            .animated_changes()
            .clip_fade_linear(0.0, 0.0, EDGE_X, 0.0)
            .child(inner)
    }
}
