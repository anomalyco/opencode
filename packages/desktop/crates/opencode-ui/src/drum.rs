//! Linear-masked vertical word drum: new text rises from below, old text exits through the
//! top, both at 100% opacity, feathered by a `clip_fade_linear` window whose vertical ramps
//! live in `WORD_PAD` (8 pt above and below the line box) and whose trailing horizontal ramp
//! lives in `EDGE_X` (12 pt trailing padding). Faces sit one line plus one pad apart, so the
//! face before rests just past the top ramp's clear end and the next just past the bottom's.
//!
//! The live face keeps one key (`{key}.live`) as the words change: it moves to the new face's
//! place at once and the outgoing words take a fresh node. Whatever runs inside the live face
//! (a shimmer's loops) carries on across a change instead of starting over.
//!
//! Width springs directly to the new text's width on the same frame the reel starts rolling
//! (`SLIDE` + `width_leads`). The reel runs on an interruptible `Live<[f32; 2]>` track so
//! server-driven updates animate smoothly even on `Commit::Unprompted` and carry velocity when
//! interrupted mid-flight.

use std::cell::RefCell;
use std::collections::HashMap;

use rune::{Anim, AnimExt as _, Color, El, Live, TextStyle, Transition, el, row, text};

use crate::roll::{EDGE_X, ROLL, SLIDE, WORD_PAD};

const MAX_DRUMS: usize = 512;

#[derive(Clone)]
struct Memory {
    faces: Vec<(i64, String)>,
    target: i64,
    base: i64,
    text: String,
    reel: Live<[f32; 2]>,
    seen: bool,
    used: u64,
}

impl Default for Memory {
    fn default() -> Self {
        Self {
            faces: Vec::new(),
            target: 0,
            base: 0,
            text: String::new(),
            reel: Live::new([0.0, 0.0]),
            seen: false,
            used: 0,
        }
    }
}

#[derive(Default)]
struct Store {
    drums: HashMap<String, Memory>,
    tick: u64,
}

impl Store {
    fn evict(&mut self, keep: &str) {
        if self.drums.len() <= MAX_DRUMS {
            return;
        }
        let mut order: Vec<(u64, String)> = self
            .drums
            .iter()
            .filter(|(k, _)| k.as_str() != keep)
            .map(|(k, m)| (m.used, k.clone()))
            .collect();
        order.sort_unstable();
        let target = MAX_DRUMS * 3 / 4;
        for (_, k) in order {
            if self.drums.len() <= target {
                break;
            }
            self.drums.remove(&k);
        }
    }
}

thread_local! {
    static DRUMS: RefCell<Store> = RefCell::new(Store::default());
}

/// True when `old` and `new` share a non-empty prefix relation (e.g. `" file"` <-> `" files"`,
/// `" search"` <-> `" searches"`, `"a.rs"` -> `"a.rs, b.rs"`) so the face updates in place
/// and the trailing edge uncovers/covers the added letters instead of rolling the whole word.
fn prefix_related(old: &str, new: &str) -> bool {
    let (a, b) = (old.trim(), new.trim());
    !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a))
}

/// Linear-masked vertical word drum builder.
type FaceFn<'a> = &'a dyn Fn(&str, bool) -> El;
type MeasureFn<'a> = &'a dyn Fn(&str) -> f32;

pub struct Drum<'a> {
    key: String,
    text: String,
    label: Option<String>,
    font: TextStyle,
    color: Color,
    lead: f32,
    edge_x: f32,
    delay: f32,
    extend: bool,
    shrink: bool,
    reduced: bool,
    face: Option<FaceFn<'a>>,
    measure: Option<MeasureFn<'a>>,
}

impl<'a> Drum<'a> {
    pub fn new(key: impl Into<String>, text: impl Into<String>, font: TextStyle, color: Color) -> Self {
        Self {
            key: key.into(),
            text: text.into(),
            label: None,
            font,
            color,
            lead: 0.0,
            edge_x: EDGE_X,
            delay: 0.0,
            extend: false,
            shrink: false,
            reduced: false,
            face: None,
            measure: None,
        }
    }

    /// Trailing horizontal linear-fade ramp width in points (defaults to `EDGE_X`; pass the
    /// gap to the next inline sibling so a shrinking/growing fade finishes before it).
    pub fn edge_x(mut self, px: f32) -> Self {
        self.edge_x = px.max(0.0);
        self
    }

    /// Explicit accessibility label when `text` encodes structured fields.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Custom natural-width measurement `|words| -> f32` matching [`Self::face`].
    pub fn measure(mut self, f: MeasureFn<'a>) -> Self {
        self.measure = Some(f);
        self
    }

    /// Leading gap (points) inside the cell that opens and closes smoothly with the drum
    /// (e.g. `8.0` for a heading beside "Thinking").
    pub fn lead(mut self, px: f32) -> Self {
        self.lead = px.max(0.0);
        self
    }

    /// Optional delay (seconds) before the reel starts rolling (e.g. `HEADING_STAGGER`).
    pub fn delay(mut self, secs: f32) -> Self {
        self.delay = secs.max(0.0);
        self
    }

    /// When true, prefix-related changes (`"file"` -> `"files"`) update the current face in
    /// place so only the slot width glides and the trailing linear edge uncovers the new letters.
    pub fn extend(mut self, on: bool) -> Self {
        self.extend = on;
        self
    }

    /// Allow the drum slot to shrink below its natural text width (e.g. long thought headings
    /// that truncate with a trailing fade when the row is narrow).
    pub fn shrink(mut self, on: bool) -> Self {
        self.shrink = on;
        self
    }

    /// Land changes immediately with no roll (Reduce Motion).
    pub fn reduced(mut self, on: bool) -> Self {
        self.reduced = on;
        self
    }

    /// Custom face renderer `|words, is_current| -> El` (e.g. shimmering status labels).
    pub fn face(mut self, f: &'a dyn Fn(&str, bool) -> El) -> Self {
        self.face = Some(f);
        self
    }

    pub fn build(self) -> El {
        let line = self.font.line_px();
        if self.reduced {
            DRUMS.with(|cell| {
                cell.borrow_mut().drums.remove(&self.key);
            });
            let face_el = match self.face {
                Some(render) => render(&self.text, true),
                None => {
                    let t = text(self.text.clone()).key("a").font(self.font).color(self.color);
                    let t = if self.shrink { t.shrink().min_w(0.0).truncate_fade() } else { t };
                    let label = row().key("label").min_w(0.0).h(line).center_y().child(t);
                    if self.shrink { label.shrink() } else { label }
                }
            };
            let lead = if self.text.is_empty() { 0.0 } else { self.lead };
            let a11y_label = self.label.unwrap_or(self.text);
            let mut slot = row()
                .key(self.key)
                .role("text")
                .label(a11y_label)
                .h(line)
                .pl(lead)
                .center_y()
                .child(face_el);
            if self.shrink {
                slot = slot.shrink().min_w(0.0);
            }
            return slot;
        }
        let measure_words = |words: &str| -> f32 {
            if words.is_empty() {
                0.0
            } else if let Some(m) = self.measure {
                m(words)
            } else {
                rune::text::measure(words, &[], self.font, None).0
            }
        };
        // The window is the line with a feather above and below; faces sit a line and a feather
        // apart, so a resting neighbour lies wholly in the clear part outside the window.
        let window = line + 2.0 * WORD_PAD;
        let pitch = line + WORD_PAD;
        let edge_x = self.edge_x;
        let text_w = measure_words(&self.text);
        let content_w = if self.text.is_empty() { 0.0 } else { self.lead + text_w };
        // Rune uses border-box sizing: include pl(1) + pr(edge_x) in the box width so
        // ml(-1) + mr(-edge_x) yield an exact layout advance of `content_w` and the trailing
        // linear fade ramp sits 100% outside settled text.
        let slot_w = content_w + 1.0 + edge_x;

        let (faces, target, base, reel) = DRUMS.with(|cell| {
            let mut store = cell.borrow_mut();
            store.tick += 1;
            let tick = store.tick;
            let mem = store.drums.entry(self.key.clone()).or_default();
            mem.used = tick;
            let previous = rune::memo::snapshot(&self.key, mem);
            let mut next = (*previous).clone();
            next.used = tick;

            if !next.seen {
                next.seen = true;
                next.target = 0;
                next.base = 0;
                next.text = self.text.clone();
                next.faces = vec![(0, self.text.clone())];
                let _ = next.reel.snap([0.0, 0.0]);
            } else if next.text != self.text {
                if self.extend && prefix_related(&next.text, &self.text) {
                    // Prefix-related change: update current face in place, width glides smoothly.
                    next.text = self.text.clone();
                    if let Some(last) = next.faces.iter_mut().find(|(p, _)| *p == next.target) {
                        last.1 = self.text.clone();
                    } else {
                        next.faces.push((next.target, self.text.clone()));
                    }
                } else {
                    // Replace in place: roll vertically up through the linear mask.
                    next.target += 1;
                    next.text = self.text.clone();
                    next.faces.push((next.target, self.text.clone()));
                    let min_keep = next.target - 2;
                    next.faces.retain(|(p, _)| *p >= min_keep);
                    let _ = next.reel.set([0.0, -((next.target - next.base) as f32) * pitch]);
                }
            }

            let out = (next.faces.clone(), next.target, next.base, next.reel.clone());
            *mem = next;
            store.evict(&self.key);
            out
        });

        let reel_anim = if self.delay > 0.0 {
            Anim::from(ROLL).delay(self.delay)
        } else {
            Anim::from(ROLL)
        };

        let mut strip = el()
            .key(format!("{}.reel", self.key))
            .pin(Some(1.0), Some(0.0), Some(edge_x), None)
            .h(window)
            .frame_motion(Anim::INSTANT)
            .live_offset(reel.smooth_with(reel_anim))
            .pixel_snap_offset(false)
            .transition(Transition::identity());
        if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
            strip = strip.ride_trailing();
        }

        for (p, words) in &faces {
            let is_live = *p == target;
            let face_el = match self.face {
                Some(render) => render(words, is_live),
                None => {
                    let t = text(words.clone()).key("a").font(self.font).color(self.color);
                    row().key("label").w_full().min_w(0.0).h(line).center_y().child(t)
                }
            };
            let face_y = (*p - base) as f32 * pitch + WORD_PAD;
            let face_key = if is_live { format!("{}.live", self.key) } else { format!("{}.f{p}", self.key) };
            // Keep each face at its own natural width (`fw`) even when `slot` shrinks: `slot` owns
            // the trailing `clip_fade_linear` mask, so an outgoing wider face wipes smoothly as
            // `slot` glides narrower instead of snapping to the new target width on frame 0.
            let fw = measure_words(words);
            let face_box = row()
                .key(face_key)
                .absolute(self.lead, face_y)
                .w(fw)
                .h(line)
                .center_y()
                .transition(Transition::none())
                // The live face jumps to its new place with the words; the reel rolls it.
                .instant_changes()
                .child(face_el);
            strip = strip.child(face_box);
        }

        let a11y_label = self.label.unwrap_or(self.text);
        let mut slot = row()
            .key(self.key)
            .role("text")
            .label(a11y_label)
            .w(slot_w)
            .h(window)
            .mt(-WORD_PAD)
            .mb(-WORD_PAD)
            .pl(1.0)
            .ml(-1.0)
            .pr(edge_x)
            .mr(-edge_x)
            .motion(SLIDE)
            .width_leads()
            .animated_changes()
            .clip_fade_linear(0.0, WORD_PAD, edge_x, WORD_PAD)
            .child(strip);

        if self.shrink {
            slot = slot.shrink().min_w(0.0);
        }
        slot
    }
}
