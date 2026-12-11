pub(super) mod plugins;

use crate::popup::MenuButton as _;
use std::cell::Cell;

use super::header_fit::{HeaderFit, Measured};
use super::narrow::text_w;
use super::*;
use crate::session_menu::{Spot, Target};
use opencode_i18n::t;

/// A crumb's `/` (`Slash`): the neighbouring 13 pt text's size. Its `font-weight:
/// var(--font-weight-normal)` names a variable Desktop never sets, so it inherits the page's 440.
const SLASH: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);
/// A crumb title (`text-[13px] font-[530] leading-4 tracking-[-0.04px]`).
const CRUMB: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
/// The title section's gap (`.session-header-title`).
const TITLE_GAP: f32 = 2.0;

/// The key of what plugins' header popovers hang from (Desktop's `Popover.Anchor`, 12 from the
/// header's end, 10 down, 28 tall): `session-header-anchor`.
pub(crate) const ANCHOR: &str = "session-header-anchor";

#[cfg(not(target_arch = "wasm32"))]
const FIT_KEPT: usize = 16;
#[cfg(target_arch = "wasm32")]
const FIT_KEPT: usize = 4;
const UNSETTLED_HDR_W: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct FitEntry {
    key: u64,
    actions_ctx: u64,
    crumb_sig: u64,
    settled_hdr_half_pt: u32,
    fit: HeaderFit,
}

impl FitEntry {
    const EMPTY: Self = Self {
        key: 0,
        actions_ctx: 0,
        crumb_sig: 0,
        settled_hdr_half_pt: UNSETTLED_HDR_W,
        fit: HeaderFit::Full,
    };
}

/// Per-window bounded inline LRU of settled session header fits (`createSessionHeaderFit`).
#[derive(Clone, Copy)]
pub(crate) struct FitLru {
    entries: [FitEntry; FIT_KEPT],
    len: u8,
}

impl Default for FitLru {
    fn default() -> Self { Self::new() }
}

impl FitLru {
    const fn new() -> Self {
        Self { entries: [FitEntry::EMPTY; FIT_KEPT], len: 0 }
    }

    fn key_of(server: &str, id: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        (server, id).hash(&mut h);
        h.finish().max(1)
    }

    fn find(&self, key: u64) -> Option<FitEntry> {
        let slice = &self.entries[..usize::from(self.len)];
        slice.iter().rev().find(|e| e.key == key).copied()
    }

    fn upsert(&mut self, entry: FitEntry) {
        let len = usize::from(self.len);
        if let Some(pos) = self.entries[..len].iter().position(|e| e.key == entry.key) {
            self.entries[pos] = entry;
            if pos + 1 < len {
                self.entries[pos..len].rotate_left(1);
            }
            return;
        }
        if len < FIT_KEPT {
            self.entries[len] = entry;
            self.len += 1;
        } else {
            self.entries.copy_within(1.., 0);
            self.entries[FIT_KEPT - 1] = entry;
        }
    }
}

pub(crate) static HEADER_FIT: opencode_kernel::Slot<Cell<FitLru>> = opencode_kernel::Slot::new();

fn ancestors<'a>(s: &'a App, info: &'a SessionInfo) -> Vec<&'a SessionInfo> {
    let mut trail = Vec::new();
    let mut seen = vec![info.id.as_str()];
    let mut id = info.parent.as_deref();
    while let Some(pid) = id {
        if seen.contains(&pid) {
            break;
        }
        seen.push(pid);
        let Some(parent) = s.session_untracked(pid) else { break };
        trail.push(parent);
        id = parent.parent.as_deref();
    }
    trail.reverse();
    trail
}

/// Hashes `info`'s loaded ancestor chain (`(id, title)` + count) using untracked session lookups,
/// guarding against parent cycles with a stack-allocated 8-entry fast path.
pub(super) fn hash_ancestors(s: &App, info: &SessionInfo, h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    let Some(mut pid) = info.parent.as_deref() else { return };
    let mut seen: [&str; 8] = [""; 8];
    let mut seen_len = 1usize;
    seen[0] = info.id.as_str();
    let mut overflow: Vec<&str> = Vec::new();
    let mut count = 0usize;
    loop {
        if seen[..seen_len].contains(&pid) || overflow.contains(&pid) {
            break;
        }
        if seen_len < seen.len() {
            seen[seen_len] = pid;
            seen_len += 1;
        } else {
            overflow.push(pid);
        }
        let Some(parent) = s.session_untracked(pid) else { break };
        (parent.id.as_str(), &*parent.title).hash(h);
        count += 1;
        let Some(next) = parent.parent.as_deref() else { break };
        pid = next;
    }
    count.hash(h);
}

/// Hashes session identity and ancestor crumb labels directly from borrowed `&str` slices so
/// `session-header` avoids per-call `Vec<(String, String)>` and `String` clones on every build,
/// excluding `cost`, `usage`, and `updated` (scoped separately via `plugins::context_snapshot`).
fn header_info_hash(s: &App, i: &SessionInfo) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    let dir = s.queue.starts.directory(&i.id).unwrap_or(&i.directory);
    let generating = s
        .kernel
        .slots
        .get(&crate::session_menu::MENUS)
        .generating(crate::servers::runtime::active(s), &i.id);
    let listed = s.session_untracked(&i.id).is_some();
    let proj_id = crate::plugin_host::services::session::session_project_id(s, i);
    let subagent_running = i.parent.is_some() && s.subtree_running(&i.id);
    (
        i.id.as_str(),
        i.parent.as_deref(),
        &*i.title,
        dir,
        i.project.as_str(),
        proj_id,
        listed,
        subagent_running,
        generating,
    )
        .hash(&mut h);
    hash_ancestors(s, i, &mut h);
    h.finish()
}

pub(super) fn header(s: &App, p: &Pal, info: Option<&SessionInfo>, t: Option<&Transcript>, toggle_in_strip: bool) -> El {
    header_with_context(s, p, info, t, toggle_in_strip, None)
}

pub(super) fn header_with_context(
    s: &App,
    p: &Pal,
    info: Option<&SessionInfo>,
    t: Option<&Transcript>,
    toggle_in_strip: bool,
    precomputed_ctx: Option<plugins::ContextSnapshot>,
) -> El {
    let c = super::chrome::chrome();
    // Stays `region_with` (not `RetainedRegion`) so embedding it under `session` never propagates
    // `has_retained` / `reusable = false` onto the enclosing page cache (defeating flattened-node
    // reuse on composer keystrokes). Hoisted out of `timeline-fade` into `session-header-overlay`
    // so active-family `session.usage.updated` ticks rebuild only this header's `session-header-context`.
    let ctx_snap = precomputed_ctx.or_else(|| info.map(|i| plugins::context_snapshot(s, &i.id, t)));
    let inputs = (
        (p.theme, p.generation, p.dark),
        opencode_i18n::locale().id(),
        (c.sidebar_header(), c.lights_end.to_bits(), s.narrow()),
        session_view::style::touch_controls(),
        crate::icons::finish(s),
        opencode_kit::model::project_sandboxes_version(),
        s.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE),
        crate::servers::version(),
        info.map(|i| header_info_hash(s, i)),
        toggle_in_strip,
        (
            plugins::version(s),
            ctx_snap.map(|snap| snap.stamp),
            crate::plugin_host::header_surfaces_version(s),
            crate::plugin_host::ui::tooltip::slot_version_any(s, &["slot:session.header:"]),
        ),
    );
    rune::region_with("session-header", inputs, || header_in_with_toggle(s, p, info, t, "", toggle_in_strip, ctx_snap))
}

/// The session header (`SessionIdentityHeader`, `SessionHeaderLayout`), keyed `{scope}-header`
/// when `scope` isn't empty (copies on one stage): the location, a subagent's parent, the title
/// section, then the actions (the Find bar, native triggers for the context ring and Session
/// details, and any third-party `session.header` plugin slots). In a narrow window the location's
/// worktree name hides, then its project name, then the actions drop their details; only then does
/// the title truncate.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn header_in(s: &App, p: &Pal, info: Option<&SessionInfo>, t: Option<&Transcript>, scope: &str) -> El {
    header_in_with_toggle(s, p, info, t, scope, crate::panels::view::toggle_in_strip(s), None)
}

fn header_in_with_toggle(
    s: &App,
    p: &Pal,
    info: Option<&SessionInfo>,
    t: Option<&Transcript>,
    scope: &str,
    toggle_in_strip: bool,
    precomputed_ctx: Option<plugins::ContextSnapshot>,
) -> El {
    let reserve_side = !toggle_in_strip && s.fixture_run.stage.is_none();
    let inset_end = if s.tab_layout().has_sidebar() { 10.0 } else { 12.0 };
    let status_el = crate::session_state::status(s, p);
    let find_el = crate::find::bar(s, p);
    let dir = info.map(|i| s.queue.starts.directory(&i.id).unwrap_or(&i.directory));
    let project = info.and_then(|i| s.project_for_session_in(i, dir.unwrap_or(&i.directory)));
    let proj = dir.map(|d| super::project_or_dir(project, d)).unwrap_or_default();
    let trail = info.map(|i| ancestors(s, i)).unwrap_or_default();
    let worktree = info.filter(|i| i.parent.is_none()).and(dir).and_then(|d| super::location::worktree_name(s, project, d));
    let joint = crumb(s);
    let actions_ctx = header_actions_ctx(s, reserve_side, inset_end, status_el.is_some(), find_el.is_some());
    let fit = fit(s, info, &proj, worktree.as_deref(), &trail, joint, actions_ctx, scope);
    let compact = fit.compact();

    let mut location = row().key(session_scoped(scope, info, "header-location")).gap(0.0).center_y();
    let mut title_box = row().key(session_scoped(scope, info, "header-title")).gap(TITLE_GAP).center_y().grow(1.0).min_w(0.0);
    if let Some(info) = info {
        let trigger = super::location::trigger(s, p, project, &proj, worktree.as_deref(), fit.collapse());
        // H5: the location in a whisper badge, 4 in and 8 out (4 all round when collapsed to its
        // icon alone), its badge 6 from its name, holding `pressed` while its card is open.
        let trigger = if joint == Crumb::Badge {
            let trigger = trigger.h(24.0).gap(6.0);
            let trigger = if fit.collapse() == 2 && worktree.is_none() { trigger.px(4.0) } else { trigger.pl(4.0).pr(8.0) };
            if s.popup.open_at(super::location::TRIGGER) { trigger.fill(p.pressed) } else { trigger.fill(p.hover).hover(p.pressed) }
        } else {
            trigger
        };
        location = location.child(trigger);
        location = location.child(separator(p, joint, !trail.is_empty()));
        if !trail.is_empty() {
            // Beside a subagent's ancestors the location takes at most 60% and gives way first.
            location = location.shrink().min_w(0.0);
            let last = trail.len() - 1;
            for (idx, ancestor) in trail.into_iter().enumerate() {
                let pid = ancestor.id.clone();
                let key = if idx == last { "parent-crumb".to_owned() } else { format!("ancestor-crumb-{idx}") };
                location = location.child(
                    row()
                        .key(key)
                        .role("button")
                        .label(t!("rune.session.header.openParent", title = title_of(ancestor)))
                        .help(title_of(ancestor))
                        .h(28.0)
                        .px(6.0)
                        .max_w(200.0)
                        .radius(6.0)
                        .shrink()
                        .min_w(0.0)
                        .center_y()
                        .hover(p.hover)
                        .focus_fill(p.hover)
                        .no_focus_ring()
                        .hover_group_focus()
                        .hover_motion(INSTANT, INSTANT)
                        .on_press(move |s: &mut App, tx: &mut Tx| {
                            tx.instant();
                            s.open(&pid, tx);
                        })
                        .child(text(title_of(ancestor)).font(CRUMB).color(p.faint).group_color(p.muted).truncate().shrink().dir(rune::Direction::Auto)),
                );
                location = location.child(separator(p, joint, idx < last));
            }
        }
        // A running subagent's header spins beside its title (`SessionWorkingIndicator`): the
        // 16 px session progress indicator in a 16 px box, 4 after the crumbs and 2 before the
        // title on top of the gap (`ms-1 me-0.5 h-4 w-4`).
        if info.parent.is_some() && s.subtree_running(&info.id) {
            title_box = title_box.child(row().key("working").size(16.0, 16.0).ml(4.0).mr(2.0).center().child(activity_ring_sized(p, 16.0)));
        }
        title_box = title_box.children(header_title(s, p, info, joint == Crumb::TitleMenu));
    }
    let crumbs = row().key("crumbs").gap(0.0).center_y().grow(1.0).min_w(0.0).child(location).child(title_box);
    // The actions: the Find bar and the `session.header` triggers (native context ring &
    // details triggers interleaved with third-party plugin slots), 8 apart, 6 after the title
    // (`.session-header-actions`).
    let slots = match info {
        Some(info) => plugins::header_actions(s, p, info, t, compact, scope, precomputed_ctx),
        None => Vec::new(),
    };
    let actions = row()
        .key(session_scoped(scope, info, "header-actions"))
        .ml(6.0)
        .gap(8.0)
        .center_y()
        .children(status_el)
        .children(find_el.map(|bar| bar.shrink().min_w(0.0)))
        .children(slots)
        // Pulled back over its gap, so with the side region open it takes no room at all: the
        // actions end 12 from the header's end, as Desktop's do.
        .children(s.fixture_run.stage.is_none().then(|| {
            el().key("header-side-slot")
                .ml(-8.0)
                .w(if reserve_side { 36.0 } else { 0.0 })
                .h(28.0)
                .motion(crate::panels::view::SIDE_SPRING)
        }));
    let bar = row()
        .key(header_key(scope))
        .w_full()
        .h(48.0)
        .pl(10.0)
        .pr(inset_end)
        .center_y()
        .window_drag()
        .motion(crate::panels::view::SIDE_SPRING)
        .child(collapsed_slot(s))
        .child(crumbs)
        .child(actions)
        .children(scope.is_empty().then(|| el().key(ANCHOR).size(0.0, 28.0).pin(None, Some(10.0), Some(inset_end), None)));
    // Mounted as a pinned top overlay sibling of `timeline-area` (while `header-sticky-spacer`
    // holds `.sticky_top(0.0)` inside the scroll view for `below_sticky` fade and 48 pt clearance).
    bar
}

/// `SessionHeaderSeparator`: a 13 pt `/` in `icon-faint`, `before` and `after` points of margin.
fn slash(p: &Pal, before: f32, after: f32) -> El {
    text("/").font(SLASH).color(p.icon_faint).ml(before).mr(after)
}

/// What joins the header's crumbs (⌘⇧K › Composer chrome › Header crumb).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Crumb {
    /// H0, today: a slash, and `•••` after the title.
    Slash,
    /// H1: a chevron, keeping `•••`.
    Chevron,
    /// H2: a chevron, and the title opens the session's menu in place of `•••`.
    TitleMenu,
    /// H4: a middle dot.
    Dot,
    /// H5: the location in a whisper badge, no glyph between.
    Badge,
}

fn crumb(s: &App) -> Crumb {
    match s.diag.knobs.get(&session_view::knobs::HEADER_CRUMB).round() as u8 {
        1 => Crumb::Chevron,
        2 => Crumb::TitleMenu,
        3 => Crumb::Dot,
        4 => Crumb::Badge,
        _ => Crumb::Slash,
    }
}

/// The separator after a crumb. `pill` when a subagent's ancestor pill (6 in) follows rather than
/// the title (4 in).
fn separator(p: &Pal, joint: Crumb, pill: bool) -> El {
    match joint {
        // 8 of space each side, less the trigger's 6 and the following item's padding and the
        // text's 0.5 side bearing (`SessionHeaderSeparator`, `session-identity-header.tsx:439`),
        // its glyph pulled in 0.25 and 0.34 at its sides (`slash.css`).
        Crumb::Slash => slash(p, 1.25, if pill { 1.16 } else { 3.16 }),
        // A 16 pt chevron, its side bearings pulled in so it sits as far from each neighbour's ink.
        Crumb::Chevron | Crumb::TitleMenu => icon(&ic::CHEVRON_RIGHT, 16.0).key("crumb-chevron").color(p.icon_faint).ml(-2.0).mr(if pill { -2.0 } else { 0.0 }),
        Crumb::Dot => text("\u{b7}").font(SLASH).color(p.icon_faint).ml(1.0).mr(if pill { 1.0 } else { 3.0 }),
        // The badge's own edge does the joining: 6 to the title's padding, 4 to a pill's.
        Crumb::Badge => el().w(if pill { 4.0 } else { 6.0 }),
    }
}

/// Retains `key` in `layout_seen.rects` with a shared zero-sized `Same::Static` closure so raw
/// width changes never trigger `layout_moved`, while keeping the rect warm for tightening passes.
fn keep_rect(key: &str) {
    let _ = rune::memo::layout_with(key, |_| ());
}

fn header_actions_ctx(s: &App, reserve_side: bool, inset_end: f32, has_status: bool, has_find: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let c = super::chrome::chrome();
    let mut h = rustc_hash::FxHasher::default();
    (
        opencode_i18n::locale().id(),
        session_view::scroller::device_scale().to_bits(),
        c.sidebar_header(),
        c.lights_end.to_bits(),
        s.narrow(),
        inset_end.to_bits(),
        reserve_side,
        has_status,
        has_find,
        plugins::version(s),
        crate::plugin_host::header_surfaces_version(s),
    )
        .hash(&mut h);
    h.finish()
}

fn session_scoped(scope: &str, info: Option<&SessionInfo>, key: &str) -> String {
    match (scope.is_empty(), info) {
        (true, Some(i)) => format!("{key}-{}", i.id),
        _ => scoped(scope, key),
    }
}

/// The header's fit for the width its pieces had at the last layout (`fit.ts`): the routed
/// header keeps its machine's state per window and session; a copy on a stage starts full.
#[allow(clippy::too_many_arguments)]
fn fit(
    s: &App,
    info: Option<&SessionInfo>,
    proj: &str,
    worktree: Option<&str>,
    trail: &[&SessionInfo],
    joint: Crumb,
    actions_ctx: u64,
    scope: &str,
) -> HeaderFit {
    use std::hash::{Hash, Hasher};
    let Some(info) = info else { return HeaderFit::Full };
    let label = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
    let badge = joint == Crumb::Badge;
    let gap = if badge { 6.0 } else { 8.0 };
    let title_w = title_width(s, info, joint);
    let project_w = text_w(proj, label) + gap + if badge && worktree.is_none() { 4.0 } else { 0.0 };
    let worktree_w = worktree.map(|w| text_w(w, label) + gap);
    let crumb_sig = {
        let mut h = rustc_hash::FxHasher::default();
        (actions_ctx, joint as u8, title_w.to_bits(), project_w.to_bits(), worktree_w.map(f32::to_bits), trail.len()).hash(&mut h);
        for anc in trail {
            (anc.id.as_str(), &*anc.title).hash(&mut h);
        }
        h.finish()
    };
    let hdr_key = header_key(scope);
    let hdr_half_pt = rune::memo::layout_with(&hdr_key, |r| (r[2] * 2.0).round() as u32);
    let slot = scope.is_empty().then(|| s.kernel.slots.try_untracked(&HEADER_FIT)).flatten();
    let session_key = FitLru::key_of(crate::servers::runtime::active(s).as_str(), &info.id);
    let prev = match slot.and_then(|cell| cell.get().find(session_key)) {
        Some(e) if e.actions_ctx == actions_ctx => {
            if e.crumb_sig == crumb_sig
                && e.settled_hdr_half_pt != UNSETTLED_HDR_W
                && hdr_half_pt == Some(e.settled_hdr_half_pt)
                && !matches!(e.fit, HeaderFit::Compact { expanded: Some(_), .. })
            {
                return e.fit;
            }
            e.fit
        }
        _ => HeaderFit::Full,
    };
    let write_fit = |fit: HeaderFit, settled_hdr: u32| {
        if let Some(cell) = slot {
            let mut lru = cell.get();
            lru.upsert(FitEntry { key: session_key, actions_ctx, crumb_sig, settled_hdr_half_pt: settled_hdr, fit });
            cell.set(lru);
        }
    };
    let settling = matches!(prev, HeaderFit::Compact { expanded: Some(_), .. });
    let is_subagent = info.parent.is_some();
    let actions_key = session_scoped(scope, Some(info), "header-actions");
    let loc_key = session_scoped(scope, Some(info), "header-location");
    let title_key = session_scoped(scope, Some(info), "header-title");
    let keep_actions = || {
        if !settling {
            keep_rect(&actions_key);
        }
    };
    let keep_subagent = || {
        if is_subagent {
            keep_rect(&loc_key);
        }
    };
    let actions = if settling { rune::memo::layout_with(&actions_key, |r| r[2]).unwrap_or(0.0) } else { 0.0 };
    let state = prev.settled(actions);
    let base = Measured {
        location: 0.0,
        title_box: 0.0,
        title: title_w,
        project: project_w,
        worktree: worktree_w,
        limit: f32::INFINITY,
        actions,
    };
    let Some(mut next) = rune::memo::layout_with(&title_key, move |r| state.measured(Measured { title_box: r[2], ..base })) else {
        keep_actions();
        keep_subagent();
        write_fit(HeaderFit::Full, UNSETTLED_HDR_W);
        return HeaderFit::Full;
    };
    if is_subagent {
        if next != HeaderFit::Full {
            let loc = rune::memo::layout_with(&loc_key, |r| r[2]);
            let hdr = rune::memo::layout_with(&hdr_key, |r| r[2]);
            let (Some(location), Some(header_w)) = (loc, hdr) else {
                keep_actions();
                write_fit(HeaderFit::Full, UNSETTLED_HDR_W);
                return HeaderFit::Full;
            };
            let limit = (header_w - 22.0) * 0.6;
            let bounded = Measured { location, limit, ..base };
            let Some(exact) = rune::memo::layout_with(&title_key, move |r| state.measured(Measured { title_box: r[2], ..bounded })) else {
                keep_actions();
                write_fit(HeaderFit::Full, UNSETTLED_HDR_W);
                return HeaderFit::Full;
            };
            next = exact;
        } else {
            keep_subagent();
        }
    }
    if !settling && matches!(next, HeaderFit::Compact { expanded: Some(_), .. }) {
        let expanded = rune::memo::layout_with(&actions_key, |r| r[2]).unwrap_or(0.0);
        next = HeaderFit::Compact { expanded: Some(expanded), saved: 0.0 };
    } else {
        keep_actions();
    }
    let settled_hdr = if matches!(next, HeaderFit::Compact { expanded: Some(_), .. }) {
        UNSETTLED_HDR_W
    } else {
        hdr_half_pt.unwrap_or(UNSETTLED_HDR_W)
    };
    write_fit(next, settled_hdr);
    next
}

/// What the title section's content needs with the title whole (`measureTitleWidth`): the title
/// and its 4 padding each side, the ⋯ button, a subagent's working ring, and the section's gaps
/// (the header gap after them counts as one).
fn title_width(s: &App, info: &SessionInfo, joint: Crumb) -> f32 {
    let title = text_w(&title_of(info), CRUMB) + 8.0;
    let root = info.parent.is_none();
    // H2's title carries its chevron (2 + 16 - 2) in place of the ⋯ button and its gap.
    let menu = root && joint == Crumb::TitleMenu;
    let more = if menu { 16.0 } else if root { 28.0 } else { 0.0 };
    let working = if !root && s.subtree_running(&info.id) { 16.0 + 4.0 + 2.0 } else { 0.0 };
    let count = 2 + usize::from(root && !menu) + usize::from(working > 0.0);
    title + more + working + (count - 1) as f32 * TITLE_GAP
}

/// `key`, or `{scope}-{key}` for a copy on a stage.
pub(super) fn scoped(scope: &str, key: &str) -> String {
    if scope.is_empty() { key.to_owned() } else { format!("{scope}-{key}") }
}

/// The header root's key: `"session-header"` for the routed region (matching its `region_with`
/// id so reuse verifies the subtree rather than failing on the root key), or `{scope}-header`
/// for a copy on a stage.
fn header_key(scope: &str) -> String {
    if scope.is_empty() { "session-header".to_owned() } else { scoped(scope, "header") }
}

/// The header's session title (`h1`: 13/530, 4 by 6 padding), truncating last. A root
/// session's has Desktop's menu (a right-click, or the ⋯ button beside it) and renames when
/// clicked; a subagent's is plain and takes at most 45% of the header. With `menu` (H2) the
/// title carries a chevron and opens the menu itself, and the ⋯ button goes.
fn header_title(s: &App, p: &Pal, info: &SessionInfo, menu: bool) -> Vec<El> {
    if info.parent.is_some() {
        // The page's one level-1 heading, as official's `<h1>`.
        return vec![text(title_of(info)).key("title").role("heading").level(1).font(CRUMB).color(p.text).truncate_fade().px(4.0).py(6.0).shrink().min_w(0.0).dir(rune::Direction::Auto)];
    }
    let target = Target::on(crate::servers::runtime::active(s), &info.id, Spot::Header);
    let marked = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target);
    let dots_target = (!menu).then(|| target.clone());
    let title = match crate::session_menu_view::field(s, p, &target, CRUMB) {
        // Done or cancelled, the rename hands focus back to the title's button (`message-timeline.tsx`).
        Some(field) => row().key("title").h(28.0).px(4.0).center_y().min_w(0.0).shrink().child(field.focus_return("title-button")),
        None => {
            let action = target.clone();
            // The title in its own direction (`session-identity-header.tsx:263`): the `h1` holds a
            // button that renames, a Tab stop with the shared ring (`message-timeline.tsx`,
            // `.session-title-rename > button`).
            let b = row().key("title-button").role("button").dir(rune::Direction::Auto).label(title_of(info)).h(28.0).px(4.0).center_y().min_w(0.0).shrink().radius(6.0).focus_default(p).hover_motion(INSTANT, INSTANT);
            let b = if menu {
                let b = b.gap(2.0).expanded(marked).menu_button("title-button", move |s: &mut App, tx: &mut Tx| crate::session_menu::open(s, action.clone(), "title-button", tx));
                if marked { b.fill(p.pressed) } else { b.hover(p.hover).press(p.pressed) }
            } else {
                b.hover(p.hover).press(p.pressed).on_press(move |s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    s.begin_rename(&action);
                })
            };
            let b = b
                // While the server generates a new title the present one shimmers (`message-timeline.tsx:702-704`).
                .child(if s.kernel.slots.get(&crate::session_menu::MENUS).generating(crate::servers::runtime::active(s), &info.id) {
                    session_view::working::shimmer(s, p, &title_of(info), CRUMB).key("title-generating")
                } else {
                    crate::title_change::title(&s.diag.knobs, &format!("title-{}", info.id), title_of(info), CRUMB, p.text)
                })
                .children(menu.then(|| icon(&ic::CHEVRON_DOWN, 16.0).key("title-chevron").color(if marked { p.icon } else { p.icon_muted }).mr(-2.0)));
            let t = row().key("title").dir(rune::Direction::Auto).role("heading").level(1).label(title_of(info)).min_w(0.0).shrink().child(b);
            crate::session_menu::on(t, target)
        }
    };
    let Some(dots_target) = dots_target else { return vec![title] };
    // While its menu is open the `…` keeps its pressed wash and base ink (`[data-expanded]`,
    // `icon-button.css`), dropping hover; the title takes none.
    let dots = el().key("header-more").role("button").label_static(t!("common.moreOptions")).expanded(marked).size(28.0, 28.0).radius(6.0).center().focus_default(p).hover_motion(INSTANT, INSTANT)
        .menu_button("header-more", move |s: &mut App, tx: &mut Tx| crate::session_menu::open(s, dots_target.clone(), "header-more", tx))
        .child(icon(&ic::OUTLINE_DOTS, 16.0).color(if marked { p.icon } else { p.icon_muted }));
    let dots = if marked { dots.fill(p.pressed) } else { dots.hover(p.hover).press(p.pressed) };
    vec![title, dots]
}
