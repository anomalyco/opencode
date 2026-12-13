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

#[derive(Clone, Copy)]
struct FitEntry {
    key: u64,
    actions_ctx: u64,
    widths_key: u64,
    title_w: f32,
    project_w: f32,
    worktree_w: Option<f32>,
    fit: HeaderFit,
}

impl FitEntry {
    const EMPTY: Self = Self {
        key: 0,
        actions_ctx: 0,
        widths_key: 0,
        title_w: 0.0,
        project_w: 0.0,
        worktree_w: None,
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
        .generating(s.checkout.active_untracked(), &i.id);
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

#[cfg(not(target_arch = "wasm32"))]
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
    let launch = info.is_some_and(|i| launching(s, i));
    let inputs = (
        (p.theme, p.generation, p.dark),
        opencode_i18n::locale().id(),
        rune::text::font_epoch(),
        (c.sidebar_header(), c.lights_end.to_bits(), s.narrow()),
        (session_view::style::touch_controls(), session_view::style::settled_software(), launch),
        opencode_kit::model::project_sandboxes_version(),
        s.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE),
        crate::servers::runtime::active_server_semantic_stamp(s),
        info.map(|i| header_info_hash(s, i)),
        toggle_in_strip,
        (
            plugins::version(s),
            ctx_snap.map(|snap| snap.stamp),
            crate::plugin_host::header_surfaces_version(s),
            crate::plugin_host::ui::tooltip::slot_version_any(s, &["slot:session.header:"]),
        ),
    );
    let target = info.map_or("none", |i| i.id.as_str());
    let (mut key_buf, mut key_owned) = ([0u8; 160], String::new());
    let region_key = super::session::stack_region_key(&mut key_buf, &mut key_owned, "session-header-", target);
    rune::region_with(region_key, inputs, || {
        let context = HeaderContext { toggle_in_strip, launch, plugins: ctx_snap };
        col().w_full().child(header_in_with_toggle(s, p, info, t, "", context))
    })
}

/// The session header (`SessionIdentityHeader`, `SessionHeaderLayout`), keyed `{scope}-header`
/// when `scope` isn't empty (copies on one stage): the location, a subagent's parent, the title
/// section, then the actions (the Find bar, native triggers for the context ring and Session
/// details, and any third-party `session.header` plugin slots). In a narrow window the location's
/// worktree name hides, then its project name, then the actions drop their details; only then does
/// the title truncate.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn header_in(s: &App, p: &Pal, info: Option<&SessionInfo>, t: Option<&Transcript>, scope: &str) -> El {
    let context = HeaderContext { toggle_in_strip: crate::panels::view::toggle_in_strip(s), launch: false, plugins: None };
    header_in_with_toggle(s, p, info, t, scope, context)
}

struct HeaderContext {
    toggle_in_strip: bool,
    launch: bool,
    plugins: Option<plugins::ContextSnapshot>,
}

fn header_in_with_toggle(
    s: &App,
    p: &Pal,
    info: Option<&SessionInfo>,
    t: Option<&Transcript>,
    scope: &str,
    context: HeaderContext,
) -> El {
    let HeaderContext { toggle_in_strip, launch, plugins: precomputed_ctx } = context;
    let reserve_side = !toggle_in_strip && s.fixture_run.stage.is_none();
    let inset_end = if s.tab_layout().has_sidebar() { 10.0 } else { 12.0 };
    let active_srv = s.checkout.active_untracked();
    let link = crate::reconnect::link_of(s, active_srv.as_str());
    let has_link_status = matches!(
        &link,
        opencode_kit::servers::link::Link::SignedOut
            | opencode_kit::servers::link::Link::Incompatible
            | opencode_kit::servers::link::Link::Intercepted { .. }
            | opencode_kit::servers::link::Link::Offline { .. }
            | opencode_kit::servers::link::Link::Slow { .. }
    ) || link.reconnecting();
    let status_el = has_link_status.then(|| crate::session_state::status(s, p)).flatten();
    let find_el = crate::find::bar(s, p);
    let dir = info.map(|i| s.queue.starts.directory(&i.id).unwrap_or(&i.directory));
    let project = info.and_then(|i| s.project_for_session_in(i, dir.unwrap_or(&i.directory)));
    let proj = dir.map(|d| super::project_or_dir(project, d)).unwrap_or_default();
    let trail = info.map(|i| ancestors(s, i)).unwrap_or_default();
    let worktree = info.filter(|i| i.parent.is_none()).and(dir).and_then(|d| super::location::worktree_name(s, project, d));
    let actions_ctx = header_actions_ctx(s, reserve_side, inset_end, status_el.is_some(), find_el.is_some());
    let fit = fit(s, info, &proj, worktree.as_deref(), actions_ctx, scope);
    let compact = fit.compact();

    let mut location = row().key(session_scoped(scope, info, "header-location")).gap(0.0).center_y();
    let mut title_box = row().key(session_scoped(scope, info, "header-title")).gap(TITLE_GAP).center_y().grow(1.0).min_w(0.0);
    if let Some(info) = info {
        let slash_beat = 2 + usize::from(worktree.is_some());
        let trigger = super::location::trigger(s, p, project, &proj, worktree.as_deref(), fit.collapse(), launch);
        location = location.child(trigger);
        location = location.child(crumb(separator(p, !trail.is_empty()).key("session-slash"), launch, slash_beat));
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
                location = location.child(separator(p, idx < last));
            }
        }
        // A running subagent's header spins beside its title (`SessionWorkingIndicator`): the
        // 16 px session progress indicator in a 16 px box, 4 after the crumbs and 2 before the
        // title on top of the gap (`ms-1 me-0.5 h-4 w-4`).
        if info.parent.is_some() && s.subtree_running(&info.id) {
            title_box = title_box.child(row().key("working").size(16.0, 16.0).ml(4.0).mr(2.0).center().child(activity_ring_sized(p, 16.0)));
        }
        title_box = title_box.children(header_title(s, p, info, launch, slash_beat + 1));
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
            let slot = el().key("header-side-slot").ml(-8.0).h(28.0);
            if scope.is_empty() {
                crate::panels::view::header_slot_width(s, reserve_side, slot)
            } else {
                slot.w(if reserve_side { 36.0 } else { 0.0 })
            }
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

/// Every fit pass reads the same launch phase, even after the draft has left the layout.
fn launching(s: &App, info: &SessionInfo) -> bool {
    s.queue.starts.header_launching(&info.id) && session_view::TimelineHost::smooth_timeline(s)
}

/// Move only the ink. Rune reserves the final width at mount and owns the entire
/// entrance, including the delay. The optional worktree takes one extra beat.
pub(super) fn crumb(ink: El, launch: bool, beat: usize) -> El {
    use rune::{Anim, Curve, Easing, Transition};
    if !launch {
        return ink.transition(Transition::none());
    }
    let dx = if super::ui_direction() == rune::Direction::Rtl { 6.0 } else { -6.0 };
    ink.transition(Transition::offset(dx, 0.0).combined(Transition::opacity()))
        .transition_motion(Curve::tween(0.160, Easing::ENTER), Anim::INSTANT)
        .enter_delay(beat as f32 * 0.025)
}

/// `SessionHeaderSeparator`: a 13 pt `/` in `icon-faint`, `before` and `after` points of margin.
fn slash(p: &Pal, before: f32, after: f32) -> El {
    text("/").font(SLASH).color(p.icon_faint).ml(before).mr(after)
}

/// The separator between the header's crumbs. `pill` when a subagent's ancestor pill (6 in)
/// follows rather than the title (4 in).
fn separator(p: &Pal, pill: bool) -> El {
    // 8 of space each side, less the trigger's 6 and the following item's padding and the
    // text's 0.5 side bearing (`SessionHeaderSeparator`, `session-identity-header.tsx:439`),
    // its glyph pulled in 0.25 and 0.34 at its sides (`slash.css`).
    slash(p, 1.25, if pill { 1.16 } else { 3.16 })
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
        rune::text::font_epoch(),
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
fn fit(
    s: &App,
    info: Option<&SessionInfo>,
    proj: &str,
    worktree: Option<&str>,
    actions_ctx: u64,
    scope: &str,
) -> HeaderFit {
    let Some(info) = info else { return HeaderFit::Full };
    let is_subagent = info.parent.is_some();
    // Preserve the tracked `subtree_running` read even when cached widths hit.
    let subagent_running = is_subagent && s.subtree_running(&info.id);
    let slot = scope.is_empty().then(|| s.kernel.slots.try_untracked(&HEADER_FIT)).flatten();
    let session_key = FitLru::key_of(s.checkout.active_untracked().as_str(), &info.id);
    let widths_key = {
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        (
            &*info.title,
            is_subagent,
            subagent_running,
            proj,
            worktree,
            opencode_ui::readability::stamp(),
            rune::text::font_epoch(),
        )
            .hash(&mut h);
        h.finish()
    };
    let cached = slot.and_then(|cell| cell.get().find(session_key)).filter(|e| e.actions_ctx == actions_ctx);
    let prev = cached.map_or(HeaderFit::Full, |e| e.fit);
    let (title_w, project_w, worktree_w) = match cached.filter(|e| e.widths_key == widths_key) {
        Some(e) => (e.title_w, e.project_w, e.worktree_w),
        None => {
            let label = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
            let gap = 8.0;
            (title_width(info, subagent_running), text_w(proj, label) + gap, worktree.map(|w| text_w(w, label) + gap))
        }
    };
    let actions_key = session_scoped(scope, Some(info), "header-actions");
    let title_key = session_scoped(scope, Some(info), "header-title");
    let settling = matches!(prev, HeaderFit::Compact { expanded: Some(_), .. });
    let actions = if settling || is_subagent {
        rune::memo::layout_with(&actions_key, |r| r[2]).unwrap_or(0.0)
    } else {
        keep_rect(&actions_key);
        0.0
    };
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
    // Keep the fit predicate subscribed even on a warm session. The title box already
    // excludes the location, so its width alone decides every uncapped candidate.
    let mut next = rune::memo::layout_with(&title_key, move |r| state.measured(Measured { title_box: r[2], ..base }))
        .unwrap_or(HeaderFit::Full);
    if is_subagent {
        // packages/app/src/session/header/fit.ts: min(candidate, limit) fits iff
        // the candidate fits OR the limit fits. The latter restores Full regardless
        // of candidate. Reconstruct location + title_box from the header's fixed
        // insets, toggle, action margin and actions, not two moving child widths.
        let hdr_key = header_key(scope);
        let toggle = rune::memo::layout_in_with(&hdr_key, "toggle-space", |r| r[2]).unwrap_or(0.0);
        let inset_end = if s.tab_layout().has_sidebar() { 10.0 } else { 12.0 };
        let saved = match state { HeaderFit::Compact { saved, .. } => saved, _ => 0.0 };
        let reserved = 10.0 + inset_end + toggle + 6.0 + actions + title_w + saved;
        if rune::memo::layout_with(&hdr_key, move |r| (r[2] - 22.0) * 0.6 <= r[2] - reserved).unwrap_or(false) {
            next = HeaderFit::Full;
        }
    }
    if !is_subagent && matches!(next, HeaderFit::Compact { expanded: Some(_), .. }) {
        let expanded = rune::memo::layout_with(&actions_key, |r| r[2]).unwrap_or(0.0);
        next = HeaderFit::Compact { expanded: Some(expanded), saved: 0.0 };
    }
    if let Some(cell) = slot {
        let mut lru = cell.get();
        lru.upsert(FitEntry { key: session_key, actions_ctx, widths_key, title_w, project_w, worktree_w, fit: next });
        cell.set(lru);
    }
    next
}

/// What the title section's content needs with the title whole (`measureTitleWidth`): the title
/// and its 4 padding each side, the ⋯ button, a subagent's working ring, and the section's gaps
/// (the header gap after them counts as one).
fn title_width(info: &SessionInfo, subagent_running: bool) -> f32 {
    let title_cow = opencode_ui::style::single_line_title(&info.title, t!("rune.session.untitled"));
    let title = text_w(title_cow.as_ref(), CRUMB) + 8.0;
    let root = info.parent.is_none();
    // A root session's `•••` button, 28 wide.
    let more = if root { 28.0 } else { 0.0 };
    let working = if !root && subagent_running { 16.0 + 4.0 + 2.0 } else { 0.0 };
    let count = 2 + usize::from(root) + usize::from(working > 0.0);
    title + more + working + (count - 1) as f32 * TITLE_GAP
}

/// `key`, or `{scope}-{key}` for a copy on a stage.
pub(super) fn scoped(scope: &str, key: &str) -> String {
    if scope.is_empty() { key.to_owned() } else { format!("{scope}-{key}") }
}

/// The header root's key: `"session-header"` for the routed header (kept intact inside its
/// per-session `session-header-{target}` wrapper so layout measurements stay unchanged), or
/// `{scope}-header` for a copy on a stage.
fn header_key(scope: &str) -> String {
    if scope.is_empty() { "session-header".to_owned() } else { scoped(scope, "header") }
}

/// The header's session title (`h1`: 13/530, 4 by 6 padding), truncating last. A root
/// session's has Desktop's menu (a right-click, or the ⋯ button beside it) and renames when
/// clicked; a subagent's is plain and takes at most 45% of the header.
fn header_title(s: &App, p: &Pal, info: &SessionInfo, launch: bool, beat: usize) -> Vec<El> {
    if info.parent.is_some() {
        // The page's one level-1 heading, as official's `<h1>`.
        return vec![text(title_of(info)).key("title").role("heading").level(1).font(CRUMB).color(p.text).truncate_fade().px(4.0).py(6.0).shrink().min_w(0.0).dir(rune::Direction::Auto)];
    }
    let target = Target::on(s.checkout.active_untracked(), &info.id, Spot::Header);
    let dots_target = target.clone();
    let marked = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target);
    let title = match crate::session_menu_view::field(s, p, &target, CRUMB) {
        // Done or cancelled, the rename hands focus back to the title's button (`message-timeline.tsx`).
        Some(field) => row().key("title").h(28.0).px(4.0).center_y().min_w(0.0).shrink().child(field.focus_return("title-button")),
        None => {
            let action = target.clone();
            // The title in its own direction (`session-identity-header.tsx:263`): the `h1` holds a
            // button that renames, a Tab stop with the shared ring (`message-timeline.tsx`,
            // `.session-title-rename > button`).
            let b = row().key("title-button").role("button").dir(rune::Direction::Auto).label(title_of(info)).h(28.0).px(4.0).center_y().min_w(0.0).shrink().radius(6.0).focus_default(p).hover_motion(INSTANT, INSTANT);
            let b = b.hover(p.hover).press(p.pressed).on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                s.begin_rename(&action);
            });
            // Keep the entrance on a stable layer when a server rename replaces
            // the words mid-flight. The button and its hit area stay in place.
            let words = if s.kernel.slots.get(&crate::session_menu::MENUS).generating(s.checkout.active_untracked(), &info.id) {
                session_view::working::shimmer(s, p, &title_of(info), CRUMB).key("title-generating")
            } else {
                crate::title_change::title(&s.diag.knobs, &format!("title-{}", info.id), title_of(info), CRUMB, p.text)
            };
            // Only later renames get the blur crossfade. The initial title enters with its layer.
            let words = if launch { words.transition(rune::Transition::none()) } else { words };
            let b = b.child(crumb(row().key("title-ink").min_w(0.0).shrink().child(words), launch, beat));
            let t = row().key("title").dir(rune::Direction::Auto).role("heading").level(1).label(title_of(info)).min_w(0.0).shrink().child(b);
            crate::session_menu::on(t, target)
        }
    };
    // While its menu is open the `…` keeps its pressed wash and base ink (`[data-expanded]`,
    // `icon-button.css`), dropping hover; the title takes none.
    let dots = el().key("header-more").role("button").label_static(t!("common.moreOptions")).expanded(marked).size(28.0, 28.0).radius(6.0).center().focus_default(p).hover_motion(INSTANT, INSTANT)
        .menu_button("header-more", move |s: &mut App, tx: &mut Tx| crate::session_menu::open(s, dots_target.clone(), "header-more", tx))
        .child(crumb(icon(&ic::OUTLINE_DOTS, 16.0).color(if marked { p.icon } else { p.icon_muted }), launch, beat));
    let dots = if marked { dots.fill(p.pressed) } else { dots.hover(p.hover).press(p.pressed) };
    vec![title, dots]
}
