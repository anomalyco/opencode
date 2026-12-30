//! The running-work activity popover (`session-activity-panel`) above the composer capsule.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{El, KeyEvent, PointerEvent, Transition, Tx, col, el, row, text};
use rune_knobs::Knobs;
use rustc_hash::FxHashMap;
use session_view::focus::FocusExt;
use session_view::palette::{Elevate as _, Pal};
use session_view::popover::ViewportWindow;
use session_view::style::UI;
use session_view::virtual_key::{with_prefixed_key, with_u64_key};

mod nest;

pub(crate) use nest::{NestRow, guides as nest_guides, indent as nest_indent};

use crate::{PANEL_PAD, PANEL_RADIUS, PANEL_W, ROW_RADIUS, Running, Shell, SubagentModel, SubagentsHost, activity, ancestors, cache, jobs, marks, open_child, panel_clock, panel_row, shells, shells_view};

const PANEL_MIN_W: f32 = 240.0;
/// Desktop's `max-height: min(270px, …)`.
const PANEL_MAX_H: f32 = 270.0;
/// Height of the divider between subagents and scripts/media/shells (`py(4.0)` + 1 pt rule).
const SEP_H: f32 = 9.0;

thread_local! {
    static SPAN_W_CACHE: Cell<Option<(u64, f32)>> = const { Cell::new(None) };
    static LAST_HOVER_POINTER: Cell<Option<[f32; 2]>> = const { Cell::new(None) };
    static LAST_HOVER_SESSION: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// The capsule's list (`session-activity-panel`): a floating menu above the capsule, start
/// edges aligned, one 28pt row per running subagent with its model's provider logo (or fallback kind mark, `marks`), a named agent's badge
/// (none for the default `general`), its task in muted text, and its run time in a shared
/// right-aligned 11pt trailing column, then one per background script or shell with its mark
/// and command. Nested subagents, scripts, script shells, and script media jobs sit indented
/// under the row that started them, with a curved hairline rail and branch in the gutter. The task fills the space before the trailing column and fades out where it's
/// cut once the menu reaches [`PANEL_W`], the width a shell's panel opens at, so a list with
/// shells in it opens at that width and drilling in doesn't jump. Hovering a row swaps its run
/// time for a Stop pill pinned to the same right edge that asks once more before it stops
/// anything (`shells_view::end`). Past 270pt the rows scroll inside the menu, fading only where
/// rows hide under its edge, and nothing draws outside it. Its corners are concentric with the
/// rows' (`PANEL_PAD` + `ROW_RADIUS`), the lit row on `row_active` as every popover's is.
pub fn panel<H: SubagentsHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    if !host.shells().activity.is_open() { return None; }
    if host.shells().activity.is_detail() { return shells_view::panel(host, p, id); }
    let layout = prepare_panel_layout(host, id)?;
    let clock = panel_clock(host);
    let scroll_key = ["activity-scroll-", id].concat();
    let window = ViewportWindow::read_if_overflow(&scroll_key, "activity-list", layout.total_h, PANEL_MAX_H);
    let slot_count = layout.entries.len() + layout.top_media.len() + layout.top_shells.len() + usize::from(layout.has_sep);
    let mut list = WindowedList::new(window, slot_count);
    for row in layout.rows.iter() {
        match layout.entries[row.index] {
            PanelEntry::Subagent(i) => {
                let it = &layout.items[i];
                list.push(layout.row_h, || build_subagent_row(host, p, id, it, row, clock, layout.time_w));
            }
            PanelEntry::Script(i) => {
                let sc = &layout.scripts[i];
                list.push(layout.row_h, || shells_view::script_row(host, p, sc, row, layout.time_w));
            }
            PanelEntry::Shell(i) => {
                let sh = &layout.shell_items[i];
                list.push(layout.row_h, || shells_view::row_of(host, p, sh, Some(row), layout.time_w));
            }
            PanelEntry::Media(i) => {
                let m = &layout.media[i];
                list.push(layout.row_h, || shells_view::media_row(host, p, m, Some(row), layout.time_w));
            }
        }
    }
    if layout.has_sep {
        list.push(SEP_H, || el().key("activity-sep").w_full().py(4.0).child(session_view::popover::divider(p, "rule")));
    }
    for &i in &layout.top_media {
        let m = &layout.media[i];
        list.push(layout.row_h, || shells_view::media_row(host, p, m, None, layout.time_w));
    }
    for &i in &layout.top_shells {
        let sh = &layout.shell_items[i];
        list.push(layout.row_h, || shells_view::row_of(host, p, sh, None, layout.time_w));
    }
    // `MenuScroll` (`activity-chips.tsx:214`). What it holds comes in with the list, not on fades
    // of its own.
    let mut viewport = col().w_full().h(layout.h).scroll_margin(PANEL_PAD).instant_changes();
    if layout.overflows { viewport = viewport.scroll_edge_fade(12.0); }
    // Opt out of GPU pose-only scroll so `window_layout_with` wakes on band crossings.
    if window.is_some() { viewport = viewport.on_scroll_offset(|_| {}); }
    let rows = session_view::scroller::scroller(scroll_key)
        .bar(session_view::scroller::Bar::MenuScroll)
        .build::<H>(p, viewport, list.finish());
    Some(build_panel_frame(host.knobs(), p, id, layout.width, layout.label, rows).on_press(|_: &mut H| {}))
}

struct WindowedList {
    children: Vec<El>,
    window: Option<ViewportWindow>,
    y: f32,
    slot: usize,
    skipped: Option<(usize, f32)>,
}

impl WindowedList {
    fn new(window: Option<ViewportWindow>, count: usize) -> Self {
        let cap = if window.is_some() { count.min(32) } else { count };
        Self { children: Vec::with_capacity(cap), window, y: PANEL_PAD, slot: 0, skipped: None }
    }

    fn push(&mut self, h: f32, build: impl FnOnce() -> El) {
        let (cur, top) = (self.slot, self.y);
        self.slot += 1;
        self.y += h;
        if !self.window.is_none_or(|w| w.contains(top, h)) {
            match &mut self.skipped {
                Some((_, gap_h)) => *gap_h += h,
                None => self.skipped = Some((cur, h)),
            }
            return;
        }
        self.flush_gap();
        self.children.push(build());
    }

    fn flush_gap(&mut self) {
        if let Some((first, gap_h)) = self.skipped.take() {
            let gap = with_u64_key("activity-gap-", first as u64, |k| el().key(k)).w_full().h(gap_h).transition(Transition::none());
            self.children.push(gap);
        }
    }

    fn finish(mut self) -> El {
        self.flush_gap();
        col().key("activity-list").w_full().padding(PANEL_PAD).children(self.children)
    }
}

#[derive(Clone, Copy)]
enum PanelEntry {
    Subagent(usize),
    Script(usize),
    Shell(usize),
    Media(usize),
}

struct PanelLayout {
    items: Rc<[Running]>,
    entries: Vec<PanelEntry>,
    /// Rows in depth-first order so each nested subagent, script, script shell or script media
    /// job follows the row that started it.
    rows: Vec<nest::NestRow>,
    scripts: Vec<jobs::Script>,
    media: Vec<jobs::Media>,
    shell_items: Vec<Shell>,
    /// Indices into `media` and `shell_items` for rows with no script parent, drawn below the
    /// divider.
    top_media: Vec<usize>,
    top_shells: Vec<usize>,
    has_sep: bool,
    row_h: f32,
    time_w: f32,
    width: f32,
    total_h: f32,
    h: f32,
    overflows: bool,
    label: String,
}

/// Keep the same width from list to detail, leaving Rune's 8pt popover margin on both sides.
pub(crate) fn panel_width() -> f32 {
    rune::memo::window_width().map_or(PANEL_W, |w| (w - 16.0).clamp(0.0, PANEL_W))
}

#[cfg(target_arch = "wasm32")]
fn shells_view_ready() -> bool { shells::split_bridge::is_ready() }
#[cfg(not(target_arch = "wasm32"))]
fn shells_view_ready() -> bool { true }

fn span_cache_key(stamp: (u64, u64), font_epoch: u64, system_fonts: bool, locale: (&'static str, u64), items: &[Running], media: &[jobs::Media]) -> u64 {
    let mut items_h = DefaultHasher::new();
    items.len().hash(&mut items_h);
    for it in items { (it.agent.as_str(), it.label.as_str(), it.depth).hash(&mut items_h); }
    let mut media_h = DefaultHasher::new();
    media.len().hash(&mut media_h);
    for m in media { (m.file.as_str(), m.model.as_deref(), m.progress.as_deref()).hash(&mut media_h); }
    let mut h = DefaultHasher::new();
    (stamp, font_epoch, system_fonts, locale, items_h.finish(), media_h.finish()).hash(&mut h);
    h.finish()
}

fn measure_span_raw(items: &[Running], media: &[jobs::Media]) -> (f32, bool) {
    let (mut max_w, mut all_finite) = (0.0f32, true);
    // Parley shapes an empty string as a synthetic space for caret metrics (`full_width()` > 0),
    // so an unguarded `measure("")` would count a ghost width. Check finiteness per measurement
    // before `f32::max`, which otherwise silently discards an individual `NaN` against `0.0`.
    for it in items {
        let name = subagent_name(it);
        let badge = if name.is_empty() { 0.0 } else {
            let bw = shells_view::badge_w(&name);
            all_finite &= bw.is_finite();
            bw + 6.0
        };
        let lw = if it.label.is_empty() { 0.0 } else { rune::text::measure(&it.label, &[], UI, None).0 };
        all_finite &= lw.is_finite();
        max_w = max_w.max(nest::indent(it.depth) + badge + lw);
    }
    for m in media {
        let fw = if m.file.is_empty() { 0.0 } else { rune::text::measure(&m.file, &[], shells_view::COMMAND, None).0 };
        all_finite &= fw.is_finite();
        let dw = shells_view::media_detail(m).map_or(0.0, |d| {
            let w = if d.is_empty() { 0.0 } else { rune::text::measure(&d, &[], UI, None).0 };
            all_finite &= w.is_finite();
            6.0 + w
        });
        max_w = max_w.max(nest::ROW_PAD + fw + dw);
    }
    (max_w, all_finite && max_w.is_finite())
}

fn cached_span_w(items: &[Running], media: &[jobs::Media]) -> f32 {
    let Some(stamp) = rune::text::metrics_stamp().filter(|_| shells_view_ready()) else { return measure_span_raw(items, media).0; };
    let (font_epoch, system_fonts) = (rune::text::font_epoch(), rune::text::system_fonts_enabled());
    let locale = (opencode_i18n::locale().id(), opencode_i18n::I18N.locale_revision());
    let key = span_cache_key(stamp, font_epoch, system_fonts, locale, items, media);
    if let Some(w) = SPAN_W_CACHE.try_with(Cell::get).ok().flatten().and_then(|(k, w)| (k == key).then_some(w)) { return w; }
    let (w, all_finite) = measure_span_raw(items, media);
    let fresh = all_finite
        && shells_view_ready()
        && rune::text::metrics_stamp() == Some(stamp)
        && rune::text::font_epoch() == font_epoch
        && rune::text::system_fonts_enabled() == system_fonts
        && (opencode_i18n::locale().id(), opencode_i18n::I18N.locale_revision()) == locale;
    if fresh { SPAN_W_CACHE.try_with(|c| c.set(Some((key, w)))).ok(); }
    w
}

fn prepare_panel_layout(host: &dyn SubagentsHost, id: &str) -> Option<PanelLayout> {
    let items = cache::running_subagents_rc(host, id);
    let scripts = jobs::scripts(host, id);
    let media = jobs::media(host, id);
    let shell_items: Vec<Shell> = shells::running_for(host, id).into_iter().cloned().collect();
    if items.is_empty() && scripts.is_empty() && media.is_empty() && shell_items.is_empty() { return None; }
    let clock = panel_clock(host);
    let session_row: FxHashMap<&str, usize> = items.iter().enumerate().map(|(i, it)| (it.session.as_str(), i)).collect();
    let script_row: FxHashMap<&str, usize> = scripts.iter().enumerate().map(|(i, sc)| (sc.id.as_str(), i)).collect();
    let script_call: FxHashMap<(&str, &str), usize> = scripts
        .iter()
        .enumerate()
        .filter(|(_, sc)| !sc.call.is_empty())
        .map(|(i, sc)| ((sc.session.as_str(), sc.call.as_str()), items.len() + i))
        .collect();
    let mut script_nodes = Vec::with_capacity(scripts.len());
    for sc in &scripts {
        let parent = ancestors(host, &sc.session)
            .take_while(|a| *a != id)
            .find_map(|a| session_row.get(a).copied());
        let depth = if sc.session == id {
            0
        } else {
            parent.map_or_else(
                || ancestors(host, &sc.session).position(|a| a == id).map_or(0, |steps| steps.min(u8::MAX as usize) as u8),
                |p| items[p].depth.saturating_add(1),
            )
        };
        script_nodes.push((parent, depth));
    }
    let mut entries = Vec::with_capacity(items.len() + scripts.len() + media.len() + shell_items.len());
    let mut nodes = Vec::with_capacity(items.len() + scripts.len() + media.len() + shell_items.len());
    for (i, it) in items.iter().enumerate() {
        let script_parent = host
            .session_info(&it.session)
            .and_then(|info| info.codemode_run())
            .and_then(|run| script_row.get(run).copied());
        let (parent, depth) = if let Some(si) = script_parent {
            (Some(items.len() + si), script_nodes[si].1.saturating_add(1))
        } else {
            let parent = ancestors(host, &it.session)
                .skip(1)
                .take_while(|a| *a != id)
                .find_map(|a| session_row.get(a).copied());
            (parent, it.depth)
        };
        let model = host.subagent_model(&it.session);
        let (glyph, box_size) = marks::subagent_mark(model.as_ref().and_then(|m| m.provider_icon));
        let mark_bottom = (panel_row() - box_size) * 0.5 + marks::ink_bottom(glyph, box_size);
        entries.push(PanelEntry::Subagent(i));
        nodes.push(nest::Node { parent, depth, started: it.started, mark_bottom });
    }
    let (script_glyph, script_box) = marks::kind_mark(activity::Kind::Script);
    let script_mark_bottom = (panel_row() - script_box) * 0.5 + marks::ink_bottom(script_glyph, script_box);
    for (i, sc) in scripts.iter().enumerate() {
        let (parent, depth) = script_nodes[i];
        entries.push(PanelEntry::Script(i));
        nodes.push(nest::Node { parent, depth, started: sc.started, mark_bottom: script_mark_bottom });
    }
    // Media jobs a script invoked sit under that script's row; jobs without a script parent stay
    // in the separate section below the divider.
    let mut top_media = Vec::new();
    let media_mark_bottom = |kind: activity::Kind| {
        let (glyph, box_size) = marks::kind_mark(kind);
        (panel_row() - box_size) * 0.5 + marks::ink_bottom(glyph, box_size)
    };
    let (image_mark_bottom, video_mark_bottom) = (media_mark_bottom(activity::Kind::Image), media_mark_bottom(activity::Kind::Video));
    for (i, m) in media.iter().enumerate() {
        let parent = (!m.call.is_empty())
            .then(|| script_call.get(&(m.session.as_str(), m.call.as_str())).copied())
            .flatten();
        let Some(parent) = parent else {
            top_media.push(i);
            continue;
        };
        entries.push(PanelEntry::Media(i));
        nodes.push(nest::Node {
            parent: Some(parent),
            depth: nodes[parent].depth.saturating_add(1),
            started: m.started,
            mark_bottom: if m.kind == jobs::MediaKind::Image { image_mark_bottom } else { video_mark_bottom },
        });
    }
    // Shells a script invoked sit under that script's row; shells without a script parent stay in
    // the separate section below the divider.
    let (shell_glyph, shell_box) = marks::kind_mark(activity::Kind::Shell);
    let shell_mark_bottom = (panel_row() - shell_box) * 0.5 + marks::ink_bottom(shell_glyph, shell_box);
    let mut top_shells = Vec::new();
    for (i, sh) in shell_items.iter().enumerate() {
        let parent = (!sh.call.is_empty())
            .then(|| script_call.get(&(sh.session.as_str(), sh.call.as_str())).copied())
            .flatten();
        let Some(parent) = parent else {
            top_shells.push(i);
            continue;
        };
        entries.push(PanelEntry::Shell(i));
        nodes.push(nest::Node {
            parent: Some(parent),
            depth: nodes[parent].depth.saturating_add(1),
            started: sh.started,
            mark_bottom: shell_mark_bottom,
        });
    }
    // Effective depths follow the visible parent links (script-spawned agents deepen their own subtree).
    for _ in 0..nodes.len() {
        let mut changed = false;
        for i in 0..nodes.len() {
            let Some(parent) = nodes[i].parent else { continue };
            let next = nodes[parent].depth.saturating_add(1);
            if next != nodes[i].depth {
                nodes[i].depth = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let rows = nest::rows(&nodes);
    let starts = items.iter().map(|it| it.started).chain(scripts.iter().map(|sc| sc.started)).chain(media.iter().map(|m| m.started)).chain(shell_items.iter().map(|sh| sh.started));
    let time_w = shells_view::max_time_w(clock, starts);
    // A list with scripts or shells opens as wide as the detail panel, so drilling in doesn't
    // jump; skip measuring labels and commands whose natural width would be discarded.
    let width = if scripts.is_empty() && shell_items.is_empty() {
        let span = cached_span_w(&items, &media);
        // Panel inset 4 + hairline 0.5, the row's right inset 4, then the nesting inset, mark,
        // the task and the shared trailing column, 6 after the mark and 2
        // (`6 + END_GAP_EXTRA`) before the column.
        let natural = 2.0 * (PANEL_PAD + 0.5) + nest::ROW_PAD + 16.0 + 6.0 + span + 6.0 + shells_view::END_GAP_EXTRA + shells_view::panel_end_w(time_w);
        natural.clamp(PANEL_MIN_W, PANEL_W).ceil().min(panel_width())
    } else {
        panel_width()
    };
    let n = entries.len() + top_media.len() + top_shells.len();
    let has_sep = !entries.is_empty() && (!top_media.is_empty() || !top_shells.is_empty());
    let row_h = panel_row();
    let total_h = n as f32 * row_h + if has_sep { SEP_H } else { 0.0 } + 2.0 * PANEL_PAD;
    let label = activity::summary(items.len(), scripts.len() + media.len(), jobs::media_count(&media), shell_items.len()).label;
    Some(PanelLayout { items, entries, rows, scripts, media, shell_items, top_media, top_shells, has_sep, row_h, time_w, width, total_h, h: total_h.min(PANEL_MAX_H), overflows: total_h > PANEL_MAX_H + 0.5, label })
}

/// The agent's name in its column: none for the default `general` agent (`events::agent_name`).
fn subagent_name(it: &Running) -> String {
    session_view::activity::events::agent_name(Some(&it.agent)).unwrap_or_default()
}

fn build_subagent_row<H: SubagentsHost + 'static>(host: &H, p: &Pal, id: &str, it: &Running, nesting: &nest::NestRow, clock: i64, time_w: f32) -> El {
    let (parent, child, title, agent) = (id.to_owned(), it.session.clone(), it.label.clone(), it.agent.clone());
    let (visible, hover, stop_key) = (child.clone(), child.clone(), child.clone());
    let (name, model) = (subagent_name(it), host.subagent_model(&it.session));
    let ms = (it.started > 0).then(|| clock - it.started);
    let end_el = shells_view::end(host, p, &it.session, activity::Kind::Subagent, ms, time_w);
    let lead = marks::subagent_lead(p, model.as_ref().and_then(|m| m.provider_icon), marks::subagent_dot(host, p, &it.session), it.idle);
    let end_el = if it.idle { end_el.opacity(0.6) } else { end_el };
    build_subagent_row_shell(p, it, nesting, name, model.as_ref(), lead, end_el)
        .on_visible(move |s: &mut H, on, tx: &mut Tx| prefetch_on_visible(s, &visible, on, tx))
        .on_pointer_move_local(move |s: &mut H, ev: PointerEvent, tx: &mut Tx| prefetch_on_pointer_move(s, &hover, ev, tx))
        .on_press(move |s: &mut H, tx: &mut Tx| open_child_instant(s, &parent, &child, &title, &agent, tx))
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| shells_view::stop_on_delete(s, &stop_key, activity::Kind::Subagent, ev, tx))
}

fn build_subagent_row_shell(p: &Pal, it: &Running, nesting: &nest::NestRow, name: String, model: Option<&SubagentModel>, leading: El, end_el: El) -> El {
    let label = if name.is_empty() { it.label.clone() } else { format!("{name} {}", it.label) };
    let mut r = with_prefixed_key("sub-", &it.session, |k| row().key(k))
        .role("menuitem").label(label).w_full().h(panel_row()).pl(nest::indent(nesting.depth)).pr(nest::ROW_PAD).gap(6.0).center_y().radius(ROW_RADIUS)
        .focus_default(p).hover(p.row_active).hover_group_focus().children(nest::guides(p, nesting)).child(leading)
        .children((!name.is_empty()).then(|| {
            let badge = session_view::popover::badge(p, &name).key("agent");
            if it.idle { badge.opacity(0.6) } else { badge }
        }))
        .child(text(it.label.clone()).key("label").dir(rune::Direction::Auto).font(UI).color(if it.idle { p.faint } else { p.muted }).truncate_fade_width(shells_view::TITLE_FADE_EM).grow(1.0).shrink().min_w(0.0))
        .child(end_el);
    if let Some(m) = model {
        let mut tip = match &m.variant {
            Some(v) => format!("{} {}", m.name, opencode_kit::model::capitalize(v)),
            None => m.name.clone(),
        };
        if let Some(provider) = m.provider.as_deref().filter(|pr| !pr.is_empty() && !m.name.starts_with(*pr)) {
            tip = format!("{tip} · {provider}");
        }
        let side = if opencode_i18n::direction() == opencode_i18n::Direction::Rtl { rune::Side::Right } else { rune::Side::Left };
        r = r.help(tip).help_side(side);
    }
    r
}

fn build_panel_frame(knobs: &Knobs, p: &Pal, id: &str, width: f32, label: String, rows: El) -> El {
    let frame = with_prefixed_key("activity-panel-", id, |k| col().key(k)).role("menu").label(label);
    with_prefixed_key("activity-chip-", id, |anchor| frame.above(anchor, 8.0))
        .w(width).radius(PANEL_RADIUS)
        .fill(p.layer1).elevate(p.floating).clip_soft(0.0)
        .transition(session_view::popover::motion::transition(knobs, rune::Side::Top, rune::Align::Start))
        .child(rows)
}

/// A row coming on screen prefetches its session; one scrolling within the list asks nothing more.
fn prefetch_on_visible(host: &mut dyn SubagentsHost, id: &str, on: bool, tx: &mut Tx) {
    tx.live_only();
    if on { host.prefetch_session(id); }
}

/// Prefetches a row once per hover transition across finite window coordinates, skipping
/// stationary or duplicate moves during scrolling and repeated moves within the same row.
fn prefetch_on_pointer_move(host: &mut dyn SubagentsHost, id: &str, ev: PointerEvent, tx: &mut Tx) {
    tx.live_only();
    let at = [ev.window_x, ev.window_y];
    if !at[0].is_finite() || !at[1].is_finite() { return; }
    if !LAST_HOVER_POINTER.try_with(|c| c.replace(Some(at)) != Some(at)).unwrap_or(false) { return; }
    let scope = host.server_scope();
    let changed = LAST_HOVER_SESSION
        .try_with(|c| {
            let Ok(mut slot) = c.try_borrow_mut() else { return false };
            if slot.as_ref().is_some_and(|(sc, sid)| sid.as_str() == id && host.same_server_scope(sc, scope)) {
                return false;
            }
            *slot = Some((scope.to_owned(), id.to_owned()));
            true
        })
        .unwrap_or(false);
    if changed { host.prefetch_session(id); }
}

fn open_child_instant(host: &mut dyn SubagentsHost, parent: &str, child: &str, title: &str, agent: &str, tx: &mut Tx) {
    tx.instant();
    open_child(host, parent, child, title, agent, tx);
}
