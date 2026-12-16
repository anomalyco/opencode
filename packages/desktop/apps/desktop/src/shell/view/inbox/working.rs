//! The Inbox's pinned Working shelf (virtualized past six rows) and its isolated 1 Hz working-age
//! `RetainedRegion` cache (`inbox.tsx`).

use super::*;

/// Maximum Working-shelf rows rendered eagerly before switching to `virtual_rows_key_with`.
const VIRTUAL_THRESHOLD: usize = 6;

/// Visible row count inside the Working shelf for `order` and `expanded` without allocating.
pub(super) fn shown_len(order: &Order, expanded: bool) -> usize {
    if expanded {
        order.group(Group::Working).len()
    } else {
        usize::from(order.selected_working.is_some())
    }
}

/// 8 pt-quantized Working-shelf `max_h` bucket (`0` when height is unset or the shelf fits within
/// 40% of the inbox height without clipping).
pub(super) fn shelf_bucket(height: f32, count: usize) -> u16 {
    if !height.is_finite() || height <= 0.0 {
        return 0;
    }
    let raw = ((height * 0.4) / 8.0).round().clamp(1.0, f32::from(u16::MAX)) as u16;
    let cap = f32::from(raw) * 8.0;
    // 7 pt top padding + 24 pt header (+ 8 pt gap + 54 pt cards with 2 pt gaps).
    let natural = if count == 0 {
        31.0
    } else {
        39.0 + count as f32 * CARD_H + count.saturating_sub(1) as f32 * 2.0
    };
    if natural > cap { raw } else { 0 }
}

/// A plain `overflow-y-auto` area, with `scrollbar.css`'s bar in the gutter it takes while it overflows.
fn scroller(p: &Pal, key: &str, content: El) -> El {
    session_view::scroller::scroller(key).build::<App>(p, col().w_full().shrink().min_h(0.0), content)
}

/// Working sessions, in a shelf pinned below the list: at most 40% of the inbox, behind a
/// full-bleed hairline. Collapsed, still shows the selected working session (`opencode#66500`).
pub(super) fn working(s: &App, p: &Pal, order: &Rc<Order>, inset: (f32, f32)) -> El {
    let ui = s.kernel.slots.untracked(&crate::restore::RESTORE).inbox;
    let open = ui.working_expanded;
    let shown = order.shows(Group::Working, Folds::from(ui));
    let mut shelf = col()
        .key("inbox-working").role("group").label_static(t!("sidebar.inbox.section.working"))
        .w_full().gap(8.0).pt(7.0)
        .on_secondary_press(|s: &mut App, press: rune::PointerPress, tx: &mut Tx| open_working_menu(s, press, tx))
        // From 1pt into the sidebar to 1pt short of the panel, past the 8pt gutter (`--sidebar-divider-bleed`).
        .child(el().key("inbox-working-rule").pin(Some(1.0 - inset.0), Some(0.0), Some(1.0 - inset.1 - 8.0), None).h(1.0).fill(p.border_muted))
        .child(working_header(s, p, order, open));
    let inbox = s.sidebar_inbox.state_untracked();
    let bucket = shelf_bucket(inbox.height.get(), shown.len());
    inbox.shelf_max_bucket.set(bucket);
    if bucket > 0 { shelf = shelf.max_h(f32::from(bucket) * 8.0); }
    if !shown.is_empty() {
        let reduced_motion = *s.appearance_state.reduced_motion;
        let base = col().key("content").w_full().gap(2.0).growth(rune::GrowthSpec::default());
        let rows = if shown.len() > VIRTUAL_THRESHOLD {
            let count = shown.len();
            let shown: Rc<[usize]> = Rc::from(shown);
            let (key_shown, built_shown) = (Rc::clone(&shown), shown);
            let (key_order, built_order) = (Rc::clone(order), Rc::clone(order));
            let pal = *p;
            base.virtual_rows_key_with(
                count,
                CARD_H + 2.0,
                move |_: &App, i, emit| emit(&key_order.rows[key_shown[i]].key),
                move |s: &App, i| {
                    let at = built_shown[i];
                    let entry = { let _paused = rune::tracked::Paused::new(); s.inbox_entry_of(&built_order.rows[at].server, &built_order.rows[at].id) };
                    match entry {
                        Some(e) => card(s, &pal, &e, true, Group::Working, "", None, Some(reduced_motion)),
                        None => el().key(built_order.rows[at].key.clone()).h(CARD_H),
                    }
                },
            )
            .virtual_rows_version((order.generation, reduced_motion))
            .virtual_overscan(0.5, 0.25)
        } else {
            base.children(shown.into_iter().filter_map(|at| { let _paused = rune::tracked::Paused::new(); s.inbox_entry_of(&order.rows[at].server, &order.rows[at].id) }).map(|e| card(s, p, &e, true, Group::Working, "", None, Some(reduced_motion))))
        };
        shelf = shelf.child(scroller(p, "inbox-working-rows", rows));
    }
    shelf
}

/// Hard upper bound on per-window working-age retained regions.
const MAX_AGE_REGIONS: usize = 128;

#[derive(Default)]
struct AgeRegionsInner {
    pass: u64,
    /// Per-placement (`0 = list`, `1 = shelf`) retained working-age leaves keyed by session id.
    entries: [rustc_hash::FxHashMap<String, (rune::RetainedRegion, u64)>; 2],
}

impl AgeRegionsInner {
    fn len(&self) -> usize { self.entries[0].len() + self.entries[1].len() }

    fn prune_unmounted(&mut self, max_age: u64) {
        let pass = self.pass;
        for map in &mut self.entries {
            map.retain(|_, (r, seen)| r.is_mounted() || pass.wrapping_sub(*seen) <= max_age);
        }
    }

    fn enforce_cap(&mut self, max_len: usize) {
        if self.len() <= max_len { return; }
        self.prune_unmounted(0);
        let pass = self.pass;
        while self.len() > max_len {
            let victim = self
                .entries
                .iter()
                .enumerate()
                .flat_map(move |(slot, map)| {
                    map.iter()
                        .filter(move |(_, (_, seen))| *seen != pass)
                        .map(move |(k, (r, seen))| (r.is_mounted(), *seen, slot, k))
                })
                .min_by_key(|&(mounted, seen, _, _)| (mounted, seen))
                .map(|(_, _, slot, k)| (slot, k.clone()));
            let Some((slot, key)) = victim else { break };
            self.entries[slot].remove(&key);
        }
    }
}

/// Per-window working-age [`rune::RetainedRegion`] cache in [`opencode_kernel::StateSlots`] so
/// closed windows release their entries automatically.
#[derive(Default)]
pub(crate) struct AgeRegions(std::cell::RefCell<AgeRegionsInner>);

impl AgeRegions {
    /// Sweeps unmounted working-age regions and shrinks slack table capacity during reclaim.
    pub(crate) fn trim(&self) {
        let Ok(mut state) = self.0.try_borrow_mut() else { return };
        for map in &mut state.entries {
            map.retain(|_, (region, _)| region.is_mounted());
            map.shrink_to_fit();
        }
    }

    /// Owned heap bytes retained by this window's working-age region cache.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let Ok(state) = self.0.try_borrow() else { return 0 };
        state.entries.iter().fold(0usize, |acc, map| {
            let table = map.capacity().saturating_mul(size_of::<String>() + size_of::<(rune::RetainedRegion, u64)>() + 1);
            let keys = map.keys().fold(0usize, |kacc, k| kacc.saturating_add(k.capacity()));
            acc.saturating_add(table).saturating_add(keys)
        })
    }
}

/// Static slot handle registering per-window [`AgeRegions`] in `kernel::build`.
pub(crate) static AGE_REGIONS: opencode_kernel::Slot<AgeRegions> = opencode_kernel::Slot::new();

/// Advances the per-pass generation, sweeps unmounted handles every pass, and enforces `<= 128`.
pub(super) fn begin_age_region_pass(s: &App) {
    let Some(slot) = s.kernel.slots.try_untracked(&AGE_REGIONS) else { return };
    let mut state = slot.0.borrow_mut();
    state.pass = state.pass.wrapping_add(1);
    state.prune_unmounted(1);
    state.enforce_cap(MAX_AGE_REGIONS);
}

fn working_age_now(s: &App, since: i64) -> i64 {
    if (*s.now_ms).saturating_sub(since) >= 60_000 {
        s.now_minute_ms().max(since.saturating_add(60_000))
    } else {
        s.now_second_ms()
    }
}

/// Isolated 1 Hz working-age leaf (`< 60 s`) backed by a per-window `RetainedRegion` so reading
/// `NOW_SECOND` never propagates into `card`, `"sidebar-list"`, or `"sidebar-contents"`. Disarms
/// its 1 Hz subscription right at the exact 60-second boundary without jumping backwards.
pub(super) fn working_age_leaf(s: &App, in_shelf: bool, key: &str, since: i64, faint: Color, locale: &'static str) -> El {
    let fallback = || {
        let now = working_age_now(s, since);
        el().key(format!("age-{key}")).child(text(age(InboxStatus::Working, Some(since), now).unwrap_or_default()).font(AGE).color(faint))
    };
    let Some(slot) = s.kernel.slots.try_untracked(&AGE_REGIONS) else { return fallback() };
    let mut state = slot.0.borrow_mut();
    let (pass, bucket) = (state.pass, usize::from(in_shelf));
    let build = |region: &rune::RetainedRegion| {
        el().key(format!("age-{key}")).retained(region, move |s: &App, _cx: &mut rune::Cx<App>| {
            let now = working_age_now(s, since);
            rune::memo("age-text", (since, now, faint, locale), || {
                text(age(InboxStatus::Working, Some(since), now).unwrap_or_default()).font(AGE).color(faint)
            })
        })
    };
    if let Some((region, last_seen)) = state.entries[bucket].get_mut(key) {
        *last_seen = pass;
        return build(region);
    }
    if state.len() >= MAX_AGE_REGIONS {
        state.enforce_cap(MAX_AGE_REGIONS - 1);
        if state.len() >= MAX_AGE_REGIONS {
            drop(state);
            return fallback();
        }
    }
    let (region, _) = state.entries[bucket].entry(key.to_owned()).or_insert_with(|| (rune::RetainedRegion::new(), pass));
    build(region)
}
