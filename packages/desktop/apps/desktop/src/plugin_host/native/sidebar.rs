//! `ui.panelSidebar`: the frame Review and Files share (`SessionReviewV2`, `SessionFilePanelV2`):
//! the file sidebar at the panel's start or end, resized by a handle on its inner edge (a double
//! click resets it), the panel's content beside it, and the tree toggle pinned at the panel's
//! top corner on the sidebar's side. Whether the sidebar shows, how wide it is and which edge it
//! sits on are one preference every panel shares, as Desktop's `PanelSidebar`
//! (`createPanelSidebar`, `review-panel-v2`), which ⌘\ toggles.
//!
//! Unlike Desktop, an open file's tree is not persisted across launches: it starts shut, the
//! Open file launcher forces its tree open, picking a file from the Files sidebar or Open file
//! launcher keeps the wide-panel tree open, and opening a file directly from the timeline (or
//! triggering the tree toggle) closes it. Review's tree keeps Desktop's persisted preference.

use std::cell::Cell;

use rustc_hash::FxHashMap;

use opencode_i18n::t;
use opencode_ui::virtual_key::with_stack_key_parts;
use rune::{Align, Cursor, Drag, El, KeyEvent, Phase, PointerPress, PopupAnchor, Tx, col, el, row};
use rune_kit::headless::split_drag::{
    self, DragDirection, SplitDragConfig, SplitDragEffect, SplitDragEffects, SplitDragEvent,
    SplitDragState,
};
use rune_psychoscript::NodeArgs;

use super::p;
use crate::App;
use crate::keymap::Bind;
use crate::popup::{self, Item, Menu};
use crate::review::chrome;

/// `SESSION_REVIEW_V2_SIDEBAR_WIDTH_*`.
pub const DEFAULT_W: f32 = 240.0;
pub const MIN_W: f32 = 200.0;
pub const MAX_W: f32 = 480.0;
/// Below this panel width (`MIN_W` + a usable main column), `ui.panelSidebar` switches to a
/// single-pane view instead of squeezing the file sidebar and main pane side by side.
pub const SINGLE_PANE_W: f32 = 420.0;
/// Live bucket step while dragging `ui.panelSidebar`'s inner divider; endpoint hits (`min`/`max`)
/// and pointer release (`Phase::Up`) always commit the exact dragged width.
const DRAG_STEP_PX: f32 = 4.0;
const MOVE_EPSILON: f32 = 0.25;

/// The edge of the panel the sidebar sits on (`sidebarSide`): the inline start (left in a
/// left-to-right layout) or the inline end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Side {
    #[default]
    Start,
    End,
}

impl Side {
    pub fn name(self) -> &'static str {
        match self {
            Side::Start => "start",
            Side::End => "end",
        }
    }

    pub fn parse(name: &str) -> Side {
        if name == "end" { Side::End } else { Side::Start }
    }
}

/// Which single pane shows while `ui.panelSidebar` is narrower than [`SINGLE_PANE_W`], keeping
/// the user's wide-window [`PanelSidebar::opened`] preference intact across resizes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NarrowPane {
    #[default]
    Main,
    Sidebar,
}

/// Per-window isolated `PanelSidebar` states for third-party `ui.panelSidebar({ id })` nodes
/// whose `id` is neither `"files"` nor `"review"` (zero `struct App` fields).
#[derive(Default)]
pub struct PluginPanelSidebars {
    pub map: FxHashMap<String, PanelSidebar>,
}

/// Kernel slot storing isolated third-party `ui.panelSidebar` state keyed by `"{plugin}:{id}"`.
pub static PLUGIN_PANEL_SIDEBARS: opencode_kernel::Slot<PluginPanelSidebars> =
    opencode_kernel::Slot::new();

pub fn reap_plugin(app: &mut App, plugin: &str) {
    let Some(slot) = app.kernel.slots.try_get_mut(&PLUGIN_PANEL_SIDEBARS) else { return };
    let prefix = format!("{plugin}:");
    slot.map.retain(|k, _| !k.starts_with(&prefix));
}

pub fn estimated_bytes(app: &App) -> usize {
    let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_PANEL_SIDEBARS) else { return 0 };
    let mut total = slot.map.capacity().saturating_mul(std::mem::size_of::<String>() + std::mem::size_of::<PanelSidebar>() + 1);
    for k in slot.map.keys() {
        total = total.saturating_add(k.capacity());
    }
    total
}

fn with_sidebar_mut<R>(app: &mut App, custom_key: Option<&str>, f: impl FnOnce(&mut PanelSidebar, bool) -> R) -> R {
    match custom_key {
        Some(key) => {
            let slot = app.kernel.slots.get_mut(&PLUGIN_PANEL_SIDEBARS);
            let entry = slot.map.entry(key.to_owned()).or_default();
            f(entry, false)
        }
        None => f(&mut app.workspace_panes.panel_sidebar, true),
    }
}

/// Which panel's tree: whether it shows is kept apart for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tree {
    Review,
    Files,
}

impl Tree {
    /// The tree `ui.panelSidebar({ id })` draws: Files' for `files`, Review's otherwise.
    pub fn of_panel(id: &str) -> Tree {
        if id == "files" { Tree::Files } else { Tree::Review }
    }

    /// The tree a plugin's `Layout.PanelSidebar` reads: Files' for the built-in `file` plugin.
    pub fn of_plugin(plugin: &str) -> Tree {
        if plugin == "file" { Tree::Files } else { Tree::Review }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PanelSidebar {
    /// Whether Review's tree shows in a wide panel (Desktop's persisted `sidebarOpened`).
    pub review_opened: bool,
    /// Whether the tree beside an open file shows in a wide panel; never persisted. Opens when a
    /// file is picked in the Files sidebar or Open file launcher, and closes only on the tree
    /// toggle or when a file is opened directly from the timeline (`App::file_tab_opening`).
    pub files_tree_shown: bool,
    /// The width the user dragged it to; the default until then.
    pub width: Option<f32>,
    pub side: Side,
    /// Active single pane when the panel is narrower than [`SINGLE_PANE_W`].
    pub narrow_pane: NarrowPane,
    /// Untracked drag state machine stepped via `Tracked::untracked` on `Down` and intra-bucket
    /// `Move` frames so sub-bucket pointer travel never bumps `Tracked<PanelSidebar>`.
    drag: Cell<SplitDragState>,
    /// Pre-drag `Option<f32>` width saved on press so cancel restores `None` or the prior width.
    drag_was: Cell<Option<f32>>,
}

impl Default for PanelSidebar {
    fn default() -> Self {
        Self {
            review_opened: true,
            files_tree_shown: false,
            width: None,
            side: Side::Start,
            narrow_pane: NarrowPane::Main,
            drag: Cell::new(SplitDragState::Idle),
            drag_was: Cell::new(None),
        }
    }
}

impl PanelSidebar {
    /// The preference kept across launches (Desktop's `Persist.global("review-panel-v2")`:
    /// `sidebarOpened`, `sidebarWidth` within its bounds, and `sidebarSide`).
    pub fn load() -> Self {
        let v = crate::storage::json("opencode.global.dat", "review-panel-v2").unwrap_or_default();
        Self {
            review_opened: v["sidebarOpened"].as_bool().unwrap_or(true),
            files_tree_shown: false,
            width: v["sidebarWidth"].as_f64().map(|w| (w as f32).clamp(MIN_W, MAX_W)),
            side: Side::parse(v["sidebarSide"].as_str().unwrap_or_default()),
            narrow_pane: NarrowPane::Main,
            drag: Cell::new(SplitDragState::Idle),
            drag_was: Cell::new(None),
        }
    }

    fn save(&self) {
        // As the app's other preferences: a person's run, or a harness run that may write
        // (`--harness-writes` in a root of its own).
        if crate::attended() {
            crate::storage::set_json("opencode.global.dat", "review-panel-v2", &serde_json::json!({ "sidebarOpened": self.review_opened, "sidebarWidth": self.width.unwrap_or(DEFAULT_W), "sidebarSide": self.side.name() }));
        }
    }

    /// Whether a panel of width `pane_w` is too narrow to show sidebar and main side by side.
    pub fn is_single_pane(pane_w: f32) -> bool {
        pane_w > 0.0 && pane_w < SINGLE_PANE_W
    }

    /// Whether `tree` shows in a wide panel.
    pub fn opened(&self, tree: Tree) -> bool {
        match tree {
            Tree::Review => self.review_opened,
            Tree::Files => self.files_tree_shown,
        }
    }

    /// Whether `tree` shows for a panel of width `pane_w`.
    pub fn is_opened(&self, tree: Tree, pane_w: f32) -> bool {
        if Self::is_single_pane(pane_w) {
            self.narrow_pane == NarrowPane::Sidebar
        } else {
            self.opened(tree)
        }
    }

    pub fn toggle(&mut self, tree: Tree) {
        match tree {
            Tree::Review => {
                self.review_opened = !self.review_opened;
                self.save();
            }
            Tree::Files => self.files_tree_shown = !self.files_tree_shown,
        }
    }

    /// Toggles `tree` for a panel of width `pane_w`: flips the transient narrow pane below
    /// [`SINGLE_PANE_W`] without clobbering the persisted wide-window preference.
    pub fn toggle_for(&mut self, tree: Tree, pane_w: f32) {
        if Self::is_single_pane(pane_w) {
            self.narrow_pane = match self.narrow_pane {
                NarrowPane::Main => NarrowPane::Sidebar,
                NarrowPane::Sidebar => NarrowPane::Main,
            };
            return;
        }
        self.toggle(tree);
    }

    /// Returns a narrow single-pane sidebar to its main view after picking a file.
    pub fn close_narrow(&mut self) {
        self.narrow_pane = NarrowPane::Main;
    }

    /// Puts the sidebar on `side`, for every side panel (`PanelSidebar.move`).
    pub fn move_to(&mut self, side: Side) {
        if self.side != side {
            self.side = side;
            self.save();
        }
    }

    fn drag_config(at: Side) -> SplitDragConfig {
        let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
        SplitDragConfig::points()
            .direction(DragDirection::from_reversed((at == Side::End) ^ rtl))
            .bucket_step(Some(DRAG_STEP_PX))
            .epsilon(MOVE_EPSILON)
    }

    fn step_drag(&self, event: SplitDragEvent, cfg: &SplitDragConfig) -> SplitDragEffects {
        let mut st = self.drag.get();
        let effects = split_drag::step(&mut st, event, cfg);
        self.drag.set(st);
        effects
    }

    /// Whether the inner sidebar resize handle is actively being dragged.
    #[inline]
    pub fn is_dragging(&self) -> bool {
        self.drag.get().is_active()
    }

    /// Resets any active drag and clears the stored custom width back to the default.
    pub fn reset_width(&mut self) {
        let _ = self.step_drag(SplitDragEvent::Reset { value: DEFAULT_W }, &SplitDragConfig::points());
        self.drag_was.set(None);
        if self.width.take().is_some() {
            self.save();
        }
    }
}

/// The logical width of the active `ui.panelSidebar` panel: the currently rendering panel's
/// width during render, else the last rendered `panelSidebar` width, else the side region's width.
pub(crate) fn current_panel_width(app: &App) -> f32 {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let active = plugins.panel_width.get();
    if active > 0.0 {
        return active;
    }
    let last = plugins.last_sidebar_panel_w.get();
    if last > 0.0 {
        return last;
    }
    let laid_w = app.kernel.slots.get(&crate::panels::SIDE).laid_w.get();
    app.side_width(laid_w)
}

/// Expected logical width of Review's rendered diff pane inside a `ui.panelSidebar` panel of
/// width `panel_w`, subtracting any open file tree sidebar (`plugins/review/panel.js`).
/// Returns `0.0` when `panel_w` is unknown or the narrow single-pane sidebar covers the diff.
pub(crate) fn review_diff_pane_width(app: &App, panel_w: f32) -> f32 {
    if !panel_w.is_finite() || panel_w <= 0.0 {
        return 0.0;
    }
    let st = rune::Tracked::untracked(&app.workspace_panes.panel_sidebar);
    if PanelSidebar::is_single_pane(panel_w) {
        return if st.is_opened(Tree::Review, panel_w) { 0.0 } else { panel_w };
    }
    if !st.opened(Tree::Review) {
        return panel_w;
    }
    let max_w = (panel_w * 0.6).clamp(MIN_W, MAX_W);
    let sidebar_w = st.width.filter(|w| w.is_finite()).unwrap_or(DEFAULT_W).clamp(MIN_W, max_w);
    (panel_w - sidebar_w).max(0.0)
}

fn toggle(s: &mut App, tree: Tree, tx: &mut Tx) {
    let pane_w = current_panel_width(s);
    toggle_for_width(s, tree, pane_w, tx);
}

fn toggle_for_width(s: &mut App, tree: Tree, pane_w: f32, tx: &mut Tx) {
    tx.instant();
    s.workspace_panes.panel_sidebar.toggle_for(tree, pane_w);
    crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
}

/// "Sidebar position" on a right-click of the sidebar or its toggle, or `Shift+F10` on the
/// toggle (`SessionFilePanelV2SideMenu`, `packages/session-ui/src/v2/components/session-file-panel-v2.tsx:96-117`,
/// `opencode#66372`): Left and Right, the physical edges, so right is the end edge left to right
/// and the start edge right to left. A text field in the sidebar keeps its own menu.
fn open_side_menu_at(s: &mut App, anchor: PopupAnchor, custom_key: Option<String>, tx: &mut Tx) {
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let side = match custom_key.as_deref() {
        Some(k) => s.kernel.slots.untracked(&PLUGIN_PANEL_SIDEBARS).map.get(k).map_or(Side::Start, |st| st.side),
        None => s.workspace_panes.panel_sidebar.side,
    };
    let right = (side == Side::End) != rtl;
    let edges = Menu::new(t!("ui.sessionReviewV2.sidebarPosition"))
        .item(Item::new("left", t!("ui.sessionReviewV2.sidebarPosition.left")).radio(!right))
        .item(Item::new("right", t!("ui.sessionReviewV2.sidebarPosition.right")).radio(right));
    let menu = Menu::new(t!("ui.sessionReviewV2.sidebarPosition"))
        .align(Align::Start)
        .submenu("position", t!("ui.sessionReviewV2.sidebarPosition"), edges);
    tx.instant();
    popup::open(s, menu, anchor, tx, move |s: &mut App, picked, tx| {
        let right = match picked {
            Some("left") => false,
            Some("right") => true,
            _ => return,
        };
        tx.instant();
        let next = if right != rtl { Side::End } else { Side::Start };
        with_sidebar_mut(s, custom_key.as_deref(), |st, persist| {
            if st.side != next {
                st.side = next;
                if persist { st.save(); }
            }
        });
        crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
    });
}

/// ⌘\ while a panel with the sidebar shows (Review, a file).
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // Under a New tab page the tab is still the active one, but its tree isn't drawn.
    if !Bind::TreeToggle.matches_tx(ev, tx) || !(app.is_review_active() || app.active_file_tab().is_some()) || app.new_tab_covers_active() {
        return false;
    }
    let tree = match app.active_file_tab() {
        Some((_, Some(_))) => Tree::Files,
        // The Open file launcher's tree is locked open.
        Some((_, None)) => return false,
        None => Tree::Review,
    };
    toggle(app, tree, tx);
    true
}

fn finite_pos_f32(a: &NodeArgs, key: &str, default: f32) -> f32 {
    a.number(key)
        .filter(|n| n.is_finite())
        .map(|n| (n as f32).max(0.0))
        .filter(|n| n.is_finite())
        .unwrap_or(default)
}

/// `ui.panelSidebar(props, { sidebar, main })`.
pub fn view(a: &mut NodeArgs) -> Result<El, String> {
    crate::plugin_host::cx::read(crate::plugin_host::cx::Dep::Sidebar);
    crate::plugin_host::cx::with_app(|app| {
        let pal = p(a);
        let min = finite_pos_f32(a, "minWidth", MIN_W).max(MIN_W.min(1.0));
        let max = finite_pos_f32(a, "maxWidth", MAX_W).max(min);
        let default = finite_pos_f32(a, "width", DEFAULT_W);
        let mut children = std::mem::take(&mut a.children).into_iter();
        let (side, main) = (children.next().unwrap_or_else(el), children.next().unwrap_or_else(el));
        let id = a.string("id").unwrap_or("panel");
        let custom_key = (id != "files" && id != "review").then(|| {
            let owner = crate::plugin_host::cx::rendering().unwrap_or_default();
            format!("{owner}:{id}")
        });
        let pane_w = current_panel_width(app);
        rune::Tracked::untracked(&app.plugins).last_sidebar_panel_w.set(pane_w);
        let single_pane = PanelSidebar::is_single_pane(pane_w);
        let locked = a.flag("locked");
        let tree = Tree::of_panel(id);
        let (opened_raw, raw_w, at) = match custom_key.as_deref() {
            Some(k) => match app.kernel.slots.untracked(&PLUGIN_PANEL_SIDEBARS).map.get(k) {
                Some(st) => (st.is_opened(Tree::Review, pane_w), st.width, st.side),
                None => (!single_pane, None, Side::Start),
            },
            None => {
                let st = &app.workspace_panes.panel_sidebar;
                (st.is_opened(tree, pane_w), st.width, st.side)
            }
        };
        let opened = opened_raw || locked;
        let w = raw_w.filter(|w| w.is_finite()).unwrap_or(default).clamp(min, max);
        // Official `session-review-v2.css` sets `overflow: hidden` on body, sidebar, and preview
        // so content never bleeds across panes when the panel narrows.
        let mut body = with_stack_key_parts(&[id, "-body"], |k| row().key(k))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .clip_soft(0.0);
        let main = with_stack_key_parts(&[id, "-main"], |k| col().key(k))
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .clip_soft(0.0)
            .child(main);
        // `session-review-v2-sidebar`: its width holds its 1 pt `border-base` inner edge, which takes
        // its room from the contents (`border-inline-end`, border-box; `border-inline-start` on the
        // end edge), so the tree ends inside it.
        let edge = match at {
            Side::Start => [0.0, 1.0, 0.0, 0.0],
            Side::End => [0.0, 0.0, 0.0, 1.0],
        };
        let sidebar = opened.then(|| {
            // Only pointer right-clicks open the sidebar-position menu on the sidebar body;
            // keyboard `Shift+F10` inside the sidebar (such as the filter field) keeps its own menu
            // (`packages/session-ui/src/v2/components/session-file-panel-v2.tsx:35,96`, `opencode#66372`).
            let base = with_stack_key_parts(&[id, "-sidebar"], |k| col().key(k))
                .h_full()
                .fill(pal.bg_base)
                .clip_soft(0.0)
                .on_secondary_press({
                    let ck = custom_key.clone();
                    move |s: &mut App, at: PointerPress, tx: &mut Tx| {
                        if !tx.by_keys() {
                            open_side_menu_at(s, at.into(), ck.clone(), tx);
                        }
                    }
                });
            // Below `SINGLE_PANE_W`, the sidebar takes the full panel width in place of `main`
            // instead of splitting two unusable columns side by side.
            if single_pane {
                base.w_full().grow(1.0).min_w(0.0).child(side)
            } else {
                base.w(w).border_sides(edge, pal.border).border_layout().child(side)
            }
        });
        if single_pane {
            body = if let Some(sidebar) = sidebar { body.child(sidebar) } else { body.child(main) };
        } else {
            // On the end edge the body is `row-reverse`: tree, toggle, border and handle all swap sides.
            body = match at {
                Side::Start => body.children(sidebar).child(main),
                Side::End => body.child(main).children(sidebar),
            };
            // The resize handle lies over the edge, above the content beside it.
            if opened {
                let resize_inputs = (w.to_bits(), min.to_bits(), max.to_bits(), at);
                body = body.child(with_stack_key_parts(
                    &[id, "-sidebar-resize"],
                    |k| {
                        rune::memo(k, resize_inputs, || {
                            handle(w, min, max, at, custom_key.clone())
                        })
                    },
                ));
            }
        }
        let toggle_key = with_stack_key_parts(
            &[id, "-tree-toggle"],
            crate::plugin_host::icons::intern,
        );
        with_stack_key_parts(&[id, "-panel"], |k| col().key(k))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .corners([0.0, 0.0, 10.0, 10.0])
            .fill(pal.bg_base)
            .child(body)
            .child(
                chrome::sidebar_toggle(&pal, toggle_key, opened, locked, at == Side::End, {
                    let ck = custom_key.clone();
                    move |s: &mut App, tx: &mut Tx| {
                        if let Some(k) = ck.as_deref() {
                            tx.instant();
                            with_sidebar_mut(s, Some(k), |st, _| {
                                if PanelSidebar::is_single_pane(pane_w) {
                                    st.narrow_pane = match st.narrow_pane {
                                        NarrowPane::Main => NarrowPane::Sidebar,
                                        NarrowPane::Sidebar => NarrowPane::Main,
                                    };
                                } else {
                                    st.review_opened = !st.review_opened;
                                }
                            });
                            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
                        } else {
                            toggle_for_width(s, tree, pane_w, tx);
                        }
                    }
                })
                    .on_secondary_press(move |s: &mut App, at: PointerPress, tx: &mut Tx| {
                        let anchor = if tx.by_keys() { PopupAnchor::Key(toggle_key.to_owned()) } else { at.into() };
                        open_side_menu_at(s, anchor, custom_key.clone(), tx);
                    }),
            )
    })
    .ok_or_else(|| "ui.panelSidebar draws only in a render".into())
}

/// Desktop's `ResizeHandle` over the sidebar's inner edge (`resize-handle.css`,
/// `session-review-v2.css`, `opencode#67765`): 8 pt wide, centred on the edge, with no hover pill.
fn handle(width: f32, min: f32, max: f32, at: Side, custom_key: Option<String>) -> El {
    let ck_dbl = custom_key.clone();
    let pinned = match at {
        Side::Start => el().pin(Some(width - 4.0), Some(0.0), None, Some(0.0)),
        Side::End => el().pin(None, Some(0.0), Some(width - 4.0), Some(0.0)),
    };
    pinned
        .w(8.0)
        .cursor(Cursor::ResizeColumn)
        .on_double_press(move |s: &mut App, tx: &mut Tx| {
            if let Some(k) = ck_dbl.as_deref() {
                tx.instant();
                with_sidebar_mut(s, Some(k), |st, _| {
                    let _ = st.step_drag(SplitDragEvent::Reset { value: DEFAULT_W }, &SplitDragConfig::points());
                    st.drag_was.set(None);
                    st.width = None;
                });
                crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
                return;
            }
            let ps_u = rune::Tracked::untracked(&s.workspace_panes.panel_sidebar);
            if ps_u.width.is_none() {
                let _ = ps_u.step_drag(SplitDragEvent::Reset { value: DEFAULT_W }, &SplitDragConfig::points());
                ps_u.drag_was.set(None);
                return tx.live_only();
            }
            tx.instant();
            s.workspace_panes.panel_sidebar.reset_width();
        })
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| {
            let cfg = PanelSidebar::drag_config(at);
            if let Some(k) = custom_key.as_deref() {
                let changed = with_sidebar_mut(s, Some(k), |st, _| match d.phase {
                    Phase::Down => {
                        let _ = st.step_drag(SplitDragEvent::press(0.0, width, min, max), &cfg);
                        st.drag_was.set(st.drag.get().is_active().then_some(st.width).flatten());
                        false
                    }
                    Phase::Move => {
                        let eff = st.step_drag(SplitDragEvent::Moved { position: d.dx }, &cfg);
                        if eff.bucket_or_bound_crossed && let Some(next) = eff.live() {
                            st.width = Some(next);
                            true
                        } else {
                            false
                        }
                    }
                    Phase::Up => {
                        let was = st.drag_was.take();
                        let ev = if d.cancelled() { SplitDragEvent::Cancel } else { SplitDragEvent::Release };
                        match st.step_drag(ev, &cfg).effect {
                            Some(SplitDragEffect::Cancel { .. }) => { st.width = was; true }
                            Some(SplitDragEffect::Commit { value, changed }) => {
                                if changed { st.width = split_drag::clamp_value(value, min, max).or(st.width); }
                                true
                            }
                            _ => false,
                        }
                    }
                });
                if changed {
                    tx.instant();
                    crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
                } else {
                    tx.live_only();
                }
                return;
            }
            let ps_u = rune::Tracked::untracked(&s.workspace_panes.panel_sidebar);
            match d.phase {
                Phase::Down => {
                    let was = ps_u.width;
                    let _ = ps_u.step_drag(SplitDragEvent::press(0.0, width, min, max), &cfg);
                    ps_u.drag_was.set(ps_u.drag.get().is_active().then_some(was).flatten());
                    tx.live_only();
                }
                Phase::Move => {
                    let effects = ps_u.step_drag(SplitDragEvent::Moved { position: d.dx }, &cfg);
                    if effects.bucket_or_bound_crossed
                        && let Some(next) = effects.live()
                    {
                        tx.instant();
                        s.workspace_panes.panel_sidebar.width = Some(next);
                    } else {
                        tx.live_only();
                    }
                }
                Phase::Up => {
                    let was = ps_u.drag_was.take();
                    let event = if d.cancelled() { SplitDragEvent::Cancel } else { SplitDragEvent::Release };
                    let mut commit = false;
                    let mut width_mutated = false;
                    match ps_u.step_drag(event, &cfg).effect {
                        Some(SplitDragEffect::Cancel { .. }) => {
                            if ps_u.width.map(f32::to_bits) != was.map(f32::to_bits) {
                                let ps = &mut *s.workspace_panes.panel_sidebar;
                                ps.width = was;
                                ps.save();
                                commit = true;
                                width_mutated = true;
                            }
                        }
                        Some(SplitDragEffect::Commit { value, changed }) => {
                            let target = if changed {
                                split_drag::clamp_value(value, min, max).or(ps_u.width)
                            } else {
                                ps_u.width
                            };
                            let moved = ps_u.width.map(f32::to_bits) != target.map(f32::to_bits);
                            if moved || target.map(f32::to_bits) != was.map(f32::to_bits) {
                                let ps = &mut *s.workspace_panes.panel_sidebar;
                                ps.width = target;
                                ps.save();
                                commit = true;
                                width_mutated = moved;
                            }
                        }
                        _ => {}
                    }
                    let review_changed = if width_mutated {
                        s.clear_deferred_review_pane_widths();
                        false
                    } else {
                        s.sync_settled_review_pane_widths()
                    };
                    if commit || review_changed {
                        tx.instant();
                    } else {
                        tx.live_only();
                    }
                }
            }
        })
}
