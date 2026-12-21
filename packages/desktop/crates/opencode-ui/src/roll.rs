//! Shared motion grammar for rolling numbers, status drums, thinking headings, and activity
//! labels: vertical linear-masked drums for in-place replacements, horizontal width-leading
//! glides with a trailing linear ramp for length changes.
//!
//! All springs use Kit's Motion.dev `{ visualDuration: 0.30, bounce: 0.0 }`
//! (`Spring::from_motion(0.30, 0.0)` = `Spring::new(0.36, 0.0)`, critically damped, zero bounce).

use std::collections::HashMap;

use rune::Spring;

/// Vertical roll spring for digit wheels, status words, headings, verbs, and nouns:
/// Motion.dev `{ visualDuration: 0.30, bounce: 0.0 }`.
pub const ROLL: Spring = Spring::new(0.36, 0.0);

/// Horizontal glide spring for slot widths, clause glides, and activity rows.
/// Under `El::width_leads`, X runs at `0.78x` (`0.28 s`, Motion `visualDuration: 0.23 s`) so
/// width leads the vertical roll on the same frame.
pub const SLIDE: Spring = Spring::new(0.36, 0.0);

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

/// Entrance hold (seconds) before a newly inserted clause uncovers while its neighbours glide
/// aside to open room.
pub const ENTER_HOLD: f32 = 0.07;

/// Stagger (seconds) when a heading enters on the same frame as `Working -> Thinking`.
pub const HEADING_STAGGER: f32 = 0.03;

/// Crossfade (seconds) when a clause's leading separator swaps in place (`·` <-> `,`).
pub const SEPARATOR_SWAP: f32 = 0.12;

/// Maximum per-thread roll slot entries before 3/4 LRU eviction kicks in.
const MAX_ROLL_SLOTS: usize = 512;

/// Bounded per-thread LRU slot store shared by [`crate::drum::Drum`] and
/// [`crate::inline::InlineSwap`], snapshotting each slot through `rune::memo::snapshot`.
pub(crate) struct RollStore<M> {
    entries: HashMap<String, (u64, M)>,
    tick: u64,
}

impl<M> Default for RollStore<M> {
    fn default() -> Self {
        Self { entries: HashMap::new(), tick: 0 }
    }
}

impl<M: Clone + Default + 'static> RollStore<M> {
    pub(crate) fn remove(&mut self, key: &str) {
        self.entries.remove(key);
    }

    #[inline]
    pub(crate) fn update<R>(&mut self, key: &str, f: impl FnOnce(&mut M) -> R) -> R {
        let mut f = Some(f);
        let mut result = None;
        self.update_inner(key, &mut |next| {
            if let Some(run) = f.take() {
                result = Some(run(next));
            }
        });
        let Some(out) = result else {
            unreachable!("RollStore::update_inner always invokes its closure");
        };
        out
    }

    #[inline(never)]
    fn update_inner(&mut self, key: &str, f: &mut dyn FnMut(&mut M)) {
        self.tick += 1;
        let tick = self.tick;
        let apply = |entry: &mut (u64, M), run: &mut dyn FnMut(&mut M)| {
            entry.0 = tick;
            let previous = rune::memo::snapshot(key, &entry.1);
            let mut next = (*previous).clone();
            run(&mut next);
            entry.1 = next;
        };
        if let Some(entry) = self.entries.get_mut(key) {
            apply(entry, f);
        } else {
            let entry = self
                .entries
                .entry(key.to_owned())
                .or_insert_with(|| (tick, M::default()));
            apply(entry, f);
            self.evict(key);
        }
    }

    fn evict(&mut self, keep: &str) {
        if self.entries.len() <= MAX_ROLL_SLOTS {
            return;
        }
        let mut order: Vec<(u64, String)> = self
            .entries
            .iter()
            .filter(|(k, _)| k.as_str() != keep)
            .map(|(k, (used, _))| (*used, k.clone()))
            .collect();
        order.sort_unstable();
        let target = MAX_ROLL_SLOTS * 3 / 4;
        for (_, k) in order {
            if self.entries.len() <= target {
                break;
            }
            self.entries.remove(&k);
        }
    }
}

/// True when `old` and `new` share a non-empty prefix relation (e.g. `" file"` <-> `" files"`,
/// `" search"` <-> `" searches"`, `"a.rs"` -> `"a.rs, b.rs"`) so the face updates in place
/// and the trailing edge uncovers/covers the added letters instead of rolling the whole word.
pub(crate) fn prefix_related(old: &str, new: &str) -> bool {
    let (a, b) = (old.trim(), new.trim());
    !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a))
}
