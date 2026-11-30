//! Live thought summary heading extraction and reveal animation beside "Thinking".
//!
//! Matches Desktop's `reasoningHeading` (`packages/session-ui/src/timeline/projection.ts`) and
//! `TextReveal` (`packages/ui/src/components/text-reveal.tsx`): while a thought streams shut,
//! the trigger shows the latest completed heading (`**Heading**`, `# Heading`, `<h2>Heading</h2>`,
//! or setext fallback) beside shimmering "Thinking" and animates each new heading smoothly in
//! on `Live` tracks so server-driven streaming updates animate even on `Commit::Unprompted`.

use std::cell::RefCell;
use std::time::Duration;

use rune::{Anim, Curve, Easing, El, Live, Spring, el, text};

use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::UI;

use super::{LINE, width};

/// Outgoing heading fades out quickly while drifting downward, then the incoming heading drops
/// into place from above through a soft top/bottom clip edge.
const HEADING_OUT: f32 = 0.12;
const HEADING_IN: f32 = 0.22;
const HEADING_IN_HOLD: Duration = Duration::from_millis(40);
const HEADING_SETTLE: f64 = 0.30;
const HEADING_TRAVEL: f32 = 8.0;
const HEADING_SPRING: Spring = Spring::new(0.26, 0.0);
/// Bounded per-row animation slots so split panes can animate simultaneously without colliding.
const MAX_SLOTS: usize = 4;

/// Tracks animated thought-summary heading transitions keyed by thought disclosure key.
#[derive(Default)]
pub struct HeadingReveal {
    slots: RefCell<Vec<Slot>>,
}

struct Slot {
    key: String,
    current: String,
    outgoing: Option<String>,
    started: Option<f64>,
    in_opacity: Live<f32>,
    in_offset: Live<[f32; 2]>,
    out_opacity: Live<f32>,
    out_offset: Live<[f32; 2]>,
}

/// Snapshot and live bindings returned for one build of a thought row's heading slot.
pub struct HeadingFrame {
    pub current: String,
    pub outgoing: Option<String>,
    pub in_opacity: rune::live::Binding<f32>,
    pub in_offset: rune::live::Binding<[f32; 2]>,
    pub out_opacity: rune::live::Binding<f32>,
    pub out_offset: rune::live::Binding<[f32; 2]>,
}

impl Slot {
    fn new(key: &str, heading: &str) -> Self {
        Self {
            key: key.to_owned(),
            current: heading.to_owned(),
            outgoing: None,
            started: None,
            in_opacity: Live::new(1.0),
            in_offset: Live::new([0.0, 0.0]),
            out_opacity: Live::new(0.0),
            out_offset: Live::new([0.0, 0.0]),
        }
    }

    fn snap(&mut self, heading: &str) {
        self.current.clear();
        self.current.push_str(heading);
        self.outgoing = None;
        self.started = None;
        let _ = self.in_opacity.snap(1.0);
        let _ = self.in_offset.snap([0.0, 0.0]);
        let _ = self.out_opacity.snap(0.0);
        let _ = self.out_offset.snap([0.0, 0.0]);
    }

    fn frame(&self) -> HeadingFrame {
        HeadingFrame {
            current: self.current.clone(),
            outgoing: self.outgoing.clone(),
            in_opacity: self.in_opacity.smooth_with(Anim::INSTANT).rest_with(Curve::tween(HEADING_IN, Easing::EASE_OUT)),
            in_offset: self.in_offset.smooth_with(Anim::INSTANT).rest_with(HEADING_SPRING),
            out_opacity: self.out_opacity.smooth_with(Anim::INSTANT).rest_with(Curve::ease_in_out(HEADING_OUT)),
            out_offset: self.out_offset.smooth_with(Anim::INSTANT).rest_with(HEADING_SPRING),
        }
    }
}

impl HeadingReveal {
    /// Records `heading` for thought row `key` at `now` on the app clock, pulsing `Live`
    /// tracks when a new heading arrives unless `reduced` motion is active.
    pub fn show(&self, key: &str, heading: &str, now: f64, reduced: bool) -> HeadingFrame {
        let mut slots = self.slots.borrow_mut();
        if let Some(pos) = slots.iter().position(|slot| slot.key == key) {
            let slot = &mut slots[pos];
            if reduced {
                slot.snap(heading);
            } else if slot.current != heading {
                if heading.is_empty() {
                    slot.snap("");
                } else if slot.current.is_empty() {
                    // First heading arriving on a streaming thought: drop and fade smoothly in.
                    slot.current.push_str(heading);
                    slot.outgoing = None;
                    slot.started = Some(now);
                    let _ = slot.in_opacity.pulse(0.0, 1.0, Duration::ZERO);
                    let _ = slot.in_offset.pulse([0.0, -HEADING_TRAVEL], [0.0, 0.0], Duration::ZERO);
                    let _ = slot.out_opacity.snap(0.0);
                    let _ = slot.out_offset.snap([0.0, 0.0]);
                } else if slot.outgoing.is_some()
                    && slot.started.is_some_and(|t0| now - t0 < HEADING_IN_HOLD.as_secs_f64())
                {
                    slot.current.clear();
                    slot.current.push_str(heading);
                } else {
                    let (alpha, y0) = match slot.outgoing.as_ref().and(slot.started) {
                        Some(t0) => {
                            let dt = (now - t0).max(0.0) as f32;
                            let t = ((dt - HEADING_IN_HOLD.as_secs_f32()) / HEADING_IN).clamp(0.0, 1.0);
                            (Easing::EASE_OUT.eval(t), HEADING_SPRING.sample(-HEADING_TRAVEL, 0.0, 0.0, dt).0)
                        }
                        None => (1.0, 0.0),
                    };
                    slot.outgoing = Some(std::mem::replace(&mut slot.current, heading.to_owned()));
                    slot.started = Some(now);
                    let _ = slot.in_opacity.pulse(0.0, 1.0, HEADING_IN_HOLD);
                    let _ = slot.in_offset.pulse([0.0, -HEADING_TRAVEL], [0.0, 0.0], Duration::ZERO);
                    let _ = slot.out_opacity.pulse(alpha, 0.0, Duration::ZERO);
                    let _ = slot.out_offset.pulse([0.0, y0], [0.0, HEADING_TRAVEL], Duration::ZERO);
                }
            }
            return slot.frame();
        }
        if slots.len() >= MAX_SLOTS {
            let evict = slots.iter().position(|slot| slot.outgoing.is_none()).unwrap_or(0);
            slots.remove(evict);
        }
        let slot = Slot::new(key, heading);
        let frame = slot.frame();
        slots.push(slot);
        frame
    }

    pub(super) fn leaving_until(&self) -> Option<f64> {
        self.slots
            .borrow()
            .iter()
            .filter_map(|slot| slot.outgoing.as_ref().and(slot.started).map(|t0| t0 + HEADING_SETTLE))
            .reduce(f64::min)
    }

    pub(super) fn settle(&mut self, now: f64) -> bool {
        let mut settled = false;
        for slot in self.slots.get_mut() {
            if slot.started.is_some_and(|t0| now >= t0 + HEADING_SETTLE) {
                if slot.outgoing.take().is_some() {
                    settled = true;
                }
                slot.started = None;
            }
        }
        settled
    }
}

/// Renders the animated thought-summary heading beside shimmering "Thinking": sizes to the
/// heading's natural width while short (keeping the chevron right after it) and shrinks with a
/// trailing fade when wider than the trigger row.
pub fn heading_row<S: TimelineHost>(s: &S, p: &Pal, key: &str, heading: &str) -> El {
    let f = s.working_state().fades.heading.show(key, heading, s.clock(), s.reduced_motion());
    let pad = 4.0;
    let slot_w = width(&f.current).max(f.outgoing.as_deref().map_or(0.0, width));
    let prev = f.outgoing.unwrap_or_default();
    let out = rune::row()
        .key("out")
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .h(LINE)
        .center_y()
        .child(text(prev).key("a").font(UI).color(p.muted).shrink().min_w(0.0).truncate_fade())
        .live_offset(f.out_offset)
        .live_opacity(f.out_opacity);
    let incoming = rune::row()
        .key("in")
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .h(LINE)
        .center_y()
        .child(text(f.current).key("a").font(UI).color(p.muted).shrink().min_w(0.0).truncate_fade())
        .live_offset(f.in_offset)
        .live_opacity(f.in_opacity);
    let inner = el().key("slot").w_full().min_w(0.0).h(LINE).child(out).child(incoming);
    rune::row()
        .key("heading")
        .w(slot_w)
        .width_leads()
        .shrink()
        .min_w(0.0)
        .h(LINE + 2.0 * pad)
        .py(pad)
        .mt(-pad)
        .mb(-pad)
        .clip_fade(0.0, pad, 0.0, pad)
        .motion(HEADING_SPRING)
        .child(inner)
}

/// Extracts the latest completed heading from a streaming reasoning body, matching Desktop's
/// `reasoningHeading` (`packages/session-ui/src/timeline/projection.ts`): picks the latest by
/// position among HTML `<h1..6>`, ATX `#` headings, and standalone bold lines (`**...**` or
/// `__...__`), falling back to the last setext heading (`===` / `---`). Partial/unclosed bold
/// headings still streaming at the tail are ignored so the previous heading stays visible.
pub fn reasoning_heading(src: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    let mut setext: Option<String> = None;
    let mut consider = |index: usize, candidate: String| {
        if !candidate.is_empty() && best.as_ref().is_none_or(|(at, _)| index >= *at) {
            best = Some((index, candidate));
        }
    };

    if src.contains('<')
        && let Some((idx, val)) = last_html_heading(src)
    {
        consider(idx, val);
    }

    let bytes = src.as_bytes();
    let mut pos = 0;
    let mut prev_line: Option<&str> = None;
    while pos <= bytes.len() {
        let line_start = pos;
        let mut line_end = pos;
        while line_end < bytes.len() && bytes[line_end] != b'\n' && bytes[line_end] != b'\r' {
            line_end += 1;
        }
        let line = &src[line_start..line_end];

        if let Some(atx) = parse_atx_heading(line) {
            consider(line_start, clean_heading(atx));
        }
        if let Some(strong) = parse_strong_heading(line) {
            consider(line_start, clean_heading(strong));
        }
        if let Some(prev) = prev_line
            && !prev.is_empty()
            && is_setext_underline(line)
        {
            let cleaned = clean_heading(prev);
            if !cleaned.is_empty() {
                setext = Some(cleaned);
            }
        }

        prev_line = Some(line);
        if line_end >= bytes.len() {
            break;
        }
        pos = if bytes[line_end] == b'\r' && bytes.get(line_end + 1) == Some(&b'\n') {
            line_end + 2
        } else {
            line_end + 1
        };
    }

    best.map(|(_, value)| value).or(setext)
}

fn parse_atx_heading(line: &str) -> Option<&str> {
    let mut indent = 0usize;
    let mut offset = 0usize;
    for ch in line.chars() {
        if ch.is_whitespace() && indent < 3 {
            indent += 1;
            offset += ch.len_utf8();
        } else {
            break;
        }
    }
    let rest = &line[offset..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &rest[hashes..];
    let first = *after.as_bytes().first()?;
    if first != b' ' && first != b'\t' {
        return None;
    }
    let content = after.trim_start_matches([' ', '\t']);
    let trimmed = content.trim_end_matches([' ', '\t']);
    if trimmed.is_empty() {
        return None;
    }
    let without_hashes = trimmed.trim_end_matches('#');
    let result = if without_hashes.len() < trimmed.len() && without_hashes.ends_with([' ', '\t']) {
        without_hashes.trim_end_matches([' ', '\t'])
    } else {
        trimmed
    };
    (!result.is_empty()).then_some(result)
}

fn parse_strong_heading(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if let Some(inner) = trimmed.strip_prefix("**").and_then(|s| s.strip_suffix("**"))
        && !inner.is_empty()
        && !inner.contains("**")
    {
        return Some(inner);
    }
    if let Some(inner) = trimmed.strip_prefix("__").and_then(|s| s.strip_suffix("__"))
        && !inner.is_empty()
        && !inner.contains("__")
    {
        return Some(inner);
    }
    None
}

fn is_setext_underline(line: &str) -> bool {
    let trimmed = line.trim_end();
    !trimmed.is_empty() && (trimmed.bytes().all(|b| b == b'=') || trimmed.bytes().all(|b| b == b'-'))
}

fn last_html_heading(src: &str) -> Option<(usize, String)> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut best: Option<(usize, String)> = None;
    while i + 3 < bytes.len() {
        if bytes[i] == b'<'
            && matches!(bytes[i + 1], b'h' | b'H')
            && (b'1'..=b'6').contains(&bytes[i + 2])
            && !bytes.get(i + 3).is_some_and(u8::is_ascii_alphanumeric)
        {
            let Some(open_end_rel) = src[i + 3..].find('>') else { break };
            let inner_start = i + 3 + open_end_rel + 1;
            if let Some((inner_end, after_close)) = find_closing_h_tag(src, inner_start) {
                let stripped = strip_html_tags(&src[inner_start..inner_end]);
                let cleaned = clean_heading(&stripped);
                if !cleaned.is_empty() {
                    best = Some((i, cleaned));
                }
                i = after_close;
                continue;
            }
        }
        i += 1;
    }
    best
}

fn find_closing_h_tag(src: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    let mut j = from;
    while j + 4 < bytes.len() {
        if bytes[j] == b'<'
            && bytes[j + 1] == b'/'
            && matches!(bytes[j + 2], b'h' | b'H')
            && (b'1'..=b'6').contains(&bytes[j + 3])
            && bytes[j + 4] == b'>'
        {
            return Some((j, j + 5));
        }
        j += 1;
    }
    None
}

fn strip_html_tags(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_tag = false;
    for ch in src.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn clean_heading(raw: &str) -> String {
    let no_code = strip_inline_code(raw);
    let no_links = strip_markdown_links(&no_code);
    let mut out = String::with_capacity(no_links.len());
    let mut space = false;
    for ch in no_links.chars() {
        if matches!(ch, '*' | '_' | '~') {
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() {
                space = true;
            }
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(ch);
    }
    out
}

fn strip_inline_code(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(start) = rest.find('`') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('`')
            && end > 0
        {
            out.push_str(&after[..end]);
            rest = &after[end + 1..];
        } else {
            out.push('`');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn strip_markdown_links(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find(']')
            && close > 0
            && after_open[close + 1..].starts_with('(')
            && let Some(paren_end) = after_open[close + 2..].find(')')
        {
            out.push_str(&after_open[..close]);
            rest = &after_open[close + 2 + paren_end + 1..];
        } else {
            out.push('[');
            rest = after_open;
        }
    }
    out.push_str(rest);
    out
}
