//! Linear-masked vertical word drum: new text rises from below, old text exits through the
//! top, both at 100% opacity, feathered by a `clip_fade_linear` window whose vertical ramps
//! live in `WORD_PAD` (8 pt above and below the line box) and whose trailing horizontal ramp
//! lives in `EDGE_X` (12 pt trailing padding). Faces sit one line plus one pad apart, so the
//! face before rests just past the top ramp's clear end and the next just past the bottom's.
//!
//! Each face keeps its own stable key (`{key}.f{p}`) for its full lifetime: the outgoing face
//! stays mounted in place while rolling out through the top fade mask, and the incoming face
//! mounts cleanly below the bottom mask without teleporting an existing key across `+pitch`.
//!
//! Width springs directly to the new text's width on the same frame the reel starts rolling
//! (`SLIDE` + `width_leads`). The reel runs on an interruptible `Live<[f32; 2]>` track so
//! server-driven updates animate smoothly even on `Commit::Unprompted` and carry velocity when
//! interrupted mid-flight.

use std::cell::RefCell;

use rune::{Anim, AnimExt as _, Color, El, Live, TextStyle, Transition, el, row, text};

use crate::roll::{EDGE_X, ROLL, RollStore, SLIDE, WORD_PAD, prefix_related};
use crate::virtual_key::{format_u64, with_prefixed_key, with_stack_key_parts};

const MAX_RETAINED_CAP: usize = 512;

fn trim_slot_str(buf: &mut String) {
    if buf.capacity() > MAX_RETAINED_CAP && buf.len() < MAX_RETAINED_CAP / 4 {
        buf.shrink_to(MAX_RETAINED_CAP / 4);
    }
}

#[derive(Clone)]
struct Memory {
    faces: Vec<(i64, String)>,
    target: i64,
    base: i64,
    text: String,
    reel: Live<[f32; 2]>,
    seen: bool,
}

impl Default for Memory {
    fn default() -> Self {
        Self { faces: Vec::new(), target: 0, base: 0, text: String::new(), reel: Live::new([0.0, 0.0]), seen: false }
    }
}

thread_local! {
    static DRUMS: RefCell<RollStore<Memory>> = RefCell::new(RollStore::default());
}

/// A hidden lane has finished fading out. Its next label should start
/// with a fresh face, rather than roll from the last visible word.
pub fn forget(key: &str) {
    DRUMS.with(|cell| cell.borrow_mut().remove(key));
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
    pad_y: f32,
    edge_x: f32,
    delay: f32,
    extend: bool,
    shrink: bool,
    reduced: bool,
    face: Option<FaceFn<'a>>,
    measure: Option<MeasureFn<'a>>,
}

impl<'a> Drum<'a> {
    #[inline]
    pub fn new(key: impl Into<String>, text: impl Into<String>, font: TextStyle, color: Color) -> Self {
        Self::new_inner(key.into(), text.into(), font, color)
    }

    #[inline(never)]
    fn new_inner(key: String, text: String, font: TextStyle, color: Color) -> Self {
        Self {
            key,
            text,
            label: None,
            font,
            color,
            lead: 0.0,
            pad_y: WORD_PAD,
            edge_x: EDGE_X,
            delay: 0.0,
            extend: false,
            shrink: false,
            reduced: false,
            face: None,
            measure: None,
        }
    }

    /// Vertical linear-fade ramp height above and below the line box in points (defaults to
    /// `WORD_PAD`; pass `6.0` inside 28 pt triggers so the 28 pt window sits flush inside the
    /// trigger's opaque background with zero top clipping or bottom bleed).
    pub fn pad_y(mut self, px: f32) -> Self {
        self.pad_y = px.max(0.0);
        self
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
            forget(&self.key);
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
            // On native, `slot` exposes the single `Role::Label` name/value; hide the inner face
            // so screen readers do not double-read it. On `wasm32`, the DOM mirror skips unbacked
            // `role("text")` wrappers and reads the inner text leaf directly.
            let face_el = if cfg!(not(target_arch = "wasm32")) { face_el.a11y_hidden() } else { face_el };
            let mut slot = apply_a11y(row().key(self.key), a11y_label)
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
        let pad_y = self.pad_y;
        let window = line + 2.0 * pad_y;
        let pitch = line + pad_y;
        let edge_x = self.edge_x;
        let text_w = measure_words(&self.text);
        let content_w = if self.text.is_empty() { 0.0 } else { self.lead + text_w };
        // Rune uses border-box sizing: include pl(1) + pr(edge_x) in the box width so
        // ml(-1) + mr(-edge_x) yield an exact layout advance of `content_w` and the trailing
        // linear fade ramp sits 100% outside settled text.
        let slot_w = content_w + 1.0 + edge_x;

        let reel_anim = if self.delay > 0.0 {
            Anim::from(ROLL).delay(self.delay)
        } else {
            Anim::from(ROLL)
        };
        let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;

        let append_faces = |mut strip: El, faces: &[(i64, String)], target: i64, base: i64| -> El {
            for (p, words) in faces {
                let is_live = *p == target;
                let face_el = match self.face {
                    Some(render) => render(words, is_live),
                    None => {
                        let t = text(words.as_str()).key("a").font(self.font).color(self.color);
                        row().key("label").w_full().min_w(0.0).h(line).center_y().child(t)
                    }
                };
                let face_y = (*p - base) as f32 * pitch + pad_y;
                let mut face_buf = [0u8; 20];
                let sep = if *p < 0 { ".f-" } else { ".f" };
                let face_row = with_stack_key_parts(
                    &[self.key.as_str(), sep, format_u64((*p).unsigned_abs(), &mut face_buf)],
                    |k| row().key(k),
                );
                // Keep each face at its own natural width (`fw`) even when `slot` shrinks: `slot` owns
                // the trailing `clip_fade_linear` mask, so an outgoing wider face wipes smoothly as
                // `slot` glides narrower instead of snapping to the new target width on frame 0.
                let fw = measure_words(words);
                let mut face_box = face_row
                    .absolute(self.lead, face_y)
                    .w(fw)
                    .h(line)
                    .center_y()
                    .transition(Transition::none())
                    // Faces stay pinned to their reel slot while the reel rolls them and the slot glides width.
                    .instant_changes()
                    .child(face_el);
                if !is_live {
                    face_box = face_box.a11y_hidden();
                }
                strip = strip.child(face_box);
            }
            strip
        };

        // Build faces in place only when no caller-supplied `face`/`measure` callback is set,
        // keeping `DRUMS` unborrowed while custom callbacks run so they may re-enter safely.
        let inline_faces = self.face.is_none() && self.measure.is_none();
        let (strip, deferred) = DRUMS.with_borrow_mut(|store| {
            store.update(&self.key, |next| {
                if !next.seen {
                    next.seen = true;
                    next.target = 0;
                    next.base = 0;
                    next.text.clone_from(&self.text);
                    next.faces = vec![(0, self.text.clone())];
                    let _ = next.reel.snap([0.0, 0.0]);
                } else if next.text != self.text {
                    if self.extend && prefix_related(&next.text, &self.text) {
                        // Prefix-related change: update current face in place, width glides smoothly.
                        next.text.clone_from(&self.text);
                        if let Some(last) = next.faces.iter_mut().find(|(p, _)| *p == next.target) {
                            last.1.clone_from(&self.text);
                            trim_slot_str(&mut last.1);
                        } else {
                            next.faces.push((next.target, self.text.clone()));
                        }
                    } else {
                        // Replace in place: roll vertically up through the linear mask.
                        next.target += 1;
                        next.text.clone_from(&self.text);
                        next.faces.push((next.target, self.text.clone()));
                        let min_keep = next.target - 2;
                        next.faces.retain(|(p, _)| *p >= min_keep);
                        let _ = next.reel.set([0.0, -((next.target - next.base) as f32) * pitch]);
                    }
                    trim_slot_str(&mut next.text);
                }

                let mut strip = with_prefixed_key(&self.key, ".reel", |k| el().key(k))
                    .pin(Some(1.0), Some(0.0), Some(edge_x), None)
                    .h(window)
                    .frame_motion(Anim::INSTANT)
                    .live_offset(next.reel.smooth_with(reel_anim))
                    .pixel_snap_offset(false)
                    .transition(Transition::identity());
                if rtl {
                    strip = strip.ride_trailing();
                }

                if inline_faces {
                    (append_faces(strip, &next.faces, next.target, next.base), None)
                } else {
                    (strip, Some((next.faces.clone(), next.target, next.base)))
                }
            })
        });
        let strip = match deferred {
            Some((faces, target, base)) => append_faces(strip, &faces, target, base),
            None => strip,
        };
        let strip = if cfg!(not(target_arch = "wasm32")) { strip.a11y_hidden() } else { strip };

        let a11y_label = self.label.unwrap_or(self.text);
        let mut slot = apply_a11y(row().key(self.key), a11y_label)
            .w(slot_w)
            .h(window)
            .mt(-pad_y)
            .mb(-pad_y)
            .pl(1.0)
            .ml(-1.0)
            .pr(edge_x)
            .mr(-edge_x)
            .motion(SLIDE)
            .width_leads()
            .animated_changes()
            .clip_fade_linear(0.0, pad_y, edge_x, pad_y)
            .child(strip);

        if self.shrink {
            slot = slot.shrink().min_w(0.0);
        } else {
            // Non-shrinkable vertical drums never overflow horizontally at rest; gate soft fade
            // ramps on active face motion so resting drums stay on a hard clip without a layer,
            // while shrinkable headings keep horizontal fade active at rest.
            slot = slot.clip_fade_while_moving();
        }
        slot
    }
}

pub(crate) fn apply_a11y(slot: El, label: String) -> El {
    if label.trim().is_empty() {
        slot.a11y_hidden()
    } else {
        // `"text"` maps to AccessKit `Role::Label`, whose `label_comes_from_value()` makes
        // Windows UIA read `value` rather than `label`; set both so UIA exposes the text cleanly
        // while macOS/iOS/dump/web still receive `label` (iOS and dump deduplicate matching values).
        slot.role("text").label(label.clone()).a11y_value(label)
    }
}
