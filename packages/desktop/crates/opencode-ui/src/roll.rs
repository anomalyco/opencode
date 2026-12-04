//! Shared motion grammar for rolling numbers, status drums, thinking headings, and activity
//! labels: vertical linear-masked drums for in-place replacements, horizontal width-leading
//! glides with a trailing linear ramp for length changes.
//!
//! All springs use Kit's Motion.dev `{ visualDuration: 0.30, bounce: 0.0 }`
//! (`Spring::from_motion(0.30, 0.0)` = `Spring::new(0.36, 0.0)`, critically damped, zero bounce).

use rune::Spring;

/// Vertical roll spring for digit wheels, status words, headings, verbs, and nouns:
/// Motion.dev `{ visualDuration: 0.30, bounce: 0.0 }`.
pub const ROLL: Spring = Spring::new(0.36, 0.0);

/// Horizontal glide spring for slot widths, clause glides, and activity rows.
/// Under `El::width_leads`, X runs at `0.78x` (`0.28 s`, Motion `visualDuration: 0.23 s`) so
/// width leads the vertical roll on the same frame.
pub const SLIDE: Spring = Spring::new(0.36, 0.0);

/// Clause reveal wipe spring, matched to `SLIDE` under `width_leads`.
pub const WIPE: Spring = Spring::new(0.36 * 0.78, 0.0);

/// The feather above and below a word drum's 16 pt line box: rolling words fade out through the
/// top and in from the bottom over this many points, as web's `TextReveal` does
/// (`packages/ui/src/components/text-reveal.css`, `--text-reveal-edge: 17%` of a 300% mask on
/// a 20 px line, about 10 px; here scaled to the 16 pt line). The `clip_fade_linear` ramp lives
/// entirely in this pad, so resting ascenders and descenders stay fully opaque. At 3 pt the ramp
/// sat above the glyphs and the roll read as a hard cut.
pub const WORD_PAD: f32 = 8.0;

/// Trailing horizontal linear ramp in padding (`pr(EDGE_X).mr(-EDGE_X)`), so resting text never
/// sits inside the fade zone while shrinking or growing text wipes cleanly at the trailing edge.
pub const EDGE_X: f32 = 12.0;

/// Leading-edge reveal feather for newly inserted activity clauses (matches the 6 pt clause gap).
pub const WIPE_FEATHER: f32 = 6.0;

/// Entrance hold (seconds) before a newly inserted clause uncovers while its neighbours glide
/// aside to open room.
pub const ENTER_HOLD: f32 = 0.07;

/// Stagger (seconds) when a heading enters on the same frame as `Working -> Thinking`.
pub const HEADING_STAGGER: f32 = 0.03;

/// Crossfade (seconds) when a clause's leading separator swaps in place (`·` <-> `,`).
pub const SEPARATOR_SWAP: f32 = 0.12;
