//! The Files and review trees' scrolling: each tree's high-water width, its scroller and paging.

use opencode_ui::palette::Pal;
use rune::{col, El, ScrollPos, Tx};
use rustc_hash::FxHashMap;

/// High-water measured width of a virtualized tree's current row set (matching Desktop's
/// `PierreTreeState::widest` in `packages/gui-plugins/src/file/pierre-tree-machine.ts`):
/// because `.virtual_rows` mounts only on-screen rows, a wide row that scrolls out vertically
/// keeps the list's width steady until the visible row set itself changes, so horizontal
/// scrolling never snaps back.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum TreeWidthState {
    #[default]
    Unmeasured,
    Measured { version: u64, widest: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TreeWidthEvent {
    SyncVersion(u64),
    LaidOut { version: u64, list_w: f32, viewport_w: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TreeWidthEffect {
    None,
    Widen,
}

impl TreeWidthState {
    fn step(&mut self, event: TreeWidthEvent) -> TreeWidthEffect {
        match (*self, event) {
            (Self::Measured { version, .. }, TreeWidthEvent::SyncVersion(next)) if version == next => {
                TreeWidthEffect::None
            }
            (_, TreeWidthEvent::SyncVersion(next)) => {
                *self = Self::Measured { version: next, widest: 0.0 };
                TreeWidthEffect::None
            }
            (
                Self::Measured { version, widest },
                TreeWidthEvent::LaidOut { version: v, list_w, viewport_w },
            ) if version == v
                && viewport_w > 0.0
                && list_w > (viewport_w - opencode_ui::scroller::TREE_GUTTER).max(0.0) + 0.5
                && list_w > widest + 0.5 =>
            {
                *self = Self::Measured { version, widest: list_w };
                TreeWidthEffect::Widen
            }
            _ => TreeWidthEffect::None,
        }
    }

    fn min_width(self, version: u64) -> f32 {
        match self {
            Self::Measured { version: v, widest } if v == version => widest,
            _ => 0.0,
        }
    }

    fn bits(self) -> u32 {
        match self {
            Self::Measured { widest, .. } => widest.to_bits(),
            Self::Unmeasured => 0,
        }
    }
}

/// Applies the measured high-water `min_w` for `(key, sid)`'s current visible row set `version`
/// and watches its laid-out width so deeply nested rows that scroll out vertically keep the
/// tree's scrollable width steady (matching `packages/gui-plugins/src/file/pierre-tree.tsx:291-298`).
pub fn attach_tree_width<H: 'static>(key: &str, sid: &str, version: u64, list: El) -> El {
    let slot = scroll_slot(key, sid);
    let min_w = TREE_WIDTHS.with_borrow_mut(|m| {
        let st = m.entry(slot.clone()).or_default();
        st.step(TreeWidthEvent::SyncVersion(version));
        st.min_width(version)
    });
    let list = if min_w > 0.0 { list.min_w(min_w) } else { list };
    let reveal_key = key.to_owned();
    list.on_layout_tx(move |_: &mut H, r, tx| {
        let vp_w = TREE_VIEWPORT_W.with_borrow(|m| m.get(&slot).copied().unwrap_or(0.0));
        let widened = TREE_WIDTHS.with_borrow_mut(|m| {
            let st = m.entry(slot.clone()).or_default();
            st.step(TreeWidthEvent::LaidOut { version, list_w: r[2], viewport_w: vp_w }) == TreeWidthEffect::Widen
        });
        let revealed = flush_tree_reveal(&slot, &reveal_key, tx);
        if widened {
            TREE_WIDTH_GEN.set(TREE_WIDTH_GEN.get().wrapping_add(1));
        } else if !revealed {
            tx.live_only();
        }
    })
}

/// The current high-water width bits for `(key, sid)`, for tree memo and dependency stamps.
pub fn tree_width_bits(key: &str, sid: &str) -> u32 {
    let slot = scroll_slot(key, sid);
    TREE_WIDTHS.with_borrow(|m| m.get(&slot).map_or(0, |st| st.bits()))
}

/// Monotonic generation bumped only when a virtualized tree widens past its previous high-water
/// width, so host surface memos pick up the new `min_w` without rebuilding on normal scrolls.
pub fn tree_width_generation() -> u64 {
    TREE_WIDTH_GEN.get()
}

/// A Pierre tree's scroller keyed `key` with the tree's bars on both axes, in a box that takes
/// the padding a caller gives it: Desktop pads above the scroller
/// (`[data-file-tree-virtualized-root]`'s `padding-block-start: 4px`) and sets `overflow-x: auto`
/// (`packages/gui-plugins/src/file/pierre-tree.tsx:48-50`), so the track starts with the rows and
/// deeply nested trees scroll sideways with a matching horizontal bar. `sid` is the session whose
/// tree it is: [`page_tree`] reads where that tree's scroller is.
pub fn tree_scroll<H: 'static>(p: &Pal, key: &str, sid: &str, rows: El) -> El {
    let watched = scroll_slot(key, sid);
    let vp_slot = watched.clone();
    let unmount_slot = watched.clone();
    let reveal_key = key.to_owned();
    let viewport = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_layout_tx(move |_: &mut H, r, tx| {
            TREE_VIEWPORT_W.with_borrow_mut(|m| {
                let _ = m.insert(vp_slot.clone(), r[2]);
            });
            let revealed = if r[2] > 0.0 && r[3] > 0.0 {
                TREE_MOUNTED.with_borrow_mut(|m| {
                    let _ = m.insert(vp_slot.clone(), true);
                });
                flush_tree_reveal(&vp_slot, &reveal_key, tx)
            } else {
                TREE_MOUNTED.with_borrow_mut(|m| {
                    let _ = m.remove(&vp_slot);
                });
                false
            };
            if !revealed {
                tx.live_only();
            }
        })
        .on_unmount(move |_: &mut H, tx| {
            tx.live_only();
            TREE_MOUNTED.with_borrow_mut(|m| {
                let _ = m.remove(&unmount_slot);
            });
        })
        .on_scroll_offset(move |at: ScrollPos| {
            TREE_SCROLLS.with_borrow_mut(|m| {
                let _ = m.insert(watched.clone(), [at.offset[1], at.viewport[1], at.max[1]]);
            });
        });
    let scroll = opencode_ui::scroller::scroller(key)
        .scroll_xy()
        .bar(opencode_ui::scroller::Bar::Tree { fg: p.muted, bg: p.bg_base })
        .build::<H>(p, viewport, rows);
    col().w_full().grow(1.0).min_h(0.0).child(scroll)
}

// Fx: the slots are this crate's own `{key}\0{sid}` strings (`scroll_slot`), not outside input.
thread_local! {
    /// Each tree scroller's last offset, viewport height and end, by key and session, for
    /// [`page_tree`].
    static TREE_SCROLLS: std::cell::RefCell<FxHashMap<String, [f32; 3]>> = std::cell::RefCell::default();
    /// Each tree scroller's last measured viewport width, by key and session.
    static TREE_VIEWPORT_W: std::cell::RefCell<FxHashMap<String, f32>> = std::cell::RefCell::default();
    /// Each virtualized tree's high-water width state for its current visible row set.
    static TREE_WIDTHS: std::cell::RefCell<FxHashMap<String, TreeWidthState>> = std::cell::RefCell::default();
    /// Bumped whenever any tree widens past its high-water width.
    static TREE_WIDTH_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Tree scrollers currently mounted with a non-empty viewport, by key and session.
    static TREE_MOUNTED: std::cell::RefCell<FxHashMap<String, bool>> = std::cell::RefCell::default();
    /// One-shot pending row reveal `(path, in_tree)` for paths opened outside the tree sidebar.
    static PENDING_REVEALS: std::cell::RefCell<FxHashMap<String, (String, bool)>> = std::cell::RefCell::default();
}

/// Scrolls `path` into view once inside tree `key` for `sid` when `reveal` is true, deferring
/// until the tree is mounted and contains the row; clears any pending reveal when `reveal` is false.
pub(crate) fn sync_tree_reveal(key: &str, sid: &str, path: &str, reveal: bool, in_tree: bool, tx: &mut Tx) {
    let slot = scroll_slot(key, sid);
    if !reveal {
        PENDING_REVEALS.with_borrow_mut(|m| {
            let _ = m.remove(&slot);
        });
        return;
    }
    let mounted = TREE_MOUNTED.with_borrow(|m| m.get(&slot).copied().unwrap_or(false));
    if mounted && in_tree {
        PENDING_REVEALS.with_borrow_mut(|m| {
            let _ = m.remove(&slot);
        });
        tx.scroll_into_view_in(key, format!("ft:{path}"));
    } else {
        PENDING_REVEALS.with_borrow_mut(|m| {
            let _ = m.insert(slot, (path.to_owned(), in_tree));
        });
    }
}

/// Marks a deferred reveal ready once the rebuilt tree contains its target path.
pub(super) fn mark_tree_reveal_ready(key: &str, sid: &str, contains: impl FnOnce(&str) -> bool) {
    let slot = scroll_slot(key, sid);
    PENDING_REVEALS.with_borrow_mut(|m| {
        if let Some((path, ready)) = m.get_mut(&slot) && !*ready && contains(path) {
            *ready = true;
        }
    });
}

fn flush_tree_reveal(slot: &str, key: &str, tx: &mut Tx) -> bool {
    if !TREE_MOUNTED.with_borrow(|m| m.get(slot).copied().unwrap_or(false)) {
        return false;
    }
    let path = PENDING_REVEALS.with_borrow_mut(|m| {
        if m.get(slot).is_some_and(|(_, ready)| *ready) {
            m.remove(slot).map(|(p, _)| p)
        } else {
            None
        }
    });
    let Some(path) = path else {
        return false;
    };
    tx.scroll_into_view_in(key, format!("ft:{path}"));
    true
}

fn scroll_slot(key: &str, sid: &str) -> String {
    format!("{key}\0{sid}")
}

/// Approximate UI-thread heap bytes retained by tree scroll and width TLS maps
/// (`TREE_SCROLLS`, `TREE_VIEWPORT_W`, `TREE_WIDTHS`).
pub fn tree_scroll_tls_bytes() -> usize {
    fn map_bytes<V>(m: &FxHashMap<String, V>) -> usize {
        let table = m
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, V)>() + 1);
        m.keys()
            .fold(table, |acc, k| acc.saturating_add(k.capacity()))
    }
    let scrolls = TREE_SCROLLS.with(|c| c.try_borrow().map_or(0, |m| map_bytes(&m)));
    let viewports = TREE_VIEWPORT_W.with(|c| c.try_borrow().map_or(0, |m| map_bytes(&m)));
    let widths = TREE_WIDTHS.with(|c| c.try_borrow().map_or(0, |m| map_bytes(&m)));
    let mounted = TREE_MOUNTED.with(|c| c.try_borrow().map_or(0, |m| map_bytes(&m)));
    let reveals = PENDING_REVEALS.with(|c| c.try_borrow().map_or(0, |m| {
        m.values().fold(map_bytes(&m), |acc, (p, _)| acc.saturating_add(p.capacity()))
    }));
    scrolls.saturating_add(viewports).saturating_add(widths).saturating_add(mounted).saturating_add(reveals)
}

/// Drops scroll/width entries for closed sessions when memory reclamation runs.
pub(crate) fn retain_tree_state(keep: &impl Fn(&str) -> bool) {
    let retain_key = |slot: &String| slot.rsplit_once('\0').is_none_or(|(_, sid)| keep(sid));
    TREE_SCROLLS.with_borrow_mut(|m| {
        m.retain(|k, _| retain_key(k));
        if m.len().saturating_mul(4) < m.capacity() && m.capacity() > 16 {
            m.shrink_to(m.len().saturating_mul(2));
        }
    });
    TREE_VIEWPORT_W.with_borrow_mut(|m| {
        m.retain(|k, _| retain_key(k));
        if m.len().saturating_mul(4) < m.capacity() && m.capacity() > 16 {
            m.shrink_to(m.len().saturating_mul(2));
        }
    });
    TREE_WIDTHS.with_borrow_mut(|m| {
        m.retain(|k, _| retain_key(k));
        if m.len().saturating_mul(4) < m.capacity() && m.capacity() > 16 {
            m.shrink_to(m.len().saturating_mul(2));
        }
    });
    TREE_MOUNTED.with_borrow_mut(|m| m.retain(|k, _| retain_key(k)));
    PENDING_REVEALS.with_borrow_mut(|m| m.retain(|k, _| retain_key(k)));
}

/// Pages session `sid`'s tree scroller `key` by `pages` as Chromium pages an `overflow: auto` box
/// (Desktop's Pierre tree): 0.875 of its height per page, cut to whole points (Blink
/// `ScrollableArea::PageStep` with `MinFractionToStepWhenPaging`; measured on Desktop: 534 of a
/// 611 pt tree), not Rune's 0.9 `Tx::scroll_page`. The stored offset moves with the page at once,
/// so a second page before the scroller reports again starts from the first one's end.
pub fn page_tree(tx: &mut Tx, key: &str, sid: &str, pages: i32) {
    let slot = scroll_slot(key, sid);
    let target = TREE_SCROLLS.with_borrow_mut(|m| {
        let at = m.get_mut(&slot)?;
        let [offset, height, end] = *at;
        let to = (offset + pages as f32 * (height * 0.875).trunc().max(1.0)).clamp(0.0, end.max(0.0));
        at[0] = to;
        Some(to)
    });
    match target {
        Some(y) => tx.scroll_to_y(key, y),
        None => tx.scroll_page(key, pages),
    }
}
