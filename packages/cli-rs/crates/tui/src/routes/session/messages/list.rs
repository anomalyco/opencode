//! Window the transcript from the tail. A store update refreshes the rows owned by changed messages; scrolling toward
//! the head loads older pages.
//!
//! The window is bounded on both sides: a move that mounts rows on one side of the view drops the rows more than
//! [`MARGIN`] past the other side, so memory follows the rows near the view, not every row the reader passed.
//! What the reader opened in a row stays in [`Toggles`], so a dropped row comes back as they left it.
//!
//! What the transcript remembers is one [`Model`]. A render plans over the model and the store, applies the plan to
//! the widgets with the model not borrowed, so a widget callback that re-enters finds no borrow, then commits it.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

use opencode_api::generated::{
    AgentInfo, ModelInfo, ModelRef, SessionInboxInfo, SessionInfo, SessionMessageAssistant,
    SessionMessageAssistantContentItem, SessionMessageAssistantFinish, SessionMessageCompaction,
    SessionStructuredError,
};
use opencode_local::cli_config::{Markdown as MarkdownMode, Resolved, TurnTokens, Visibility};
use opencode_plugin::claim::ToolClaims;
use opencode_store::location::{Catalog, Location};
use opencode_store::{Keep, LoadMore, MAX_MESSAGES, MessageKey, PAGE_SIZE, Parts, State, Window};
use opencode_tui_ui::markdown::CodeBlockRenderers;
use opencode_tui_ui::theme::ThemeMode;
use opencode_tui_ui::tool_info::ToolKind;
use opentui::input::MouseEventKind;
use opentui::syntax::SyntaxTheme;
use opentui::widget::{ScrollCause, ScrollEdge};

use super::super::find::{self, FindPart, FindPartId, FindPartKey};
use super::super::find_view::{FindHandle, FindSnapshot};
use super::super::tools;
use super::{assistant, background, compaction, errors, footer, reasoning, revert, shell, skill, user};
use crate::prelude::*;
use crate::routes::session::{grouping, quiet};

/// Shows the work the verbosity hides or folds, in this view, or folds it again.
const ACTIVITY: &str = "session.details";
pub const TAIL_ROWS: usize = 40;
pub const BACKFILL_CHUNK: usize = 60;
/// The rows, by weight, the window keeps past the edge of the view it moves away from.
pub const MARGIN: usize = BACKFILL_CHUNK;

#[derive(Clone)]
pub struct Transcript(Rc<Inner>);

/// The row a tab keeps while the reader is away from the bottom. Its message is kept by ID: the session may be read
/// again under new keys before the tab shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollAnchor {
    pub message: String,
    pub row: RowKey,
    pub screen_y: f64,
    /// The navigation slack below the rows then, the most a restore adds back.
    pub slack: f64,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct RowSettings {
    conceal: bool,
    tps: bool,
    turn_tokens: Option<TurnTokens>,
    image_preview: bool,
    /// The `rich_media` flag.
    rich_media: bool,
    folded_media: bool,
    hide_thinking: bool,
}

impl RowSettings {
    fn read(config: &Resolved, rich_media: bool) -> Self {
        let session = config.info.session.clone().unwrap_or_default();
        Self {
            conceal: session.markdown.unwrap_or(MarkdownMode::Rendered) == MarkdownMode::Rendered,
            tps: config.tps,
            turn_tokens: config
                .info
                .debug
                .as_ref()
                .and_then(|debug| debug.turn_tokens)
                .filter(|tokens| *tokens != TurnTokens::Enabled(false)),
            image_preview: crate::media::transcript_media(&config.info, rich_media),
            rich_media,
            folded_media: session.folded_media.unwrap_or(false),
            hide_thinking: session.thinking.unwrap_or(Visibility::Hide) == Visibility::Hide,
        }
    }
}

struct Inner {
    root: View,
    scroll: ScrollBox,
    hint: Text,
    hint_row: View,
    background: background::Hint,
    revert: revert::Banner,
    /// The open group's or compaction's header over the first line, while the real one is above the view.
    stuck: grouping::Stuck,
    limits: errors::LimitWatch,
    tui: Weak<Tui>,
    this: Weak<Inner>,
    /// A refit waits for the end of this layout round.
    refit_queued: Cell<bool>,
    renderers: CodeBlockRenderers,
    claims: ToolClaims,
    groups: Rc<grouping::Settings>,
    toggles: Toggles,
    model: RefCell<Model>,
    look: RefCell<Look>,
    /// The mounted rows by key: a render's plan builds and drops them.
    rows: RefCell<HashMap<RowKey, Row>>,
    /// Off-window rows pinned while Find has an active query matching a plugin-claimed fence,
    /// adopted into `rows` when the window moves over them and dropped when Find closes.
    find_pinned: RefCell<HashMap<RowKey, Row>>,
    find_pinned_keys: RefCell<HashSet<RowKey>>,
    hooks: RefCell<Hooks>,
    find: RefCell<FindHandle>,
    /// The line held in place through the frames that lay a change out.
    line: RefCell<Option<LinePin>>,
    /// What Quiet's live line reads beside its reply, until the session's family, asks or background work change.
    around: Cell<Option<quiet::Around>>,
}

/// What the transcript registered, released when it drops.
#[derive(Default)]
struct Hooks {
    layer: Option<Disposer>,
    settings: Option<Disposer>,
    /// The terminal resize handler, which pins the reader's row before the layout.
    resize: Option<HandlerId>,
    /// The layout handler, which places the pinned group header.
    layout: Option<HandlerId>,
    /// The plugin viewport.
    published: Option<opencode_plugin::behave::Publication>,
    /// See [`Transcript::on_placed`].
    placed: Option<Rc<dyn Fn()>>,
    /// See [`Transcript::on_regroup`].
    regroup: Option<Rc<dyn Fn()>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let hooks = self.hooks.get_mut();
        if let Some(tui) = self.tui.upgrade() {
            dispose(&tui, hooks.layer.take());
            for id in [hooks.resize.take(), hooks.layout.take()].into_iter().flatten() {
                tui.app.remove_handler(id);
            }
            let dropped = self.rows.get_mut().len() + self.find_pinned.get_mut().len();
            self.find_pinned.get_mut().clear();
            crate::features::release::dropped(&tui.app, dropped);
        }
    }
}

/// Unregisters the transcript's layer. A command may drop the view while the keymap runs it, so the layer goes
/// afterwards.
fn dispose(tui: &Tui, layer: Option<Disposer>) {
    if let Some(layer) = layer {
        tui.app.defer(move |_| drop(layer));
    }
}

/// What the transcript remembers between renders.
#[derive(Default)]
struct Model {
    session: Option<SessionID>,
    location: Option<Location>,
    settings: RowSettings,
    /// The rows, oldest first. Shared, so rows update from them while the model is not borrowed.
    specs: Rc<Vec<Spec>>,
    weights: Vec<usize>,
    /// Each visible message's key and [`shape`] at the last render, by position.
    shapes: Vec<(MessageKey, u64)>,
    /// The visible messages have no idle marker (`legacy`), at the last render.
    legacy: bool,
    /// The keys of the scroll box's children, in order.
    mounted: Vec<RowKey>,
    /// The rows of each message, by index in the specs.
    refs: HashMap<MessageKey, Vec<usize>>,
    start: Start,
    /// Where the mounted window ends when it stops before the newest row (`visibleRowsEnd`): `session.first` mounts
    /// the head only, and a move up drops the rows far below the view.
    end: Option<End>,
    /// Set when rows mount above the window, so the reader's rows stay in place.
    pin: Option<Pin>,
    /// Set when the terminal resizes away from the bottom, holding the reader's top row through layout and refit.
    resize: Option<ResizePin>,
    /// Monotonic counter identifying the active [`ResizePin`] across `after_layout` callbacks.
    resize_gen: u64,
    /// Counts the times a toggle stopped following, so only the latest one's release after layout follows again.
    holds: u64,
    /// The height of the rows dropped and of the bodies of groups closed since the last layout, and the frame number
    /// then. The content's rect still counts them, so a pin set before the next layout takes them off.
    dropped: Option<(u64, f32)>,
    /// The height of the rows dropped above the view since the last layout, and the frame number then, so a same-frame
    /// resize anchors against the kept rows' future positions.
    dropped_above: Option<(u64, f32)>,
    /// An older page is loading.
    loading_older: bool,
    /// The newer read loading, and the callers waiting for its page.
    loading_newer: Option<(u64, Vec<Waiter>)>,
    /// Counts the newer reads, so one a cancel ended does nothing when it lands.
    newer_reads: u64,
    /// Counts the moves of the window to another page (`Home`) or to the tail: an older page that lands after one is not
    /// the window's to mount.
    moves: u64,
    /// The move the older page loading serves.
    older_move: u64,
    /// The reader reached the loaded top while an older page loaded: it lands for them, whoever asked for it.
    older_waiting: bool,
    /// The loaded messages stop short of the newest, at the last render: the window's end is not the tail.
    detached: bool,
    /// Message navigation or its slack holds the view, so the bottom it reaches is not the tail.
    navigating: bool,
    /// The height of that slack, below the rows.
    slack: f32,
    /// The oldest loaded message at the last group-boundary page request, while a turn is cut.
    boundary: Option<String>,
    /// Message count at the last page read for Quiet's rows that stop short of the view.
    filled: Option<usize>,
    /// The loaded messages at the last render, while older pages remain.
    older: Option<usize>,
    width: Option<u16>,
    /// The width the rows lay out in once laid out: the content view less its right padding.
    rows: Option<u16>,
    /// The right padding `session.scrollbar` puts on the scroll box's wrapper and content.
    padding: u16,
    /// Counts the renders.
    revision: u64,
    /// Number of preceding messages at this window start and revision.
    above: Option<(u64, Start, u32)>,
    /// The row indices a patch updates, kept between patches for their buffer.
    stale: Vec<usize>,
}

/// A caller waiting for the newer page loading, told whether it published.
type Waiter = Box<dyn FnOnce(&Tui, bool)>;

/// What rows paint with: the theme's colors and syntax, and the shortcuts read at the keymap revision kept beside them.
struct Look {
    paint: Rc<Paint>,
    keys: (u64, Rc<Keys>),
}

/// A render's outcome, worked out from the model and the store before any widget is touched.
struct Plan {
    specs: Vec<Spec>,
    weights: Vec<usize>,
    legacy: bool,
    /// The mounted rows, as a range of `specs`.
    window: Range<usize>,
    /// The keys of the rows in `window`.
    wanted: HashSet<RowKey>,
    /// Set when rows mount above the first mounted one.
    pin: Option<Pin>,
}

/// What rows ask of the transcript.
pub enum RowEvent {
    /// A claim's view at a paint changed which row shows one of the message's parts: its rows render again.
    Switched(MessageKey),
    /// A claimed row whose top is at `top` on screen changed height by `grown`.
    Reflowed { top: f64, grown: f32 },
    /// The reader opened or closed a group or a compaction, whose header keeps its line if `held` gives its row. One
    /// that closed takes `closed` rows of body with it.
    Toggled { held: Option<RowKey>, closed: f32 },
    /// A top-level group's body was laid out, so the group's header and body have their places in this layout round.
    Placed,
}

/// Where rows send their [`RowEvent`]s.
#[derive(Clone)]
pub struct Events(Weak<Inner>);

impl Events {
    pub fn send(&self, event: RowEvent) {
        if let Some(inner) = self.0.upgrade() {
            inner.receive(event);
        }
    }
}

/// What the reader opened in the session's rows, by a key each widget takes from what it shows, so that a row the
/// window drops and builds again opens as they left it. Groups keep theirs in [`grouping::Settings`].
#[derive(Clone, Default)]
pub struct Toggles(Rc<RefCell<HashSet<String>>>);

impl Toggles {
    /// A closed switch, until it has a key the reader opened.
    pub fn switch(&self) -> Switch {
        Switch { toggles: self.clone(), key: RefCell::default() }
    }
}

/// One widget's open state in [`Toggles`].
pub struct Switch {
    toggles: Toggles,
    key: RefCell<String>,
}

impl Switch {
    /// Names what the widget shows, once it knows: a tool call's ID, a message's, with what it opens.
    pub fn key(&self, key: String) {
        if *self.key.borrow() != key {
            *self.key.borrow_mut() = key;
        }
    }

    pub fn get(&self) -> bool {
        let key = self.key.borrow();
        !key.is_empty() && self.toggles.0.borrow().contains(key.as_str())
    }

    /// Opens a closed switch or closes an open one, and returns whether it is open. A switch without a key stays shut.
    pub fn flip(&self) -> bool {
        let key = self.key.borrow();
        if key.is_empty() {
            return false;
        }
        let mut open = self.toggles.0.borrow_mut();
        if open.remove(key.as_str()) {
            return false;
        }
        open.insert(key.clone());
        true
    }
}

struct Paint {
    theme: Theme,
    syntax: Arc<SyntaxTheme>,
    thinking_syntax: Arc<SyntaxTheme>,
    /// The categorical colors at step 400, each once: an agent without a color of its own takes one by position.
    palette: Vec<Color>,
}

impl Paint {
    fn new(theme: Theme) -> Self {
        let syntax = opencode_tui_ui::code::syntax_theme(&theme);
        let mut palette = Vec::new();
        for color in theme.categorical().iter().map(|scale| scale.step(400)) {
            if !palette.contains(&color) {
                palette.push(color);
            }
        }
        Self { thinking_syntax: Arc::new(thinking_syntax(&syntax, theme.text.muted)), syntax, theme, palette }
    }
}

/// The content height before rows mounted above, and the frame it is from.
struct Pin {
    height: f32,
    frame: u64,
}

impl Pin {
    /// Whether the frame that lays out the new rows is still to come or running.
    fn live(&self, frame: u64) -> bool {
        frame <= self.frame + 1
    }
}

/// The row held at the top of the view through a terminal resize (`ScrollBox.anchor`).
///
/// The resize's layout and the deferred `refit` after it rewrap rows above and at the anchor; `ScrollBox` clamps the
/// offset to the new content height before child resize handlers run, so holding the anchor scrolls to its absolute
/// target rather than applying incremental deltas.
struct ResizePin {
    anchor: RowKey,
    /// `anchor` top minus `scroll_top` before the resize: `>= 0` when the row starts at or below the viewport top,
    /// `< 0` when scrolled `-screen_y` rows into the row.
    screen_y: f64,
    /// `anchor`'s height before the resize, to keep proportional position when a mid-row scroll rewraps.
    height: f32,
    /// `anchor`'s latest `y` in `content`, snapped on `anchor`'s resize and shifted by height changes of rows above.
    y: f64,
    /// `anchor`'s latest height, paired with `y` when a row above changes without `anchor` itself resizing.
    current_height: f32,
    /// Mounted rows above `anchor`, for `refit` frames where a row above changes height without `anchor` resizing.
    above: HashSet<RowKey>,
    frame: u64,
    generation: u64,
}

impl ResizePin {
    /// Whether the resize's layout and deferred `refit` frames are still to come or running.
    fn live(&self, frame: u64) -> bool {
        frame <= self.frame + 2
    }

    /// Scroll offset that keeps `anchor` at its pre-resize viewport row, scaling a mid-row scroll proportionally when
    /// the anchor row itself rewraps.
    fn target(&self, y: f64, height: f32) -> f64 {
        let offset = if self.screen_y < 0.0 && self.height > 0.0 && height != self.height {
            let into = (-self.screen_y * f64::from(height) / f64::from(self.height)).round();
            -into.min(f64::from((height - 1.0).max(0.0)))
        } else {
            self.screen_y
        };
        (y - offset).max(0.0)
    }
}

/// A row kept on its line of the view while the rows around it change, as the hidden work shows or folds.
#[derive(Clone, Copy)]
struct LinePin {
    row: RowKey,
    /// The row's top below the view's top.
    y: f64,
    frame: u64,
}

impl LinePin {
    fn live(&self, frame: u64) -> bool {
        frame <= self.frame + 2
    }
}

/// The end of a window that stops before the newest row. It follows its last row by key, since an older page or a
/// regrouping moves the rows' indices.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// Before the row at this index of the rows the next render plans.
    Index(usize),
    /// After this row; the index after it at the last render stands in while the row is gone.
    After(RowKey, usize),
}

impl End {
    fn index(self, specs: &[Spec]) -> usize {
        match self {
            Self::Index(index) => index,
            Self::After(key, index) => specs.iter().position(|spec| spec.key() == key).map_or(index, |at| at + 1),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Start {
    /// The newest [`TAIL_ROWS`], following appends while the reader stays at the bottom.
    #[default]
    Tail,
    Top,
    Row(RowKey),
}

impl Transcript {
    pub fn new(tui: &Tui) -> Self {
        let app = &tui.app;
        let theme = tui.page();
        let scroll = ScrollBox::new(app)
            .grow(1.0)
            .basis(Length::Auto)
            .sticky(true)
            .sticky_start(ScrollEdge::Bottom)
            .scrollbars(false)
            // The rows are a plain column (no grow, auto margin, or percent height), so a frame lays out only the rows
            // that changed.
            .layout_mode(LayoutMode::List);
        crate::media::Media::watch_scroll(tui, &scroll);
        let hint = Text::new(app, "Loading session history…").fg(theme.text.feedback.info.base).visible(false);
        let status = View::new(app).row().height(1).shrink(0.0).justify(Justify::End).child(&hint);
        let root = View::new(app).column().grow(1.0).basis(Length::Auto).min_height(0).child(&scroll).child(&status);
        let background = background::Hint::new(tui, &theme);
        let revert = revert::Banner::new(tui, &theme);
        scroll.add(background.root());
        scroll.add(revert.root());
        // In the box's wrapper, which does not scroll: the wheel over it still reaches the box.
        let stuck = grouping::Stuck::new(app, tui.live_theme());
        scroll.wrapper_view().add(stuck.root());
        let inner = Rc::new_cyclic(|this| Inner {
            root,
            scroll,
            hint,
            hint_row: status.clone(),
            background,
            revert,
            stuck,
            limits: errors::LimitWatch::default(),
            tui: tui.weak(),
            this: this.clone(),
            refit_queued: Cell::new(false),
            renderers: crate::plugins::host::code_blocks(tui),
            claims: crate::plugins::host::tool_claims(tui),
            groups: grouping::Settings::new(&tui.settings.info()),
            toggles: Toggles::default(),
            model: RefCell::new(Model {
                settings: RowSettings::read(&tui.config(), tui.rich_media()),
                ..Model::default()
            }),
            look: RefCell::new(Look { paint: Rc::new(Paint::new(theme)), keys: (u64::MAX, Rc::default()) }),
            rows: RefCell::default(),
            find_pinned: RefCell::default(),
            find_pinned_keys: RefCell::default(),
            hooks: RefCell::default(),
            find: RefCell::default(),
            line: RefCell::default(),
            around: Cell::new(None),
        });
        inner.install(tui);
        Self(inner)
    }

    pub fn root(&self) -> &View {
        &self.0.root
    }

    pub fn sync(&self, tui: &Tui, session: &SessionID, changes: &Changes) {
        if self.0.model.borrow().session.as_ref() != Some(session) {
            self.0.model.borrow_mut().session = Some(session.clone());
            *self.0.groups.expanded.borrow_mut() = tui.tabs.expanded_groups(&session.0);
            self.0.toggles.0.borrow_mut().clear();
            self.0.around.set(None);
            self.clear_find_pinned(tui);
        }
        self.0.locate(tui, session);
        // Quiet shows the prose and its live line; with the hidden work revealed, its rows read what the others' do.
        let low = self.0.groups.quiet();
        let tail = low && !self.0.groups.revealed.get();
        // The rows read the location's agents and models, what the local selection reads, and, a shell's rows, its
        // shells.
        let (catalogs, shells) = self.0.model.borrow().location.as_ref().map_or((false, false), |location| {
            let shells = changes.location_parts(location, Parts::catalogs(&[Catalog::Shell]));
            (changes.location_parts(location, crate::local::READS), shells)
        });
        // Quiet's rows show the user's own commands alone.
        let shell_rows = shells
            && tui.data.read(|state| {
                let messages = state.messages(session);
                if tail {
                    messages.iter().any(|message| matches!(message, SessionMessageInfo::Shell(_)))
                } else {
                    reads_shells(messages)
                }
            });
        let pending = changes.has(session, Touched::PENDING);
        // A tool row waiting on a permission request takes the warning color.
        let permissions = changes.has(session, Touched::PERMISSIONS);
        // A subagent row spins while its child session runs, and the last reply's footer waits for the family's work:
        // a member's status or jobs, or the family changing (a member that registers or goes touches the root's info).
        // Quiet's live line also counts the session's own work and gives way to a member's permission request or
        // question, which the prompt's dock shows.
        let family = Touched::INFO | Touched::STATUS | Touched::JOBS;
        let member = match low {
            true => Touched::STATUS | Touched::JOBS | Touched::PERMISSIONS | Touched::FORMS,
            false => Touched::STATUS | Touched::JOBS,
        };
        let children = changes.any(family | member)
            && tui.data.read(|state| {
                changes.has(state.root(session), family)
                    || state.family(session).iter().any(|id| (low || id != session) && changes.has(id, member))
            });
        // Quiet's live line also says whether the session runs or waits for an answer, and counts its shells in every
        // location, also one it left.
        let own = low && changes.has(session, Touched::STATUS | Touched::FORMS);
        let counted = low && changes.any_location_parts(Parts::catalogs(&[Catalog::Shell]));
        if children || own || permissions || counted {
            self.0.around.set(None);
        }
        // Without its hidden work, only Quiet's live line and the error footers read the family's work.
        let live = children || own || counted && !shell_rows;
        let rows = changes.has(session, Touched::SHAPE | Touched::INFO)
            || catalogs
            || shell_rows
            || pending
            || permissions
            || live && !tail;
        let content = changes.has(session, Touched::CONTENT);
        let live = live && tail;
        if !rows && (!content || self.0.patch(tui, session, changes)) && (!live || self.0.update_tail(tui, session)) {
            return;
        }
        let force = rows || live;
        let changed: Vec<MessageKey> = tui.data.read(|state| changes.message_keys(state, session).collect());
        self.0.render(tui, |message| force || changed.contains(&message));
    }

    /// Quiet, whose live line counts the background work in the transcript.
    pub fn quiet(&self) -> bool {
        self.0.groups.quiet()
    }

    /// Near the top of the mounted rows, mounts older ones, or loads an older page, and drops the rows far below the
    /// view.
    pub fn reveal_older(&self, tui: &Tui) -> bool {
        let inner = &self.0;
        let (_, top) = inner.scroll.scroll_position();
        if top > f64::from(inner.scroll.rect().height) {
            return false;
        }
        if inner.grow(tui, false) {
            // A page ahead loads while the reader reads the rows that mounted, so reaching the top does not wait for it.
            let model = inner.model.borrow();
            let near = grouping::rows_before(&model.weights, model.window_start(), BACKFILL_CHUNK) == 0;
            drop(model);
            if near {
                inner.load_older(tui, true);
            }
            return true;
        }
        inner.load_older(tui, false)
    }

    /// Publishes the transcript with `scroll` as its mover. Its moves, whatever moved it, and its resizes run the
    /// host's behaviors; a pointer that only moves over it does not.
    pub fn publish(&self, tui: &Tui, scroll: Rc<dyn Fn(&opencode_plugin::abi::v2::Scroll)>) {
        let read = bind!(self.0.this.clone(), |inner| inner.viewport());
        let published = opencode_plugin::behave::Published { read: Rc::new(read), scroll };
        let published = opencode_plugin::behave::publish_transcript(&tui.app, published);
        self.0.hooks.borrow_mut().published = Some(published);
        let app = tui.app.clone();
        self.0.scroll.on_scroll(move |_, _| opencode_plugin::behave::transcript_moved(&app));
        for resized in [self.0.scroll.as_any(), self.0.scroll.content_view().as_any()] {
            let app = tui.app.clone();
            resized.on_resize(move |_, _| opencode_plugin::behave::transcript_moved(&app));
        }
    }

    /// Calls `placed` once a row that opened or closed is laid out and the view has moved for it.
    pub fn on_placed(&self, placed: impl Fn() + 'static) {
        self.0.hooks.borrow_mut().placed = Some(Rc::new(placed));
    }

    /// Calls `regroup` before the hidden work shows or folds, which lays every row out anew.
    pub fn on_regroup(&self, regroup: impl Fn() + 'static) {
        self.0.hooks.borrow_mut().regroup = Some(Rc::new(regroup));
    }

    pub fn scroll(&self) -> &ScrollBox {
        &self.0.scroll
    }

    /// Pads the scroll box's wrapper and content on the right by `padding`, room for `session.scrollbar`, which the
    /// rows' width leaves out.
    pub fn pad_for_scrollbar(&self, padding: u16) {
        self.0.scroll.content_view().padding_edge(Edge::Right, padding);
        self.0.scroll.wrapper_view().padding_edge(Edge::Right, padding);
        self.0.model.borrow_mut().padding = padding;
    }

    /// The row under the transcript that holds the history hint.
    pub fn status(&self) -> &View {
        &self.0.hint_row
    }

    pub fn hint(&self) -> &Text {
        &self.0.hint
    }

    pub fn session(&self) -> Option<SessionID> {
        self.0.model.borrow().session.clone()
    }

    pub fn set_find(&self, handle: FindHandle) {
        *self.0.find.borrow_mut() = handle;
    }

    pub fn conceal(&self) -> bool {
        self.0.model.borrow().settings.conceal
    }

    pub fn renderers(&self) -> &CodeBlockRenderers {
        &self.0.renderers
    }

    pub fn syntax(&self) -> Arc<SyntaxTheme> {
        self.0.look.borrow().paint.syntax.clone()
    }

    /// Searchable transcript parts across all loaded rows (mounted and unmounted) in transcript order.
    pub fn find_parts(&self, tui: &Tui) -> Vec<FindPart> {
        let Some(session) = self.session() else { return Vec::new() };
        let specs = self.0.model.borrow().specs.clone();
        tui.data.read(|state| find::find_parts(&specs, Visible::of(state, &session).lookup))
    }

    /// Refreshes Find highlights on mounted searchable rows (`User`, `TextPart`, `Compaction`), and opens the compaction
    /// that holds the current match. The one it opened for an earlier match folds again.
    pub fn refresh_find(&self, tui: &Tui) {
        let current = self.0.find.borrow().snapshot().and_then(|find| find.current);
        *self.0.groups.found.borrow_mut() = current.map(|current| current.key.message_id);
        self.0.each_row(tui, Row::update_find, false);
    }

    /// Updates the folded compactions whose line shows another count than Find's.
    pub fn recount_compactions(&self, tui: &Tui) {
        let recount = |row: &Row, cx: &Context<'_>, spec: &Spec| match &row.body {
            Body::Compaction(view) if view.miscounts(cx) => row.update(cx, spec),
            _ => {}
        };
        self.0.each_row(tui, recount, false);
    }

    /// Leaves the compaction Find opened as if the reader had, so its match stays on screen once Find closes. One that
    /// shows without Find keeps following the settings.
    pub fn keep_found(&self, tui: &Tui) {
        let (Some(id), Some(session)) = (self.0.groups.found.take(), self.session()) else { return };
        let completed = |state: &State| {
            let message = state.message(&session, &id);
            matches!(message, Some(SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(_))))
        };
        if !self.0.groups.compaction_expanded(&id) && tui.data.read(completed) {
            self.0.groups.set_expanded(id, true);
            tui.tabs.set_expanded_groups(&session.0, self.0.groups.expanded.borrow().clone());
        }
    }

    /// Mounts `BACKFILL_CHUNK` rows on each side of the row owning `key`, unless already mounted.
    pub fn mount_find_row(&self, tui: &Tui, key: &FindPartKey) -> bool {
        self.clear_resize_pin();
        let inner = &self.0;
        let Some(session) = self.session() else { return false };
        let Some(msg_key) = tui.data.read(|state| state.transcript(&session)?.key(&key.message_id)) else {
            return false;
        };
        let target = match key.part {
            FindPartId::Message => RowKey::Message(msg_key),
            FindPartId::Text(ordinal) => RowKey::Part(msg_key, Part::Text(ordinal)),
        };
        let window = {
            let model = inner.model.borrow();
            let Some(index) = model.specs.iter().position(|spec| spec.key() == target) else { return false };
            let start = model.window_start();
            let mounted = start <= index && index < model.window_end();
            (!mounted).then(|| {
                let start = grouping::rows_before(&model.weights, index, BACKFILL_CHUNK);
                let end = grouping::rows_after(&model.weights, index, BACKFILL_CHUNK);
                let start = if start == 0 { Start::Top } else { Start::Row(model.specs[start].key()) };
                (start, (end < model.specs.len()).then_some(End::Index(end)))
            })
        };
        if let Some((start, end)) = window {
            inner.scroll.sticky(false);
            inner.show(tui, start, end);
        }
        true
    }

    /// Ensures every row in `keys` is mounted (in `rows` or in `find_pinned`) and updated with
    /// active Find state, dropping any previously pinned rows no longer in `keys`.
    pub fn pin_find_rows(&self, tui: &Tui, keys: &[FindPartKey]) {
        if keys.is_empty() {
            self.clear_find_pinned(tui);
            return;
        }
        let Some(session) = self.session() else { return };
        let wanted: HashSet<RowKey> = tui.data.read(|state| {
            let Some(transcript) = state.transcript(&session) else { return HashSet::new() };
            keys.iter()
                .filter_map(|key| {
                    let msg_key = transcript.key(&key.message_id)?;
                    Some(match key.part {
                        FindPartId::Message => RowKey::Message(msg_key),
                        FindPartId::Text(ordinal) => RowKey::Part(msg_key, Part::Text(ordinal)),
                    })
                })
                .collect()
        });
        *self.0.find_pinned_keys.borrow_mut() = wanted.clone();
        // Drop any previously pinned rows no longer needed for this query.
        let dropped = {
            let mut pinned = self.0.find_pinned.borrow_mut();
            let before = pinned.len();
            let rows = self.0.rows.borrow();
            pinned.retain(|key, _| wanted.contains(key) && !rows.contains_key(key));
            before - pinned.len()
        };
        if dropped > 0 {
            crate::features::release::dropped(&tui.app, dropped);
        }
        let (paint, key_shortcuts) = self.0.look(tui);
        let find = self.0.find.borrow().snapshot();
        let (specs, legacy) = {
            let model = self.0.model.borrow();
            (model.specs.clone(), model.legacy)
        };
        tui.data.read(|state| {
            let visible = Visible::of(state, &session);
            let cx = self.0.context(tui, state, &visible, (&paint, &key_shortcuts), legacy, find.as_ref());
            for spec in specs.iter() {
                let key = spec.key();
                if !wanted.contains(&key) {
                    continue;
                }
                if let Some(row) = self.0.rows.borrow().get(&key) {
                    row.update_find(&cx, spec);
                    continue;
                }
                if let Some(row) = self.0.find_pinned.borrow().get(&key) {
                    row.update_find(&cx, spec);
                    continue;
                }
                let row = Row::new(&cx, spec);
                self.0.hold(&row.wrapper, key);
                row.update(&cx, spec);
                self.0.find_pinned.borrow_mut().insert(key, row);
            }
        });
    }

    /// Drops all off-window rows pinned by Find.
    pub fn clear_find_pinned(&self, tui: &Tui) {
        if self.0.find_pinned_keys.borrow().is_empty() && self.0.find_pinned.borrow().is_empty() {
            return;
        }
        self.0.find_pinned_keys.borrow_mut().clear();
        let count = {
            let mut pinned = self.0.find_pinned.borrow_mut();
            let count = pinned.len();
            pinned.clear();
            count
        };
        if count > 0 {
            crate::features::release::dropped(&tui.app, count);
        }
    }

    /// Screen rect of the mounted row for `key`, if currently mounted.
    pub fn find_row_rect(&self, tui: &Tui, key: &FindPartKey) -> Option<Rect> {
        let session = self.session()?;
        let msg_key = tui.data.read(|state| state.transcript(&session)?.key(&key.message_id))?;
        let target = match key.part {
            FindPartId::Message => RowKey::Message(msg_key),
            FindPartId::Text(ordinal) => RowKey::Part(msg_key, Part::Text(ordinal)),
        };
        self.0.rows.borrow().get(&target).map(|row| row.wrapper.rect())
    }

    /// The rows outside the window are not built, so they mount in the new theme.
    pub fn restyle(&self, tui: &Tui) {
        let paint = Rc::new(Paint::new(tui.page()));
        self.0.look.borrow_mut().paint = paint.clone();
        self.0.hint.fg(paint.theme.text.feedback.info.base);
        self.0.background.restyle(&paint.theme);
        self.0.revert.restyle(&paint.theme);
        self.0.stuck.restyle();
        self.0.each_row(tui, Row::restyle, false);
    }

    /// Whether message navigation holds the view, with `slack` below the rows: the window then stays where it is, also
    /// at the bottom.
    pub fn navigating(&self, navigating: bool, slack: f64) {
        let mut model = self.0.model.borrow_mut();
        (model.navigating, model.slack) = (navigating, slack as f32);
        if navigating {
            model.start = model.held();
        }
    }

    /// Whether a terminal resize anchor is currently holding the view.
    pub fn resizing(&self) -> bool {
        self.0.resizing()
    }

    /// Releases any active resize anchor when the reader explicitly moves the view.
    pub fn clear_resize_pin(&self) {
        self.0.line.take();
        if self.0.model.borrow().resize.is_none() {
            return;
        }
        let restore = {
            let mut model = self.0.model.borrow_mut();
            model.resize.take().is_some() && model.at_end() && !model.navigating
        };
        if restore {
            self.0.scroll.sticky(true);
        }
    }

    /// Pins or follows the window after the view moved (`updateAwayFromBottom`).
    pub fn follow(&self, tui: &Tui, down: bool) {
        let inner = &self.0;
        // Newly mounted rows contribute to content size only after layout.
        if inner.mount_pinned() {
            return;
        }
        let (_, top) = inner.scroll.scroll_position();
        let content = inner.scroll.content_view().rect().height;
        let bottom = f64::from((content - inner.scroll.rect().height).max(0.0));
        let model = inner.model.borrow();
        // Only a step down reaches the bottom; after a step up the content's size may be a frame old.
        // The end of a head window is not the bottom, and nor is a navigation's slack.
        let tail = down && top >= bottom && model.at_end() && !model.navigating;
        let (next, end) = (if tail { Start::Tail } else { model.held() }, model.end);
        if model.start == next {
            return;
        }
        drop(model);
        inner.show(tui, next, end);
    }

    /// Mounts the oldest [`BACKFILL_CHUNK`] rows only, after `session.first` loaded the history; newer
    /// rows mount as the reader scrolls down.
    pub fn mount_head(&self, tui: &Tui) {
        self.clear_resize_pin();
        self.0.show(tui, Start::Top, Some(End::Index(BACKFILL_CHUNK)));
    }

    /// Mounts [`BACKFILL_CHUNK`] rows on each side of the first row of message `id`, unless that row is mounted
    /// already, for a jump to it. Returns whether the message has a row.
    pub fn mount_message(&self, tui: &Tui, id: &str) -> bool {
        self.clear_resize_pin();
        let inner = &self.0;
        // Use the store's rows even if the next sync has yet to paint them.
        inner.render(tui, |_| false);
        let Some(session) = self.session() else { return false };
        let Some(key) = tui.data.read(|state| state.transcript(&session)?.key(id)) else { return false };
        let window = {
            let model = inner.model.borrow();
            let index = model.specs.iter().position(|spec| {
                let mut shows = false;
                spec.messages(&mut |message| shows |= message == key);
                shows
            });
            let Some(index) = index else { return false };
            let start = model.window_start();
            let mounted = start <= index && index < model.window_end();
            (!mounted).then(|| {
                let start = grouping::rows_before(&model.weights, index, BACKFILL_CHUNK);
                let end = grouping::rows_after(&model.weights, index, BACKFILL_CHUNK);
                let start = if start == 0 { Start::Top } else { Start::Row(model.specs[start].key()) };
                (start, (end < model.specs.len()).then_some(End::Index(end)))
            })
        };
        if let Some((start, end)) = window {
            inner.scroll.sticky(false);
            inner.show(tui, start, end);
        }
        true
    }

    /// Mounts [`BACKFILL_CHUNK`] more rows below the window, or above it, dropping the rows far on the other side of
    /// the view, for a message navigation that found nothing among the mounted rows. Returns whether there were rows
    /// to mount.
    pub fn extend(&self, tui: &Tui, down: bool) -> bool {
        self.0.grow(tui, down)
    }

    /// The oldest and newest message of the mounted rows (see [`opencode_store::LoadMore::keep`]).
    pub fn keep(&self, tui: &Tui) -> Option<Keep> {
        self.0.keep(tui)
    }

    pub fn to_tail(&self, tui: &Tui) {
        self.clear_resize_pin();
        self.0.model.borrow_mut().moves += 1;
        self.0.hint.visible(false);
        self.0.show(tui, Start::Tail, None);
        self.0.scroll.sticky(true);
        self.0.scroll.scroll_to_bottom();
    }

    pub fn at_end(&self) -> bool {
        self.0.model.borrow().at_end()
    }

    /// The rows the background hint and the revert banner take after the transcript's rows, each with the blank row
    /// above it.
    pub fn trailing_height(&self) -> f64 {
        // A view hidden in this round still has the height of the last.
        [self.0.background.root(), self.0.revert.root()]
            .into_iter()
            .filter(|view| view.is_visible())
            .map(|view| f64::from(view.rect().height))
            .filter(|height| *height > 0.0)
            .map(|height| height + 1.0)
            .sum()
    }

    /// Fades Quiet's live line in, as the reader scrolls back down to it.
    pub fn fade_in_line(&self) {
        for row in self.0.rows.borrow().values() {
            if let Body::Tail(tail) = &row.body {
                tail.fade_in();
            }
        }
    }

    /// Whether the first line shows an open group's header, which [`Self::collapse_group`] closes.
    pub fn collapsible(&self) -> bool {
        self.0.stuck.row().is_some()
    }

    /// Closes the open group or compaction the first line shows, as a click on that line does.
    pub fn collapse_group(&self, tui: &Tui) {
        self.0.unstick(tui);
    }

    /// Whether a compaction [`Self::toggle_compaction`] opens or closes is on screen.
    pub fn shows_compaction(&self) -> bool {
        self.0.compaction().is_some()
    }

    /// Opens or closes the lowest compaction on screen, as a click on its line does, or on its copy on the first line.
    pub fn toggle_compaction(&self, tui: &Tui) {
        let Some((row, view)) = self.0.compaction() else { return };
        if self.0.stuck.row() == Some(row) {
            return self.0.unstick(tui);
        }
        view.toggle();
    }

    /// Near the bottom of the mounted rows, mounts newer ones and drops the rows far above the view. Short of the tail, a
    /// newer page loads once the window comes near the last loaded row.
    pub fn reveal_newer(&self, tui: &Tui) -> bool {
        let inner = &self.0;
        let (_, top) = inner.scroll.scroll_position();
        let viewport = f64::from(inner.scroll.rect().height);
        let content = f64::from(inner.scroll.content_view().rect().height);
        if top + viewport < content - viewport {
            return false;
        }
        let grew = inner.grow(tui, true);
        let model = inner.model.borrow();
        let near = grouping::rows_after(&model.weights, model.window_end(), BACKFILL_CHUNK) >= model.specs.len();
        drop(model);
        if near {
            inner.load_newer(tui, |_, _| {});
        }
        grew
    }

    /// Loads the next newer page while the loaded messages stop short of the tail, or waits for the one loading, then
    /// runs `done` with whether it published. Returns whether a page loads.
    pub fn load_newer(&self, tui: &Tui, done: impl FnOnce(&Tui, bool) + 'static) -> bool {
        self.0.load_newer(tui, done)
    }

    /// Forgets the newer read a cancel ended, and the callers waiting for it, so the next [`Self::load_newer`] reads.
    pub fn cancel_newer(&self) {
        self.0.model.borrow_mut().loading_newer = None;
    }

    /// Mounted rows with their message and content y, top to bottom (`anchors.messagePositions`
    /// before the per-message dedupe). Footers and token usage do not anchor.
    pub fn anchors(&self, tui: &Tui) -> Vec<(String, f64)> {
        let mut out = Vec::new();
        let rows = self.0.rows.borrow();
        for key in self.0.model.borrow().mounted.iter() {
            let row = &rows[key];
            match (key, &row.body) {
                (_, Body::Group(group)) => group.anchors(&mut out),
                (RowKey::Message(message) | RowKey::Part(message, _), _) => {
                    out.push((*message, row.wrapper.rect().screen_y))
                }
                _ => {}
            }
        }
        let origin = self.0.scroll.content_view().rect().screen_y;
        out.sort_by(|a, b| a.1.total_cmp(&b.1));
        let Some(session) = self.session() else { return Vec::new() };
        tui.data.read(|state| {
            let transcript = state.transcript(&session);
            out.iter().filter_map(|(key, y)| Some((transcript?.by_key(*key)?.id().to_owned(), y - origin))).collect()
        })
    }

    /// The row `saveScrollAnchor` keeps: the lowest one that starts at or above the view's top, or one
    /// row below it for a reply part or a group, else the first mounted row. Footers and token usage do not
    /// anchor.
    pub fn anchor(&self, tui: &Tui, slack: f64) -> Option<ScrollAnchor> {
        let (row, screen_y) = self.0.anchor()?;
        let session = self.session()?;
        let message =
            tui.data.read(|state| Some(state.transcript(&session)?.by_key(row.message()?)?.id().to_owned()))?;
        Some(ScrollAnchor { message, row, screen_y, slack })
    }

    /// The row of `anchor` in the messages shown now.
    fn row(&self, tui: &Tui, anchor: &ScrollAnchor) -> Option<RowKey> {
        let session = self.session()?;
        tui.data.read(|state| state.transcript(&session)?.key(&anchor.message)).map(|key| anchor.row.with(key))
    }

    /// The view's top that puts `anchor` back.
    pub fn anchor_top(&self, tui: &Tui, anchor: &ScrollAnchor) -> Option<f64> {
        let row = self.row(tui, anchor)?;
        let screen_y = if self.0.folded_over(&row, anchor.screen_y) { 0.0 } else { anchor.screen_y };
        Some(self.0.row_y(&row)? - screen_y)
    }

    /// Mounts [`BACKFILL_CHUNK`] rows on each side of the anchor's row (`restoreScrollPosition`). Returns whether
    /// the row exists.
    pub fn mount_around(&self, tui: &Tui, anchor: &ScrollAnchor) -> bool {
        self.clear_resize_pin();
        // Use the store's rows even if the next sync has yet to paint them.
        self.0.render(tui, |_| false);
        let Some(key) = self.row(tui, anchor) else { return false };
        let window = {
            let model = self.0.model.borrow();
            model.specs.iter().position(|spec| spec.key() == key).map(|index| {
                let start = grouping::rows_before(&model.weights, index, BACKFILL_CHUNK);
                let end = grouping::rows_after(&model.weights, index, BACKFILL_CHUNK);
                let start = if start == 0 { Start::Top } else { Start::Row(model.specs[start].key()) };
                (start, (end < model.specs.len()).then_some(End::Index(end)))
            })
        };
        let Some((start, end)) = window else { return false };
        self.0.show(tui, start, end);
        true
    }

    /// Mounts [`BACKFILL_CHUNK`] more rows below the window and keeps the rest, for a restore or an alignment whose
    /// view must reach past the window's end before it can move. Returns whether there were rows to mount.
    pub fn mount_newer(&self, tui: &Tui) -> bool {
        let model = self.0.model.borrow();
        if model.rows_end() {
            return false;
        }
        let next = grouping::rows_after(&model.weights, model.window_end(), BACKFILL_CHUNK);
        let (start, end) = (model.start, (next < model.specs.len()).then_some(End::Index(next)));
        drop(model);
        self.0.show(tui, start, end);
        true
    }

    /// Moves the loaded messages to the first page (`session.first`), or to the page that holds message `around`,
    /// unless they hold it already. The window stays until `done` mounts what loaded; a failure reaches it as the
    /// error's message alone (`toast.error`).
    pub fn load_window(
        &self,
        tui: &Tui,
        around: Option<String>,
        done: impl FnOnce(&Tui, Result<bool, String>) + 'static,
    ) {
        let Some(session) = self.session() else { return };
        let window = around.map_or(Window::First, Window::Around);
        let loaded = tui.data.read(|state| match &window {
            Window::Around(id) => state.message(&session, id).is_some(),
            _ => !has_more_history(state, &session),
        });
        self.0.model.borrow_mut().moves += 1;
        if loaded {
            return done(tui, Ok(true));
        }
        tui.app.spawn(
            tui.data.message_window(&session, window, None),
            bind!(self.0.this, |inner, _, result| {
                let Some(tui) = inner.tui.upgrade() else { return };
                done(&tui, result.map_err(|error| error.tui_message()));
            }),
        );
    }
}

/// The work the verbosity hides or folds, which `session.details` shows and folds again in this view.
impl Transcript {
    /// Shows or folds the work the verbosity hides or folds. A view at the bottom stays there; otherwise, in Quiet the
    /// prose the reader is on keeps its line, and at the others, or with no prose in view, the row at the view's top
    /// does.
    fn toggle_activity(&self, tui: &Tui) {
        let inner = &self.0;
        let groups = &inner.groups;
        // Read before navigation ends: a row navigation put on top stays there.
        let following = {
            let model = inner.model.borrow();
            model.at_end() && !model.navigating
        } && inner.scroll.scroll_position().1 >= inner.bottom().floor();
        let quiet = groups.quiet();
        // Folding Quiet's work takes its groups away, so a row that stays keeps its line.
        let folding = quiet && groups.revealed.get();
        let line = match quiet {
            true => {
                inner.prose_line().or_else(|| inner.anchor_where(|key| !folding || !matches!(key, RowKey::Group(_))))
            }
            false => inner.anchor(),
        };
        let line = line.filter(|_| !following);
        // Message navigation's slack was laid out for the rows as they were.
        let regroup = inner.hooks.borrow().regroup.clone();
        if let Some(regroup) = regroup {
            regroup();
        }
        groups.reveal();
        if let Some(session) = self.session() {
            tui.tabs.set_expanded_groups(&session.0, groups.expanded.borrow().clone());
        }
        // In Quiet the rows that stay show what they showed, but the footers, which show in full while the work does;
        // only the groups and footers that come are new. At the others the groups stay and open or fold.
        let footers: HashSet<MessageKey> = match quiet {
            true => {
                let footer = |key: &RowKey| match key {
                    RowKey::Footer(message) => Some(*message),
                    _ => None,
                };
                inner.model.borrow().mounted.iter().filter_map(footer).collect()
            }
            false => HashSet::new(),
        };
        let changed = move |message| !quiet || footers.contains(&message);
        match line {
            Some((row, y)) => self.mount_row(tui, row, y, changed),
            None => inner.render(tui, changed),
        }
    }

    /// Mounts the rows around `row` as they are now, updating those of the messages `changed` names, and keeps its top
    /// `y` rows below the view's top while they are laid out.
    fn mount_row(&self, tui: &Tui, row: RowKey, y: f64, changed: impl Fn(MessageKey) -> bool) {
        let inner = &self.0;
        self.clear_resize_pin();
        inner.scroll.sticky(false);
        *inner.line.borrow_mut() = Some(LinePin { row, y, frame: tui.app.frame_number() });
        inner.render_with(tui, changed, |model, plan, layout| {
            // A row that went holds the window by its message's first row that stays, else the window follows the tail.
            let index = plan.specs.iter().position(|spec| spec.key() == row).or_else(|| {
                let message = row.message()?;
                plan.specs.iter().position(|spec| spec.key().message() == Some(message))
            });
            (model.start, model.end) = index.map_or((Start::Tail, None), |index| {
                let start = grouping::rows_before(&plan.weights, index, BACKFILL_CHUNK);
                let end = grouping::rows_after(&plan.weights, index, BACKFILL_CHUNK);
                let start = if start == 0 { Start::Top } else { Start::Row(plan.specs[start].key()) };
                (start, (end < plan.specs.len()).then_some(End::Index(end)))
            });
            model.place(plan, layout, false);
        });
    }
}

impl Inner {
    /// The prose the reader is on, and its top below the view's: the first paragraph or prompt in view.
    fn prose_line(&self) -> Option<(RowKey, f64)> {
        let (_, top) = self.scroll.scroll_position();
        let (origin, height) = (self.scroll.content_view().rect().screen_y, f64::from(self.scroll.rect().height));
        let rows = self.rows.borrow();
        self.model.borrow().mounted.iter().find_map(|key| {
            let row = rows.get(key).filter(|row| matches!(row.body, Body::User(_) | Body::Text(_)))?;
            let rect = row.wrapper.rect();
            let y = rect.screen_y - origin - top;
            (rect.height > 0.0 && y + f64::from(rect.height) > 0.0 && y < height).then_some((*key, y))
        })
    }

    /// Puts the held line back where it was during the layout of what moved it.
    fn settle_line(&self) {
        let Some(pin) = *self.line.borrow() else { return };
        let Some(tui) = self.tui.upgrade() else { return };
        if pin.live(tui.app.frame_number())
            && let Some(y) = self.row_y(&pin.row)
        {
            let target = (y - pin.y).max(0.0).round();
            if self.scroll.scroll_position().1 != target.min(self.bottom()) {
                self.scroll.scroll_to(0.0, target);
                // A program's scroll tells no one: the hint and Quiet's line follow it once it is laid out.
                if let Some(placed) = self.hooks.borrow().placed.clone() {
                    tui.app.defer(move |_| placed());
                }
            }
        }
    }

    /// The scroll position of the content's end.
    fn bottom(&self) -> f64 {
        f64::from((self.scroll.content_view().rect().height - self.scroll.rect().height).max(0.0))
    }
}

impl Model {
    fn window_start(&self) -> usize {
        window_start(&self.start, &self.specs, &self.weights)
    }

    /// The row after the last mounted one.
    fn window_end(&self) -> usize {
        window_end(self.end.map(|end| end.index(&self.specs)), self.window_start(), self.specs.len())
    }

    /// The window reaches the newest row, and the loaded messages reach the tail.
    fn at_end(&self) -> bool {
        !self.detached && self.rows_end()
    }

    /// The window reaches the newest loaded row.
    fn rows_end(&self) -> bool {
        self.end.is_none() || self.window_end() >= self.specs.len()
    }

    fn content_width(&self, tui: &Tui) -> u16 {
        self.width.unwrap_or_else(|| tui.app.size().0.saturating_sub(tui.frame.rail_width(tui)).saturating_sub(4))
    }

    /// Before the first layout, the content less both paddings; the scrollbar itself takes a column more.
    fn rows_width(&self, tui: &Tui) -> u16 {
        self.rows.unwrap_or_else(|| self.content_width(tui).saturating_sub(2 * self.padding))
    }

    /// The window's start, fixed at its first row while it follows the tail.
    fn held(&self) -> Start {
        match self.start {
            Start::Tail => match self.window_start() {
                0 => Start::Top,
                index => Start::Row(self.specs[index].key()),
            },
            start => start,
        }
    }

    /// Bumps the generation of a live [`ResizePin`], optionally extending its frame window, and returns the new
    /// generation.
    fn rearm_resize(&mut self, frame: u64, extend: bool) -> Option<u64> {
        if !self.resize.as_ref().is_some_and(|pin| pin.live(frame)) {
            return None;
        }
        self.resize_gen += 1;
        let generation = self.resize_gen;
        if let Some(pin) = self.resize.as_mut() {
            if extend {
                pin.frame = frame;
            }
            pin.generation = generation;
        }
        Some(generation)
    }

    /// The rows of the visible messages, and the window over them. `layout` is the content's height and the frame
    /// number, for the pin rows mounting above the window set; `around` is what Quiet's live line reads.
    fn plan(
        &self,
        state: &State,
        visible: &Visible<'_>,
        groups: &grouping::Settings,
        layout: (f32, u64),
        around: &Cell<Option<quiet::Around>>,
    ) -> Plan {
        let lookup = visible.lookup;
        // Queued prompts belong to the dock rather than the transcript.
        let queued: HashSet<MessageKey> =
            crate::routes::session::queued::ids(state, visible.session).filter_map(|id| lookup.key(id)).collect();
        let mut rows = reduce(lookup, self.settings.turn_tokens.is_some());
        rows.retain(|spec| !matches!(spec, Spec::Message(key) if queued.contains(key)));
        let blocked: HashSet<&str> = state
            .permissions(visible.session)
            .into_iter()
            .filter_map(|request| request.source.as_ref().filter(|source| source.r#type == "tool"))
            .map(|source| source.id.as_str())
            .collect();
        let mut specs = if groups.quiet() {
            let working = !self.detached && quiet::working(state, visible.session, around);
            let media = self.settings.rich_media && self.settings.image_preview && self.settings.folded_media;
            quiet::project(rows, lookup, &blocked, working, !self.detached, groups.revealed.get(), media)
        } else {
            let mut specs = grouping::project(rows, lookup, groups.folds());
            grouping::partition_pending(&mut specs, &blocked, lookup);
            specs
        };
        // Compactions waiting in the inbox go last (`createSessionRows`).
        specs.extend(state.pending(visible.session).iter().filter_map(|item| match item {
            SessionInboxInfo::Compaction(compaction) => Some(Spec::CompactionQueued(compaction.id.0.clone())),
            _ => None,
        }));
        let weights: Vec<usize> =
            specs.iter().map(|spec| groups.weight(spec, self.settings.hide_thinking, &lookup)).collect();
        let mut plan = Plan { specs, weights, legacy: legacy(lookup), window: 0..0, wanted: HashSet::new(), pin: None };
        self.place(&mut plan, layout, groups.quiet());
        plan
    }

    /// Puts `plan`'s window where the start and end say. In Quiet, a window that follows the tail stays at the bottom
    /// as older rows mount above it, as the pages that fill a short view do.
    fn place(&self, plan: &mut Plan, layout: (f32, u64), quiet: bool) {
        let specs = &plan.specs;
        let start = window_start(&self.start, specs, &plan.weights);
        let window = start..window_end(self.end.map(|end| end.index(specs)), start, specs.len());
        let wanted: HashSet<RowKey> = specs[window.clone()].iter().map(Spec::key).collect();
        // Rows mounting above the first mounted one would push the reader's rows down; the next layout scrolls by
        // what they add (`pinAbove`).
        let first = self.mounted.iter().find(|key| wanted.contains(key));
        let above = first.is_some_and(|first| specs[start].key() != *first) && !(quiet && self.start == Start::Tail);
        let dropped = self.dropped.filter(|(frame, _)| *frame == layout.1).map_or(0.0, |(_, height)| height);
        plan.pin = (above && !self.pin.as_ref().is_some_and(|pin| pin.live(layout.1)))
            .then_some(Pin { height: layout.0 - dropped, frame: layout.1 });
        (plan.window, plan.wanted) = (window, wanted);
    }

    /// Takes `plan` as the transcript's rows, with `mounted` as the scroll box's children.
    fn commit(&mut self, plan: Plan, mounted: Vec<RowKey>, lookup: Messages<'_>) {
        self.shapes.clear();
        self.shapes.extend(lookup.visible.iter().enumerate().map(|(at, message)| (lookup.key_at(at), shape(message))));
        let refs = &mut self.refs;
        refs.values_mut().for_each(Vec::clear);
        for index in plan.window.clone() {
            plan.specs[index].messages(&mut |message| {
                let indices = refs.entry(message).or_default();
                if indices.last() != Some(&index) {
                    indices.push(index);
                }
            });
        }
        refs.retain(|_, indices| !indices.is_empty());
        if plan.pin.is_some() {
            self.pin = plan.pin;
        }
        // The end follows its last row from now on; a window that reaches the newest row follows new ones.
        let end = plan.window.end;
        self.end =
            self.end.filter(|_| end > 0 && end < plan.specs.len()).map(|_| End::After(plan.specs[end - 1].key(), end));
        // The specs' box is reused unless a row update still holds it.
        match Rc::get_mut(&mut self.specs) {
            Some(specs) => *specs = plan.specs,
            None => self.specs = Rc::new(plan.specs),
        }
        (self.legacy, self.weights, self.mounted) = (plan.legacy, plan.weights, mounted);
        self.revision += 1;
    }
}

impl Inner {
    fn receive(&self, event: RowEvent) {
        let Some(tui) = self.tui.upgrade() else { return };
        match event {
            RowEvent::Switched(key) => self.render(&tui, |shown| shown == key),
            RowEvent::Reflowed { top, grown } => {
                // At the tail the transcript follows the bottom; away from it, a row above the reader's that grows or
                // shrinks would move the rows below it on screen (`pinAbove` for a change in place). A resize's pin
                // already holds the reader's row.
                let away = self.model.borrow().start != Start::Tail && top < self.scroll.rect().screen_y;
                if away && !self.resizing() {
                    self.scroll.scroll_by(0.0, f64::from(grown));
                }
            }
            RowEvent::Toggled { held, closed } => {
                if let Some(session) = self.model.borrow().session.as_ref() {
                    tui.tabs.set_expanded_groups(&session.0, self.groups.expanded.borrow().clone());
                }
                // The closed body leaves in this render, which may also mount rows above as the group's weight falls.
                self.dropped(&tui, closed);
                if let Some(row) = held {
                    self.keep_header(&tui, row);
                }
                self.render(&tui, |_| true);
            }
            RowEvent::Placed => self.update_stuck(),
        }
    }

    /// Keeps a toggled group's header on its line through the render that opens or closes it (`scroll.anchor`): the
    /// view stops following the bottom, so the body opens below the header, and the window stops following the tail,
    /// whose start moves with the group's weight and would drop the rows above. Once that is laid out, a view left at
    /// the bottom follows it again, as the anchor's release does. A group that ends the transcript, while the reader
    /// follows the bottom, opens there instead, followed. A compaction that does goes to the top of the view, since its
    /// summary reads from the start.
    fn keep_header(&self, tui: &Tui, row: RowKey) {
        let model = self.model.borrow();
        let last =
            model.specs.iter().rfind(|spec| !matches!(spec, Spec::Footer(_) | Spec::TurnUsage { .. } | Spec::Reply(_)));
        let ending = last.is_some_and(|spec| spec.key() == row);
        let followed = ending && self.at_bottom();
        if followed && matches!(row, RowKey::Group(_)) {
            return;
        }
        drop(model);
        self.stop_following(tui, followed.then_some(row));
    }

    /// Whether the view is at the bottom of the rows, and not past it in a jump's slack. Navigation, such as Find's, can
    /// leave it there too.
    fn at_bottom(&self) -> bool {
        let model = self.model.borrow();
        let rows = self.scroll.content_view().rect().height - model.slack;
        let bottom = (rows - self.scroll.rect().height).max(0.0).floor();
        model.at_end() && self.scroll.scroll_position().1 == f64::from(bottom)
    }

    /// Stops following the bottom and the tail until the next layout. After it, the row `top` goes to the top of the
    /// view, and a view at the bottom follows again.
    fn stop_following(&self, tui: &Tui, top: Option<RowKey>) {
        let mut model = self.model.borrow_mut();
        model.start = model.held();
        model.holds += 1;
        let hold = model.holds;
        drop(model);
        self.scroll.sticky(false);
        crate::routes::session::scroll::after_layout(
            &tui.app,
            bind!(self.this, |inner| {
                let Some(tui) = inner.tui.upgrade() else { return };
                if inner.model.borrow().holds != hold {
                    return;
                }
                if let Some(y) = top.and_then(|row| inner.row_y(&row)) {
                    inner.scroll.scroll_to(0.0, y);
                }
                Transcript(inner.clone()).follow(&tui, true);
                if inner.model.borrow().start == Start::Tail && !inner.resizing() {
                    inner.scroll.sticky(true);
                }
                let placed = inner.hooks.borrow().placed.clone();
                if let Some(placed) = placed {
                    placed();
                }
            }),
        );
    }

    /// Shows the open group whose header is above the view and whose body reaches into it on the first line, or hides
    /// the line. The rows are in order, so the walk stops at the first group row that starts in the view.
    fn update_stuck(&self) {
        let (_, top) = self.scroll.scroll_position();
        let origin = self.scroll.content_view().rect().screen_y;
        let rows = self.rows.borrow();
        let model = self.model.borrow();
        let folds = model.mounted.iter().filter(|key| matches!(key, RowKey::Group(_) | RowKey::Message(_)));
        let mut stuck = None;
        for row in folds.filter_map(|key| rows.get(key)) {
            let rect = row.wrapper.rect();
            if rect.screen_y - origin > top {
                break;
            }
            // A row that ends above the view has no body in it.
            if rect.screen_y + f64::from(rect.height) - origin <= top {
                continue;
            }
            if let Some(open) = row.open().filter(|open| open.top - origin < top && open.end - origin > top) {
                stuck = Some(open);
                break;
            }
        }
        let left = self.scroll.wrapper_view().rect().screen_x;
        self.stuck.show(stuck.map(|open| {
            let indent = open.x - left;
            (open, indent)
        }));
    }

    /// Closes the group the first line shows, with its header on that line: the view moves to the header before the
    /// body goes, so it clamps only when too little follows the header to fill the view.
    fn unstick(&self, tui: &Tui) {
        let Some(row) = self.stuck.row() else { return };
        let Some(open) = self.rows.borrow().get(&row).and_then(Row::open) else { return };
        self.stop_following(tui, None);
        self.scroll.scroll_to(0.0, open.top - self.scroll.content_view().rect().screen_y);
        self.groups.set_expanded(open.name, false);
        self.receive(RowEvent::Toggled { held: None, closed: open.closed });
    }

    /// The lowest compaction on screen with a summary to fold.
    fn compaction(&self) -> Option<(RowKey, Rc<compaction::Compaction>)> {
        let (_, top) = self.scroll.scroll_position();
        let bottom = top + f64::from(self.scroll.rect().height);
        let rows = self.rows.borrow();
        self.model.borrow().mounted.iter().rev().find_map(|key| {
            let row = rows.get(key)?;
            let Body::Compaction(view) = &row.body else { return None };
            let y = self.row_y(key).filter(|_| view.foldable())?;
            (y < bottom && y + f64::from(row.wrapper.rect().height) > top).then(|| (*key, view.clone()))
        })
    }

    /// The row `saveScrollAnchor` keeps and its distance below the view's top.
    fn anchor(&self) -> Option<(RowKey, f64)> {
        self.anchor_where(|_| true)
    }

    /// [`Self::anchor`] among the rows `keep` takes.
    fn anchor_where(&self, keep: impl Fn(&RowKey) -> bool) -> Option<(RowKey, f64)> {
        let (_, top) = self.scroll.scroll_position();
        let mut first = None;
        let mut anchor: Option<(RowKey, f64)> = None;
        for key in self.model.borrow().mounted.iter().filter(|key| keep(key)) {
            let inset = match key {
                RowKey::Message(_) => 0.0,
                RowKey::Part(..) | RowKey::Group(_) => 1.0,
                _ => continue,
            };
            let Some(y) = self.row_y(key) else { continue };
            let item = (*key, y - top);
            if item.1 <= inset && anchor.is_none_or(|anchor| item.1 > anchor.1) {
                anchor = Some(item);
            }
            first.get_or_insert(item);
        }
        anchor.or(first)
    }

    /// The row's top in the content, while it is mounted and laid out. The rows map holds the mounted rows only.
    fn row_y(&self, key: &RowKey) -> Option<f64> {
        let rect = self.rows.borrow().get(key)?.wrapper.rect();
        (rect.height > 0.0).then(|| rect.screen_y - self.scroll.content_view().rect().screen_y)
    }

    /// Whether a view with `row`'s top at `screen_y` was inside a summary that folded since: only the line and the gap
    /// after it are left.
    fn folded_over(&self, row: &RowKey, screen_y: f64) -> bool {
        let rows = self.rows.borrow();
        screen_y < -1.0 && matches!(rows.get(row).map(|row| &row.body), Some(Body::Compaction(view)) if view.folded())
    }

    /// Scrolls by what the rows mounted above added to the content, now `height` tall (`pinAbove`).
    fn release(&self, pin: &Pin, height: f32) {
        let grown = height - pin.height;
        if grown > 0.0 {
            self.scroll.scroll_by(0.0, f64::from(grown));
        }
    }

    /// Whether a live mount-above [`Pin`] holds the view.
    fn mount_pinned(&self) -> bool {
        let model = self.model.borrow();
        let Some(pin) = model.pin.as_ref() else { return false };
        self.tui.upgrade().is_some_and(|tui| pin.live(tui.app.frame_number()))
    }

    /// Whether a live [`ResizePin`] holds the reader's row across a resize.
    fn resizing(&self) -> bool {
        let model = self.model.borrow();
        let Some(pin) = model.resize.as_ref() else { return false };
        self.tui.upgrade().is_some_and(|tui| pin.live(tui.app.frame_number()))
    }

    /// The first laid-out mounted row that overlaps the viewport (or the first laid-out row if all start below), with
    /// its content `y`, its viewport offset `y - top`, and its height. Subtracts rows dropped above in `frame` so a
    /// same-frame resize anchors against the kept rows' future positions.
    fn resize_anchor(&self, frame: u64) -> Option<(RowKey, f64, f64, f32)> {
        let (_, top) = self.scroll.scroll_position();
        let origin = self.scroll.content_view().rect().screen_y;
        let model = self.model.borrow();
        let dropped = model.dropped_above.filter(|(at, _)| *at == frame).map_or(0.0, |(_, height)| f64::from(height));
        let rows = self.rows.borrow();
        let mut first = None;
        for key in model.mounted.iter() {
            let Some(rect) = rows.get(key).map(|row| row.wrapper.rect()).filter(|rect| rect.height > 0.0) else {
                continue;
            };
            let y = rect.screen_y - origin - dropped;
            let item = (*key, y, y - top, rect.height);
            if y + f64::from(rect.height) > top {
                return Some(item);
            }
            first.get_or_insert(item);
        }
        first
    }

    /// Scrolls directly to `target` during a resize. While `!at_end`, stops one cell shy of `max_y` so OpenTUI does
    /// not record an `INFINITY` end-target that would jump past rows mounted by [`Self::reanchor`].
    fn scroll_to_resize(&self, target: f64, at_end: bool) {
        let content = f64::from(self.scroll.content_view().rect().height);
        let viewport = f64::from(self.scroll.rect().height);
        let max_y = (content - viewport).max(0.0).floor();
        let y = if !at_end && target >= max_y { (max_y - 1.0).max(0.0) } else { target };
        self.scroll.scroll_to(0.0, y);
    }

    /// Re-anchors the reader's row after a resize's layout settles, mounting newer rows if the resized viewport would
    /// otherwise clamp against the artificial end of the bounded window.
    fn reanchor(&self, tui: &Tui, generation: u64) {
        crate::routes::session::scroll::after_layout(
            &tui.app,
            bind!(self.this, |inner| {
                let Some(tui) = inner.tui.upgrade() else { return };
                let (target, at_end, navigating) = {
                    let model = inner.model.borrow();
                    let Some(pin) = model.resize.as_ref().filter(|pin| pin.generation == generation) else {
                        return;
                    };
                    let (at_end, navigating) = (model.at_end(), model.navigating);
                    let Some(y) = inner.row_y(&pin.anchor) else {
                        drop(model);
                        inner.model.borrow_mut().resize = None;
                        if at_end && !navigating {
                            inner.scroll.sticky(true);
                        }
                        return;
                    };
                    let height = inner
                        .rows
                        .borrow()
                        .get(&pin.anchor)
                        .map_or(pin.current_height, |row| row.wrapper.rect().height);
                    (pin.target(y, height), at_end, navigating)
                };
                let content = f64::from(inner.scroll.content_view().rect().height);
                let viewport = f64::from(inner.scroll.rect().height);
                let max_y = (content - viewport).max(0.0).floor();
                if target > max_y && !at_end && Transcript(inner.clone()).mount_newer(&tui) {
                    if let Some(pin) =
                        inner.model.borrow_mut().resize.as_mut().filter(|pin| pin.generation == generation)
                    {
                        pin.frame = tui.app.frame_number();
                    }
                    inner.reanchor(&tui, generation);
                    return;
                }
                inner.scroll_to_resize(target, at_end);
                inner.model.borrow_mut().resize = None;
                if at_end && !navigating {
                    inner.scroll.sticky(true);
                }
            }),
        );
    }

    /// Reads the session's location once its info is known, with the location's agents and models, whose names and
    /// colors the footer and user rows show (`local.agent.color`, `ctx.models`).
    fn locate(&self, tui: &Tui, session: &SessionID) {
        if self.model.borrow().location.is_some() {
            return;
        }
        let location =
            tui.data.read(|state| state.session(session).map(|info| Location::new(info.location.directory.as_str())));
        let Some(location) = location else { return };
        for catalog in [Catalog::Agent, Catalog::Model] {
            drop(tui.data.catalog_sync(catalog, Some(&location)));
        }
        // Queued compactions are pending inbox items (`createSessionRows` syncs them on connect).
        drop(tui.data.pending_sync(session));
        self.model.borrow_mut().location = Some(location);
    }

    /// The paint and the shortcuts rows read, the shortcuts read again once the keymap changed.
    fn look(&self, tui: &Tui) -> (Rc<Paint>, Rc<Keys>) {
        let revision = tui.keymap.keymap().revision();
        if self.look.borrow().keys.0 != revision {
            let keys = Rc::new(Keys::read(tui));
            self.look.borrow_mut().keys = (revision, keys);
        }
        let look = self.look.borrow();
        (look.paint.clone(), look.keys.1.clone())
    }

    fn install(&self, tui: &Tui) {
        let weak = self.this.clone();
        let settings = tui.settings.subscribe(bind!(weak, |inner, tui| {
            let view = RowSettings::read(&tui.config(), tui.rich_media());
            let before = std::mem::replace(&mut inner.model.borrow_mut().settings, view);
            let groups = inner.groups.read(&tui.settings.info());
            if before.hide_thinking != view.hide_thinking {
                let layer = inner.hooks.borrow_mut().layer.take();
                dispose(tui, layer);
                inner.register(tui);
            }
            // What Quiet's live line kept went stale while another verbosity showed.
            if groups {
                inner.around.set(None);
            }
            if groups || before != view {
                // A view at the bottom stays there, whatever its first line shows.
                let anchor = inner.anchor().filter(|_| !inner.at_bottom());
                inner.render(tui, |_| true);
                if let Some((row, _)) = anchor.filter(|(row, y)| inner.folded_over(row, *y)) {
                    inner.stop_following(tui, Some(row));
                }
            }
        }));
        self.hooks.borrow_mut().settings = Some(settings);
        let weak = self.this.clone();
        self.root.on_resize(bind!(weak, |inner, cx, rect| {
            let Some(tui) = inner.tui.upgrade() else { return };
            let width = rect.width as u16;
            let same = inner.model.borrow().content_width(&tui) == width;
            inner.model.borrow_mut().width = Some(width);
            if !same {
                inner.queue_refit(cx);
            }
        }));
        // Before the layout, while the rows have their old places: away from the bottom (or before the window reaches
        // the newest row), anchor the reader's top row through layout and refit (see `ResizePin`). A resize while one
        // holds extends it without losing the original anchor.
        let resize = tui.app.on_resize(bind!(self.this, |inner, cx, _, _| {
            let Some(tui) = inner.tui.upgrade() else { return };
            let frame = cx.app().frame_number();
            if let Some(generation) = inner.model.borrow_mut().rearm_resize(frame, true) {
                inner.scroll.sticky(false);
                inner.reanchor(&tui, generation);
                return;
            }
            let (_, top) = inner.scroll.scroll_position();
            let (content, viewport) = (inner.scroll.content_view().rect().height, inner.scroll.rect().height);
            if top >= f64::from((content - viewport).max(0.0)).floor() && inner.model.borrow().at_end() {
                return;
            }
            let Some((anchor, y, screen_y, height)) = inner.resize_anchor(frame) else { return };
            let generation = {
                let mut model = inner.model.borrow_mut();
                model.resize_gen += 1;
                let generation = model.resize_gen;
                let above = model.mounted.iter().take_while(|key| **key != anchor).copied().collect();
                model.resize =
                    Some(ResizePin { anchor, screen_y, height, y, current_height: height, above, frame, generation });
                generation
            };
            inner.scroll.sticky(false);
            inner.reanchor(&tui, generation);
        }));
        self.hooks.borrow_mut().resize = Some(resize);
        let weak = self.this.clone();
        self.scroll.content_view().on_resize(bind!(weak, |inner, cx, rect| {
            inner.rows_resized(cx, rect.width);
            let mut model = inner.model.borrow_mut();
            let Some(pin) = model.pin.take() else {
                drop(model);
                return inner.settle_line();
            };
            // Only the frames that lay the new rows out move the view.
            if !pin.live(cx.app().frame_number()) {
                return;
            }
            drop(model);
            inner.release(&pin, rect.height);
            inner.settle_line();
        }));
        // The pinned header follows what the view shows: after a frame's layout changed (rows mounted, opened, closed or
        // grown, the view followed new rows, the terminal resized), on a scroll below, and when a group's body is laid
        // out (`RowEvent::Placed`). The first two can run in a layout round before a group that grew has its new place,
        // and the round may end without another layout change, so the group's own resize places it too. Quiet's rows that
        // stop short of the view, once a render, a page or a resize is laid out, read older pages.
        let layout = tui.app.on_layout_changed(bind!(self.this, |inner, _, _, _| {
            inner.settle_line();
            inner.update_stuck();
            if let Some(tui) = inner.tui.upgrade() {
                inner.fill(&tui);
            }
        }));
        self.hooks.borrow_mut().layout = Some(layout);
        let weak = self.this.clone();
        self.stuck.root().on_click(bind!(weak, |inner, cx, _| {
            if cx.app().selected_text().is_some_and(|text| !text.is_empty()) {
                return;
            }
            if let Some(tui) = inner.tui.upgrade() {
                inner.unstick(&tui);
            }
        }));
        // Explicit user moves via scrollbar or box keys release any active resize anchor.
        let weak = self.this.clone();
        self.scroll.on_scroll(bind!(weak, |inner, cx, event| {
            inner.update_stuck();
            // The scrollbar and the box's keys move Quiet's live line out of view or back too, which the footer's pill
            // follows.
            let placed = inner.hooks.borrow().placed.clone();
            if let Some(placed) = placed.filter(|_| inner.groups.quiet())
                && matches!(event.cause, ScrollCause::Key | ScrollCause::Pointer)
            {
                cx.defer(move |_| placed());
            }
            if matches!(event.cause, ScrollCause::Wheel | ScrollCause::Key | ScrollCause::Pointer) {
                Transcript(inner).clear_resize_pin();
            }
        }));
        // The wheel moves the view before this runs, so the window checks after it.
        let weak = self.this.clone();
        self.scroll.on_mouse(move |cx, event| {
            let up = match event.kind {
                MouseEventKind::ScrollUp => true,
                MouseEventKind::ScrollDown => false,
                _ => return,
            };
            if let Some(inner) = weak.upgrade() {
                Transcript(inner).clear_resize_pin();
            }
            cx.set_timeout(
                Duration::ZERO,
                bind!(weak, |inner, _| {
                    let Some(tui) = inner.tui.upgrade() else { return };
                    let transcript = Transcript(inner);
                    if up && transcript.reveal_older(&tui) || !up && transcript.reveal_newer(&tui) {
                        return;
                    }
                    transcript.follow(&tui, !up);
                }),
            );
        });
        self.register(tui);
    }

    fn viewport(&self) -> opencode_plugin::abi::v2::TranscriptView {
        // Counted again only when the specs or the window's start change: a key or a wheel step costs nothing
        // proportional to the history.
        let above = {
            let mut model = self.model.borrow_mut();
            let at = (model.revision, model.start);
            match model.above {
                Some((revision, start, above)) if (revision, start) == at => above,
                _ => {
                    // A group counts once, apart from its messages.
                    let above: HashSet<RowKey> = model.specs[..model.window_start()]
                        .iter()
                        .map(|spec| match spec.key() {
                            RowKey::Part(key, _)
                            | RowKey::Footer(key)
                            | RowKey::TurnUsage(key)
                            | RowKey::Reply(key) => RowKey::Message(key),
                            key => key,
                        })
                        .collect();
                    let above = above.len() as u32;
                    model.above = Some((at.0, at.1, above));
                    above
                }
            }
        };
        let origin = self.scroll.content_view().rect().screen_y;
        let (model, rows) = (self.model.borrow(), self.rows.borrow());
        // The rows leave the process by message and tool call ID; a group by its name, a queued compaction by its
        // inbox ID.
        let name = |state: &State, key: &RowKey| -> Option<(String, Option<String>)> {
            let session = model.session.as_ref()?;
            let lookup =
                Messages { transcript: state.transcript(session), offset: 0, visible: state.messages(session) };
            match key {
                RowKey::Group(id) => return Some((id.name(&lookup), None)),
                RowKey::CompactionQueued(_) => {
                    let id = model.specs.iter().find_map(|spec| match spec {
                        Spec::CompactionQueued(id) if spec.key() == *key => Some(id.clone()),
                        _ => None,
                    });
                    return id.map(|id| (id, None));
                }
                _ => {}
            }
            let message = lookup.get(key.message()?)?;
            let tool = match (key, message) {
                (RowKey::Part(_, part @ Part::Tool(_)), SessionMessageInfo::Assistant(assistant)) => {
                    match part.resolve(assistant)? {
                        SessionMessageAssistantContentItem::Tool(tool) => Some(tool.id.clone()),
                        _ => None,
                    }
                }
                _ => None,
            };
            Some((message.id().to_owned(), tool))
        };
        let names: Vec<(String, Option<String>)> = match self.tui.upgrade() {
            Some(tui) => {
                tui.data.read(|state| model.mounted.iter().map(|key| name(state, key).unwrap_or_default()).collect())
            }
            None => Vec::new(),
        };
        let published: Vec<opencode_plugin::abi::v2::TranscriptRow> = model
            .mounted
            .iter()
            .zip(names)
            .filter_map(|(key, (message, part))| {
                let row = rows.get(key)?;
                let rect = row.wrapper.rect();
                let kind = match &row.body {
                    Body::User(_) => "user",
                    Body::Text(_) => "text",
                    Body::Reasoning(_) => "reasoning",
                    Body::Tool(_) | Body::Shell(_) => "tool",
                    Body::Group(_) => "group",
                    _ => "other",
                };
                (rect.height > 0.0).then(|| opencode_plugin::abi::v2::TranscriptRow {
                    kind: kind.to_owned(),
                    message,
                    part,
                    row: (rect.screen_y - origin).round() as i32,
                    height: rect.height.round() as i32,
                })
            })
            .collect();
        let mut revision = DefaultHasher::new();
        published.hash(&mut revision);
        opencode_plugin::abi::v2::TranscriptView {
            offset: self.scroll.scroll_position().1.round() as i32,
            viewport: self.scroll.rect().height as i32,
            extent: self.scroll.content_view().rect().height as i32,
            revision: revision.finish(),
            above,
            rows: published,
        }
    }

    fn register(&self, tui: &Tui) {
        let hidden = self.model.borrow().settings.hide_thinking;
        let toggle = TuiCommand::new(
            "session.toggle.thinking",
            bind!(self.this, |inner, _, _| {
                let Some(tui) = inner.tui.upgrade() else { return };
                let hidden = inner.model.borrow().settings.hide_thinking;
                let next = if hidden { Visibility::Show } else { Visibility::Hide };
                crate::dialogs::settings::update(&tui, move |draft| {
                    crate::dialogs::settings::set_path(draft, &["session", "thinking"], next.as_str().into());
                });
                tui.dialogs.clear();
            }),
        )
        .title(if hidden { "Expand thinking" } else { "Collapse thinking" })
        .group("Session");
        let activity = TuiCommand::new(
            ACTIVITY,
            bind!(self.this, |inner, _, _| {
                let Some(tui) = inner.tui.upgrade() else { return };
                tui.dialogs.clear();
                Transcript(inner).toggle_activity(&tui);
            }),
        )
        .title("Toggle details")
        .description("Show the work this verbosity hides or folds, open, or fold it again")
        .group("Session")
        .bind(Bind::Off)
        .palette();
        let layer = KeymapLayer::new(vec![toggle, activity]).keys(vec![("<leader>d".to_owned(), ACTIVITY.to_owned())]);
        match tui.keymap.layer(layer) {
            Ok(disposer) => self.hooks.borrow_mut().layer = Some(disposer),
            Err(error) => log::error!("transcript keymap layer: {error}"),
        }
    }

    fn render(&self, tui: &Tui, changed: impl Fn(MessageKey) -> bool) {
        self.render_with(tui, changed, |_, _, _| {});
    }

    /// [`Self::render`], with `place` moving the window over the planned rows before they mount.
    fn render_with(
        &self,
        tui: &Tui,
        changed: impl Fn(MessageKey) -> bool,
        place: impl FnOnce(&mut Model, &mut Plan, (f32, u64)),
    ) {
        let Some(session) = self.model.borrow().session.clone() else { return };
        let (paint, keys) = self.look(tui);
        let find = self.find.borrow().snapshot();
        let layout = (self.scroll.content_view().rect().height, tui.app.frame_number());
        let stops = tui.data.read(|state| {
            let visible = Visible::of(state, &session);
            {
                let mut model = self.model.borrow_mut();
                model.detached = state.has_newer_messages(&session);
                model.older = has_more_history(state, &session).then_some(visible.all.len());
            }
            let mut plan = self.model.borrow().plan(state, &visible, &self.groups, layout, &self.around);
            place(&mut self.model.borrow_mut(), &mut plan, layout);
            let mut mounted = std::mem::take(&mut self.model.borrow_mut().mounted);
            let cx = self.context(tui, state, &visible, (&paint, &keys), plan.legacy, find.as_ref());
            self.apply(&cx, &plan, changed, &mut mounted);
            self.model.borrow_mut().commit(plan, mounted, visible.lookup);
            self.trailing(tui, &visible, &keys);
            self.limits.check(visible.lookup.visible, &|id| state.has_input(&session, id))
        });
        for stop in stops {
            stop.run(tui);
        }
        self.complete_group_boundary(tui);
    }

    /// Puts `plan`'s window in the scroll box: drops the rows that left it, builds the new ones, updates those whose
    /// messages `changed`, and orders them. `mounted` holds the children's keys before and after.
    fn apply(&self, cx: &Context<'_>, plan: &Plan, changed: impl Fn(MessageKey) -> bool, mounted: &mut Vec<RowKey>) {
        let mut rows = self.rows.borrow_mut();
        let mut pinned = self.find_pinned.borrow_mut();
        let pinned_keys = self.find_pinned_keys.borrow();
        let dropped_count = if pinned_keys.is_empty() {
            let before = rows.len();
            rows.retain(|key, row| {
                let keep = plan.wanted.contains(key);
                if !keep {
                    row.wrapper.detach();
                }
                keep
            });
            before - rows.len()
        } else {
            let gone: Vec<RowKey> = rows.keys().copied().filter(|key| !plan.wanted.contains(key)).collect();
            let mut count = 0usize;
            for key in gone {
                if let Some(row) = rows.remove(&key) {
                    row.wrapper.detach();
                    if pinned_keys.contains(&key) {
                        pinned.insert(key, row);
                    } else {
                        count += 1;
                    }
                }
            }
            count
        };
        if dropped_count > 0 {
            crate::features::release::dropped(cx.app, dropped_count);
        }
        mounted.retain(|key| plan.wanted.contains(key));
        let window = &plan.specs[plan.window.clone()];
        for spec in window {
            let key = spec.key();
            let mut touched = false;
            spec.messages(&mut |message| touched = touched || changed(message));
            let fresh = !rows.contains_key(&key);
            let adopted = fresh && pinned.contains_key(&key);
            let row = rows.entry(key).or_insert_with(|| {
                if let Some(row) = pinned.remove(&key) {
                    return row;
                }
                let row = Row::new(cx, spec);
                self.hold(&row.wrapper, key);
                row
            });
            if adopted {
                if touched {
                    row.update(cx, spec);
                } else {
                    row.update_find(cx, spec);
                }
            } else if fresh || touched {
                row.update(cx, spec);
            }
        }
        if !pinned.is_empty() {
            let valid: HashSet<RowKey> = plan.specs.iter().map(Spec::key).collect();
            let before = pinned.len();
            pinned.retain(|key, _| valid.contains(key));
            if before > pinned.len() {
                crate::features::release::dropped(cx.app, before - pinned.len());
            }
            for spec in &plan.specs {
                if let Some(row) = pinned.get(&spec.key()) {
                    let mut touched = false;
                    spec.messages(&mut |message| touched = touched || changed(message));
                    if touched {
                        row.update(cx, spec);
                    }
                }
            }
        }
        for (index, key) in window.iter().map(Spec::key).enumerate() {
            if mounted.get(index) == Some(&key) {
                continue;
            }
            if let Some(position) = mounted.iter().position(|other| *other == key) {
                mounted.remove(position);
            }
            self.scroll.insert(index, &rows[&key].wrapper);
            mounted.insert(index, key);
        }
    }

    /// Updates the rows of the messages changed in place; false when the transcript must render.
    fn patch(&self, tui: &Tui, session: &SessionID, changes: &Changes) -> bool {
        if self.model.borrow().settings.turn_tokens.is_some() {
            return false;
        }
        if !self.find_pinned.borrow().is_empty()
            && tui.data.read(|state| {
                let pinned = self.find_pinned.borrow();
                changes
                    .message_keys(state, session)
                    .any(|msg| pinned.keys().any(|row_key| row_key.message() == Some(msg)))
            })
        {
            return false;
        }
        let (paint, keys) = self.look(tui);
        let find = self.find.borrow().snapshot();
        tui.data.read(|state| {
            let visible = Visible::of(state, session);
            let lookup = visible.lookup;
            let (specs, legacy, mut stale) = {
                let mut model = self.model.borrow_mut();
                // Each changed message is where the last render saw it, in the same shape.
                let same = model.shapes.len() == lookup.visible.len()
                    && changes.message_keys(state, session).all(|key| {
                        lookup.position(key).is_some_and(|at| model.shapes[at] == (key, shape(&lookup.visible[at])))
                    });
                if !same {
                    return false;
                }
                let mut stale = std::mem::take(&mut model.stale);
                let rows = changes.message_keys(state, session).filter_map(|key| model.refs.get(&key));
                stale.extend(rows.flatten());
                (model.specs.clone(), model.legacy, stale)
            };
            stale.sort_unstable();
            stale.dedup();
            let cx = self.context(tui, state, &visible, (&paint, &keys), legacy, find.as_ref());
            self.update(&cx, stale.iter().map(|index| &specs[*index]), Row::update);
            self.trailing(tui, &visible, &keys);
            stale.clear();
            self.model.borrow_mut().stale = stale;
            true
        })
    }

    /// Refits the rows once after this layout round, however many of the widths they read changed in it.
    fn queue_refit(&self, cx: &mut Cx<'_>) {
        if self.refit_queued.replace(true) {
            return;
        }
        cx.defer(bind!(self.this.clone(), |inner, _| {
            inner.refit_queued.set(false);
            if let Some(tui) = inner.tui.upgrade() {
                inner.refit(&tui);
            }
        }));
    }

    /// The content view's width less its right padding is the rows' width: the scrollbar showing or going, and the
    /// terminal's width, change it.
    fn rows_resized(&self, cx: &mut Cx<'_>, width: f32) {
        let Some(tui) = self.tui.upgrade() else { return };
        let mut model = self.model.borrow_mut();
        let rows = (width as u16).saturating_sub(model.padding);
        let before = model.rows_width(&tui);
        model.rows = Some(rows);
        drop(model);
        if before != rows {
            self.queue_refit(cx);
        }
    }

    /// Updates Quiet's live line, and the error footers that wait for the family's work, in place after the session's
    /// status, asks or background work changed; false when the reply's work began or ended, which moves its rows.
    fn update_tail(&self, tui: &Tui, session: &SessionID) -> bool {
        let (paint, keys) = self.look(tui);
        let find = self.find.borrow().snapshot();
        let (specs, legacy, detached) = {
            let model = self.model.borrow();
            (model.specs.clone(), model.legacy, model.detached)
        };
        let live = specs.iter().rev().find_map(|spec| match spec {
            Spec::Reply(reply) => Some(reply.live),
            _ => None,
        });
        tui.data.read(|state| {
            if live.unwrap_or(false) != (!detached && quiet::working(state, session, &self.around)) {
                return false;
            }
            let visible = Visible::of(state, session);
            let cx = self.context(tui, state, &visible, (&paint, &keys), legacy, find.as_ref());
            let waiting = specs.iter().filter(|spec| matches!(spec, Spec::Reply(_) | Spec::Footer(_)));
            self.update(&cx, waiting, Row::update);
            true
        })
    }

    /// Renders the window at a new width. A row's spec does not depend on the width, so while the store holds nothing
    /// the transcript has not seen and the window is the one mounted, the rows update in place; otherwise the
    /// transcript renders.
    fn refit(&self, tui: &Tui) {
        let current = tui.synced() && {
            let model = self.model.borrow();
            let window = &model.specs[model.window_start()..model.window_end()];
            model.mounted.iter().copied().eq(window.iter().map(Spec::key))
        };
        if !current {
            self.render(tui, |_| true);
        } else {
            for stop in self.each_row(tui, Row::update, true) {
                stop.run(tui);
            }
            self.complete_group_boundary(tui);
        }
        if let Some(generation) = self.model.borrow_mut().rearm_resize(tui.app.frame_number(), false) {
            self.reanchor(tui, generation);
        }
    }

    /// Runs `each` on every mounted row, then updates the trailing hint and banner; with `check`, runs the limit checks
    /// as a render does.
    fn each_row(&self, tui: &Tui, each: fn(&Row, &Context<'_>, &Spec), check: bool) -> Vec<errors::Stop> {
        let Some(session) = self.model.borrow().session.clone() else { return Vec::new() };
        let (paint, keys) = self.look(tui);
        let find = self.find.borrow().snapshot();
        let (specs, legacy) = {
            let model = self.model.borrow();
            (model.specs.clone(), model.legacy)
        };
        tui.data.read(|state| {
            let visible = Visible::of(state, &session);
            let cx = self.context(tui, state, &visible, (&paint, &keys), legacy, find.as_ref());
            self.update(&cx, specs.iter(), each);
            self.trailing(tui, &visible, &keys);
            let check = check.then(|| self.limits.check(visible.lookup.visible, &|id| state.has_input(&session, id)));
            check.unwrap_or_default()
        })
    }

    /// Runs `each` on the mounted (and Find-pinned) rows of `specs`, in order.
    fn update<'s>(&self, cx: &Context<'_>, specs: impl Iterator<Item = &'s Spec>, each: fn(&Row, &Context<'_>, &Spec)) {
        let rows = self.rows.borrow();
        let pinned = self.find_pinned.borrow();
        let has_pinned = !pinned.is_empty();
        for spec in specs {
            let key = spec.key();
            if let Some(row) = rows.get(&key) {
                each(row, cx, spec);
            } else if has_pinned && let Some(row) = pinned.get(&key) {
                each(row, cx, spec);
            }
        }
    }

    /// The background hint and the revert banner after the rows.
    fn trailing(&self, tui: &Tui, visible: &Visible<'_>, keys: &Keys) {
        self.background.update(visible.lookup.visible, keys.background.as_deref(), errors::now());
        // Short of the tail, the banner shows only when the loaded messages reach what a staged revert takes back, and
        // counts those as the least it takes back.
        let detached = self.model.borrow().detached;
        let revert = visible
            .info
            .and_then(|info| info.revert.as_ref())
            .filter(|revert| !detached || visible.all.iter().any(|message| message.id() == revert.message_id.as_str()))
            .map(|revert| (revert.message_id.as_str(), revert.files.as_deref().unwrap_or_default()));
        let width = usize::from(self.model.borrow().content_width(tui));
        self.revert.update(visible.session, revert, visible.all, detached, keys.redo.as_deref(), width);
    }

    fn context<'a>(
        &'a self,
        tui: &'a Tui,
        state: &'a State,
        visible: &Visible<'a>,
        (paint, keys): (&'a Paint, &'a Keys),
        legacy: bool,
        find: Option<&'a FindSnapshot>,
    ) -> Context<'a> {
        let model = self.model.borrow();
        let view = model.settings;
        let info = visible.info;
        let catalogs = model.location.as_ref().and_then(|location| state.location(Some(location)));
        Context {
            tui,
            state,
            keys,
            directory: info.map(|info| info.location.directory.as_str()),
            image_preview: view.image_preview,
            rich_media: view.rich_media,
            folded_media: view.folded_media,
            session: visible.session,
            agents: catalogs.and_then(|data| data.agent.as_deref()).unwrap_or_default(),
            models: catalogs.and_then(|data| data.model.as_deref()).unwrap_or_default(),
            app: &tui.app,
            theme: &paint.theme,
            syntax: &paint.syntax,
            thinking_syntax: &paint.thinking_syntax,
            palette: &paint.palette,
            renderers: &self.renderers,
            claims: &self.claims,
            events: Events(self.this.clone()),
            conceal: view.conceal,
            hide_thinking: view.hide_thinking,
            groups: &self.groups,
            toggles: &self.toggles,
            tps: view.tps,
            verbose_tokens: view.turn_tokens == Some(TurnTokens::Verbose),
            mode: tui.theme.borrow().mode(),
            width: tui.app.size().0,
            content: model.content_width(tui),
            rows: model.rows_width(tui),
            session_agent: info.and_then(|info| info.agent.as_ref()).map(|agent| agent.as_str()),
            lookup: visible.lookup,
            legacy,
            find,
            around: &self.around,
        }
    }

    /// `completeGroupBoundary`: a page boundary can cut the turn of the oldest mounted rows, whose footers then measure
    /// from a later prompt, so while the window follows the tail older pages load until that turn's start is loaded
    /// (see [`turn_cut`]). A deviation: TS reads on while the oldest row is a group; this reads no page past
    /// [`MAX_MESSAGES`].
    fn complete_group_boundary(&self, tui: &Tui) {
        let model = self.model.borrow();
        if model.loading_older {
            return;
        }
        let (Some(session), legacy) = (model.session.clone(), model.legacy) else { return };
        // Away from the tail the reader's scroll reads older pages, and short of it the oldest rows are pages the
        // window dropped, not a cut turn the footer needs.
        let tail = !model.detached && model.start == Start::Tail;
        drop(model);
        let keep = tail.then(|| self.keep(tui)).flatten();
        let oldest = tui.data.read(|state| {
            let transcript = state.transcript(&session)?;
            let items = transcript.items();
            let room = has_more_history(state, &session) && items.len() + PAGE_SIZE as usize <= MAX_MESSAGES;
            let mounted = transcript.position(transcript.key(&keep.as_ref()?.oldest)?)?;
            (room && turn_cut(items, mounted, legacy)).then(|| items.first().map(|item| item.id().to_owned())).flatten()
        });
        let mut model = self.model.borrow_mut();
        // A page that adds nothing would otherwise load again forever. Once no page is to load, a window that comes back
        // to the same oldest message may read from it again.
        let Some(oldest) = oldest else {
            model.boundary = None;
            return;
        };
        if model.boundary.as_ref() == Some(&oldest) {
            return;
        }
        (model.boundary, model.loading_older) = (Some(oldest), true);
        drop(model);
        tui.app.spawn(
            tui.data.message_load_more(&session, LoadMore { keep, ..LoadMore::default() }),
            bind!(self.this, |inner, _, result| {
                if inner.model.borrow().older_waiting {
                    return inner.older_landed(result);
                }
                inner.model.borrow_mut().loading_older = false;
                if let Err(error) = result {
                    log::error!("Failed to load older messages: {error}");
                }
                if let Some(tui) = inner.tui.upgrade() {
                    inner.complete_group_boundary(&tui);
                    inner.fill_later(&tui);
                }
            }),
        );
    }

    /// Quiet hides the work between the prose, so the newest pages of a session that mostly ran tools can leave its rows
    /// shorter than the view. While they are, all mounted at the tail, older pages load until the rows fill the view,
    /// the history ends, a page adds nothing, or another page would pass [`opencode_store::MAX_MESSAGES`].
    fn fill(&self, tui: &Tui) {
        if !self.groups.quiet() {
            return;
        }
        let (count, bottom) = {
            let model = self.model.borrow();
            // What the last render read: a page past the bound would drop the newest pages, and a page that added
            // nothing would load again forever.
            let count = model.older.filter(|count| *count + PAGE_SIZE as usize <= MAX_MESSAGES);
            let Some(count) = count.filter(|count| model.filled != Some(*count)) else { return };
            if model.loading_older || !model.at_end() || model.window_start() > 0 {
                return;
            }
            let origin = self.scroll.content_view().rect().screen_y;
            let rows = self.rows.borrow();
            // The content is at least as tall as the view, so the rows end where the last one laid out does.
            let bottom = model.mounted.iter().rev().find_map(|key| {
                let rect = rows.get(key)?.wrapper.rect();
                (rect.height > 0.0).then(|| rect.screen_y + f64::from(rect.height) - origin)
            });
            (count, bottom.unwrap_or(0.0))
        };
        let viewport = f64::from(self.scroll.rect().height);
        if viewport <= 0.0 || bottom >= viewport {
            return;
        }
        self.model.borrow_mut().filled = Some(count);
        self.load_older(tui, true);
    }

    /// [`Self::fill`] once what a page brought is rendered and laid out.
    fn fill_later(&self, tui: &Tui) {
        if !self.groups.quiet() {
            return;
        }
        crate::routes::session::scroll::after_layout(
            &tui.app,
            bind!(self.this, |inner| {
                if let Some(tui) = inner.tui.upgrade() {
                    inner.fill(&tui);
                }
            }),
        );
    }

    /// While a [`ResizePin`] holds the reader's row, updates the scroll target from `anchor`'s own settled geometry or
    /// shifts it when a row above changes height during `refit`, scrolling to the absolute target so an earlier clamp
    /// by `ScrollBox` never double-shifts the view. The window's first row, laid out for the first time, takes a
    /// [`Pin`] that the content's resize, which comes before it, left.
    fn hold(&self, wrapper: &View, key: RowKey) {
        let laid = Cell::new(None);
        wrapper.on_resize(bind!(self.this, |inner, cx, rect| {
            let before = laid.replace(Some(rect.height));
            // Rows mounted above as tall as a body closed below leave the content's size, so it does not resize.
            if before.is_none() && inner.model.borrow().mounted.first() == Some(&key) {
                let pin = inner.model.borrow_mut().pin.take_if(|pin| pin.live(cx.app().frame_number()));
                if let Some(pin) = pin {
                    inner.release(&pin, inner.scroll.content_view().rect().height);
                }
            }
            if inner.model.borrow().resize.is_none() {
                return;
            }
            let frame = cx.app().frame_number();
            let target = {
                let mut model = inner.model.borrow_mut();
                let Some(pin) = model.resize.as_mut().filter(|pin| pin.live(frame)) else { return };
                if pin.anchor == key && rect.height > 0.0 {
                    let y = rect.screen_y - inner.scroll.content_view().rect().screen_y;
                    pin.y = y;
                    pin.current_height = rect.height;
                    Some(pin.target(y, rect.height))
                } else if pin.above.contains(&key)
                    && let Some(before) = before.filter(|before| *before != rect.height)
                {
                    pin.y += f64::from(rect.height - before);
                    Some(pin.target(pin.y, pin.current_height))
                } else {
                    None
                }
            };
            if let Some(target) = target {
                let at_end = inner.model.borrow().at_end();
                inner.scroll_to_resize(target, at_end);
            }
        }));
    }

    /// Moves the window to start at `start` and end at `end`.
    fn show(&self, tui: &Tui, start: Start, end: Option<End>) {
        let mut model = self.model.borrow_mut();
        (model.start, model.end) = (start, end);
        drop(model);
        self.render(tui, |_| false);
    }

    /// Mounts [`BACKFILL_CHUNK`] more rows past the window's end (`down`) or before its start, and drops the rows more
    /// than [`MARGIN`] past the view on the other side. Returns false when the window already reaches the last loaded
    /// row that way.
    fn grow(&self, tui: &Tui, down: bool) -> bool {
        let model = self.model.borrow();
        if if down { model.rows_end() } else { model.window_start() == 0 } {
            return false;
        }
        drop(model);
        if down {
            let above = self.drop_above(tui);
            let model = self.model.borrow();
            let next = grouping::rows_after(&model.weights, model.window_end(), BACKFILL_CHUNK);
            let start = above.map_or(model.start, |(start, _)| start);
            let end = (next < model.specs.len()).then_some(End::Index(next));
            drop(model);
            self.scroll.sticky(false);
            self.show(tui, start, end);
            // The rows on screen move up by what dropped above them; the next frame's layout takes it with the move
            // that asked for the rows.
            if let Some((_, height)) = above {
                self.scroll.scroll_by(0.0, -f64::from(height));
                self.dropped(tui, height);
                self.dropped_above(tui, height);
            }
            if end.is_none() {
                self.restore_sticky_after_layout(tui);
            }
            return true;
        }
        let model = self.model.borrow();
        let start = match grouping::rows_before(&model.weights, model.window_start(), BACKFILL_CHUNK) {
            0 => Start::Top,
            next => Start::Row(model.specs[next].key()),
        };
        let end = model.end;
        drop(model);
        self.scroll.sticky(false);
        self.show(tui, start, end);
        self.drop_below_later(tui);
        true
    }

    /// Re-enables sticky scrolling once the newly mounted rows are laid out, so OpenTUI's `sticky(true)` edge check
    /// sees the updated `max_y` instead of sticking against the pre-mount bottom.
    fn restore_sticky_after_layout(&self, tui: &Tui) {
        crate::routes::session::scroll::after_layout(
            &tui.app,
            bind!(self.this, |inner| {
                let model = inner.model.borrow();
                if model.at_end() && !model.navigating && !inner.resizing() {
                    drop(model);
                    inner.scroll.sticky(true);
                }
            }),
        );
    }

    /// Drops the rows far below the view once the rows mounted above are laid out. The rows mounted above hold the
    /// view by how much the content grows (`Pin`); rows dropped below in the same frame would take from that, and
    /// could cancel it out.
    fn drop_below_later(&self, tui: &Tui) {
        crate::routes::session::scroll::after_layout(
            &tui.app,
            bind!(self.this, |inner| {
                let Some(tui) = inner.tui.upgrade() else { return };
                let Some((end, height)) = inner.drop_below(&tui) else {
                    let model = inner.model.borrow();
                    if model.at_end() && !model.navigating && !inner.resizing() {
                        drop(model);
                        inner.scroll.sticky(true);
                    }
                    return;
                };
                inner.model.borrow_mut().end = Some(end);
                inner.render(&tui, |_| false);
                inner.dropped(&tui, height);
            }),
        );
    }

    /// The window's start once the rows more than [`MARGIN`] above the view drop, and the height they take with them;
    /// None when no row is that far, or while the rows must stay (see [`Self::visible`]).
    fn drop_above(&self, tui: &Tui) -> Option<(Start, f32)> {
        let visible = self.visible(tui)?;
        let model = self.model.borrow();
        let (start, keep) = (model.window_start(), grouping::rows_before(&model.weights, visible.start, MARGIN));
        if keep <= start {
            return None;
        }
        // Both rows were laid out in an earlier frame: only rows past the window's end are new. Either may be empty,
        // with no height, and still has its place.
        let top = |index: usize| {
            let content = self.scroll.content_view().rect().screen_y;
            Some(self.rows.borrow().get(&model.specs[index].key())?.wrapper.rect().screen_y - content)
        };
        let height = top(keep)? - top(start)?;
        Some((Start::Row(model.specs[keep].key()), height as f32))
    }

    /// The window's end once the rows more than [`MARGIN`] below the view drop, and the height they take with them;
    /// None when no row is that far, or while the rows must stay (see [`Self::visible`]).
    fn drop_below(&self, tui: &Tui) -> Option<(End, f32)> {
        let visible = self.visible(tui)?;
        let model = self.model.borrow();
        let (end, keep) = (model.window_end(), grouping::rows_after(&model.weights, visible.end, MARGIN));
        if keep >= end {
            return None;
        }
        let bottom = |index: usize| {
            let rect = self.rows.borrow().get(&model.specs[index].key())?.wrapper.rect();
            Some(rect.screen_y + f64::from(rect.height))
        };
        let height = bottom(end - 1)? - bottom(keep - 1)?;
        Some((End::After(model.specs[keep - 1].key(), keep), height as f32))
    }

    /// Notes rows of `height` dropped before the next layout (see `Model::dropped`).
    fn dropped(&self, tui: &Tui, height: f32) {
        let frame = tui.app.frame_number();
        let mut model = self.model.borrow_mut();
        let before = model.dropped.filter(|(at, _)| *at == frame).map_or(0.0, |(_, before)| before);
        model.dropped = Some((frame, before + height));
        // A pin set earlier in this frame measured the content with them.
        if let Some(pin) = model.pin.as_mut().filter(|pin| pin.frame == frame) {
            pin.height -= height;
        }
    }

    /// Notes rows of `height` dropped above the kept rows before the next layout (see `Model::dropped_above`).
    fn dropped_above(&self, tui: &Tui, height: f32) {
        let frame = tui.app.frame_number();
        let mut model = self.model.borrow_mut();
        let before = model.dropped_above.filter(|(at, _)| *at == frame).map_or(0.0, |(_, before)| before);
        model.dropped_above = Some((frame, before + height));
    }

    /// The mounted rows on screen, as a range of the rows, while rows may drop. They may not before the rows are laid
    /// out, while a resize or rows mounted above hold the view, or while the reader selects text: the selection holds
    /// its rows until it clears, which any key does.
    fn visible(&self, tui: &Tui) -> Option<Range<usize>> {
        if self.mount_pinned() || self.resizing() || tui.app.is_selecting() || tui.app.selected_text().is_some() {
            return None;
        }
        let (_, top) = self.scroll.scroll_position();
        let bottom = top + f64::from(self.scroll.rect().height);
        let model = self.model.borrow();
        let start = model.window_start();
        let rows = self.rows.borrow();
        let mut visible: Option<Range<usize>> = None;
        for (offset, key) in model.mounted.iter().enumerate() {
            let Some(y) = self.row_y(key) else { continue };
            let height = f64::from(rows.get(key).map_or(0.0, |row| row.wrapper.rect().height));
            if y + height > top && y < bottom {
                let index = start + offset;
                visible = Some(visible.map_or(index, |visible| visible.start)..index + 1);
            }
        }
        visible
    }

    /// Loads an older page, which mounts at once unless it is a `prefetch` the window reaches later. Past
    /// [`opencode_store::MAX_MESSAGES`], the newest pages a page below the mounted rows drop.
    fn load_older(&self, tui: &Tui, prefetch: bool) -> bool {
        let Some(session) = self.model.borrow().session.clone() else { return false };
        if !tui.data.read(|state| has_more_history(state, &session)) {
            return false;
        }
        let keep = self.keep(tui);
        let mut model = self.model.borrow_mut();
        if !prefetch {
            // A page already loading mounts when it lands, also one an earlier window or a group boundary asked for.
            model.start = Start::Top;
            (model.older_move, model.older_waiting) = (model.moves, true);
            self.hint.visible(true);
        }
        if std::mem::replace(&mut model.loading_older, true) {
            return false;
        }
        model.older_move = model.moves;
        drop(model);
        tui.app.spawn(
            tui.data.message_load_more(&session, LoadMore { keep, ..LoadMore::default() }),
            bind!(self.this, |inner, _, result| inner.older_landed(result)),
        );
        true
    }

    /// Ends an older-page load the reader asked for, or reached the loaded top during: its page mounts, the history
    /// hint hides and the rows far below drop.
    fn older_landed(&self, result: Result<(), opencode_store::Error>) {
        let mut model = self.model.borrow_mut();
        (model.loading_older, model.older_waiting) = (false, false);
        // `Home` or `End` moved the window meanwhile, and owns the hint and the rows now.
        if model.moves != model.older_move {
            return;
        }
        drop(model);
        self.hint.visible(false);
        let Some(tui) = self.tui.upgrade() else { return };
        match result {
            Ok(_) => {
                self.complete_group_boundary(&tui);
                // In Quiet, a window that follows the tail has the reader at its last row, with nothing far below.
                if !(self.groups.quiet() && self.model.borrow().start == Start::Tail) {
                    self.drop_below_later(&tui);
                }
                self.fill_later(&tui);
            }
            Err(error) => tui.toasts.error(error.tui_message()),
        }
    }

    /// Loads the next newer page while the loaded messages stop short of the tail, or waits for the one loading, then
    /// runs `done` with whether it published (`End`, a cancel or another window read ends it). Returns whether a page
    /// loads. Past [`opencode_store::MAX_MESSAGES`], the oldest pages a page above the mounted rows drop.
    fn load_newer(&self, tui: &Tui, done: impl FnOnce(&Tui, bool) + 'static) -> bool {
        let Some(session) = self.model.borrow().session.clone() else { return false };
        if !tui.data.read(|state| state.has_newer_messages(&session)) {
            return false;
        }
        if let Some((_, waiters)) = &mut self.model.borrow_mut().loading_newer {
            waiters.push(Box::new(done));
            return true;
        }
        let keep = self.keep(tui);
        let mut model = self.model.borrow_mut();
        model.newer_reads += 1;
        let read = model.newer_reads;
        model.loading_newer = Some((read, Vec::new()));
        // The page mounts as the reader moves on, not all at once; rows that drop above the window move the index of
        // its end, so the end holds by its row.
        let end = model.window_end();
        if let Some(last) = end.checked_sub(1).and_then(|last| model.specs.get(last)) {
            model.end = Some(End::After(last.key(), end));
        }
        drop(model);
        tui.app.spawn(
            tui.data.message_window(&session, Window::Newer, keep),
            bind!(self.this, |inner, _, result| {
                let loading = inner.model.borrow_mut().loading_newer.take_if(|(at, _)| *at == read);
                let (Some((_, waiters)), Some(tui)) = (loading, inner.tui.upgrade()) else { return };
                if let Err(error) = &result {
                    tui.toasts.error(error.tui_message());
                }
                let published = result.is_ok_and(|published| published);
                done(&tui, published);
                waiters.into_iter().for_each(|waiter| waiter(&tui, published));
            }),
        );
        true
    }

    /// The oldest and newest message of the mounted rows: a page that loads drops pages only past these.
    fn keep(&self, tui: &Tui) -> Option<Keep> {
        let model = self.model.borrow();
        let session = model.session.as_ref()?;
        tui.data.read(|state| {
            let transcript = state.transcript(session)?;
            let mut span: Option<(usize, usize)> = None;
            for spec in &model.specs[model.window_start()..model.window_end()] {
                spec.messages(&mut |key| {
                    if let Some(at) = transcript.position(key) {
                        span = Some(span.map_or((at, at), |(first, last)| (first.min(at), last.max(at))));
                    }
                });
            }
            let (first, last) = span?;
            let id = |at: usize| transcript.items()[at].id().to_owned();
            Some(Keep { oldest: id(first), newest: id(last) })
        })
    }
}

/// The first mounted row: the tail, or earlier while the reader is away from the bottom.
fn window_start(start: &Start, specs: &[Spec], weights: &[usize]) -> usize {
    let tail = grouping::rows_before(weights, specs.len(), TAIL_ROWS);
    match start {
        Start::Tail => tail,
        Start::Top => 0,
        Start::Row(key) => specs.iter().position(|spec| spec.key() == *key).map_or(tail, |index| index.min(tail)),
    }
}

/// The row after the last mounted one (`visibleEnd`): never before the window's start.
fn window_end(end: Option<usize>, start: usize, rows: usize) -> usize {
    end.map_or(rows, |end| end.min(rows)).max(start)
}

/// Shortcuts rows show, read before the store is locked.
#[derive(Default)]
pub struct Keys {
    pub background: Option<String>,
    pub redo: Option<String>,
    pub model_list: Option<String>,
}

impl Keys {
    /// The keymap's conditions read the store, so this must run before it is locked.
    fn read(tui: &Tui) -> Self {
        Self {
            background: tui.keymap.shortcut("session.background"),
            redo: tui.keymap.shortcut("session.redo"),
            model_list: tui.keymap.shortcut("model.list"),
        }
    }
}

/// The synthetic marker separating a `/btw` side thread's copied context from its own messages.
pub fn is_side_thread_notice(message: &SessionMessageInfo) -> bool {
    matches!(
        message,
        SessionMessageInfo::Synthetic(synthetic)
            if synthetic
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("notice"))
                .and_then(serde_json::Value::as_str)
                == Some("side-thread")
    )
}

/// Index of the first `side-thread` notice in `messages` (`sideThreadNoticeIndex`).
pub fn side_thread_notice_index(messages: &[SessionMessageInfo]) -> Option<usize> {
    messages.iter().position(is_side_thread_notice)
}

/// Whether older history remains to fetch for `session`: stops once a `side-thread` notice is loaded so copied
/// parent context is never drained into view.
pub fn has_more_history(state: &State, session: &SessionID) -> bool {
    side_thread_notice_index(state.messages(session)).is_none() && state.has_more_messages(session)
}

struct Visible<'a> {
    session: &'a SessionID,
    info: Option<&'a SessionInfo>,
    all: &'a [SessionMessageInfo],
    /// Visible messages after any `side-thread` notice and before the revert boundary.
    lookup: Messages<'a>,
}

impl<'a> Visible<'a> {
    fn of(state: &'a State, session: &'a SessionID) -> Self {
        let all = state.messages(session);
        let info = state.session(session);
        // A /btw side thread copies its parent's history for the model; only its own messages belong on screen.
        let offset = side_thread_notice_index(all).map_or(0, |notice| notice + 1);
        let own = &all[offset..];
        let messages = match info.and_then(|info| info.revert.as_ref()) {
            Some(revert) => {
                let boundary = revert.message_id.as_str();
                // IDs don't follow the transcript (queued prompts keep their admission ID, automation prompts are
                // `msg_aut_*`), so hide from the boundary's place. Only a boundary that isn't loaded falls back to IDs.
                let position = own.iter().position(|message| message.id() == boundary);
                &own[..position
                    .or_else(|| own.iter().position(|message| message.id() >= boundary))
                    .unwrap_or(own.len())]
            }
            None => own,
        };
        let lookup = Messages { transcript: state.transcript(session), offset, visible: messages };
        Self { session, info, all, lookup }
    }
}

/// The visible messages, found by key.
#[derive(Clone, Copy)]
pub struct Messages<'a> {
    /// `None` for messages outside the store, whose keys are their positions.
    transcript: Option<&'a opencode_store::Transcript>,
    /// Where `visible` begins in `transcript` (past a `/btw` side-thread notice).
    offset: usize,
    pub visible: &'a [SessionMessageInfo],
}

impl<'a> Messages<'a> {
    /// Messages outside the store, keyed by their positions.
    pub fn of(visible: &'a [SessionMessageInfo]) -> Self {
        Self { transcript: None, offset: 0, visible }
    }

    pub fn key_at(&self, position: usize) -> MessageKey {
        self.transcript.map_or(MessageKey(position as u32), |transcript| transcript.keys()[self.offset + position])
    }

    /// Where the message of `key` is, while it is visible.
    pub fn position(&self, key: MessageKey) -> Option<usize> {
        let position = match self.transcript {
            Some(transcript) => transcript.position(key)?.checked_sub(self.offset)?,
            None => key.0 as usize,
        };
        (position < self.visible.len()).then_some(position)
    }

    pub fn get(&self, key: MessageKey) -> Option<&'a SessionMessageInfo> {
        self.position(key).map(|position| &self.visible[position])
    }

    pub fn assistant(&self, key: MessageKey) -> Option<&'a SessionMessageAssistant> {
        match self.get(key)? {
            SessionMessageInfo::Assistant(assistant) => Some(assistant),
            _ => None,
        }
    }

    /// The key of visible message `id`.
    pub fn key(&self, id: &str) -> Option<MessageKey> {
        let key = match self.transcript {
            Some(transcript) => transcript.key(id)?,
            None => MessageKey(self.visible.iter().position(|message| message.id() == id)? as u32),
        };
        self.position(key).map(|_| key)
    }
}

/// What `reduce` and `grouping::project` read from a message, hashed: while it stays the same, a change to
/// the message changes no row's shape, only the content of its rows. `debug.turn_tokens` is left out, so its
/// usage rows always take a full render.
fn shape(message: &SessionMessageInfo) -> u64 {
    let mut hasher = DefaultHasher::new();
    std::mem::discriminant(message).hash(&mut hasher);
    message.id().hash(&mut hasher);
    fn error(error: &SessionStructuredError) -> (&str, &str) {
        (&error.r#type, &error.message)
    }
    match message {
        SessionMessageInfo::Assistant(assistant) => {
            let (mut texts, mut reasonings) = (0usize, 0usize);
            for item in &assistant.content {
                match item {
                    SessionMessageAssistantContentItem::Text(text) => {
                        texts += 1;
                        if !text.text.trim().is_empty() {
                            (0u8, texts).hash(&mut hasher);
                        }
                    }
                    SessionMessageAssistantContentItem::Reasoning(reasoning) => {
                        reasonings += 1;
                        if !reasoning.text.trim().is_empty() {
                            let done = reasoning.time.as_ref().is_some_and(|time| time.completed.is_some());
                            (1u8, reasonings, done).hash(&mut hasher);
                        }
                    }
                    // A script that starts its first agent moves from Activity to its own line at Low verbosity.
                    SessionMessageAssistantContentItem::Tool(tool) => {
                        // Quiet shows a call once it returns media.
                        let media = crate::media::model::has_media(tool);
                        (2u8, &tool.id, &tool.name, grouping::delegation(tool), media).hash(&mut hasher)
                    }
                    SessionMessageAssistantContentItem::Unknown(_) => {}
                }
            }
            (terminal(assistant), assistant.retry.is_some(), assistant.error.as_ref().map(error)).hash(&mut hasher);
        }
        SessionMessageInfo::Idle(idle) => idle.error.as_ref().map(error).hash(&mut hasher),
        SessionMessageInfo::Synthetic(synthetic) => {
            (is_side_thread_notice(message)
                || synthetic.description.as_deref().is_none_or(|text| text.trim().is_empty()))
            .hash(&mut hasher);
            grouping::instruction_paths(Some(message)).hash(&mut hasher);
        }
        SessionMessageInfo::Compaction(compaction) => {
            std::mem::discriminant(compaction).hash(&mut hasher);
            if let SessionMessageCompaction::Failed(failed) = compaction {
                error(&failed.error).hash(&mut hasher);
            }
        }
        _ => {}
    }
    hasher.finish()
}

fn terminal(assistant: &SessionMessageAssistant) -> bool {
    assistant.finish.as_ref().is_some_and(|finish| {
        !matches!(finish, SessionMessageAssistantFinish::ToolCalls | SessionMessageAssistantFinish::Unknown2)
    }) || assistant.error.is_some()
}

/// What rows read while they render.
pub struct Context<'a> {
    /// Rows render under `tui.data.read`; a nested read reuses its guard, and a store write from a row panics.
    pub tui: &'a Tui,
    /// The store, locked while rows render.
    pub state: &'a State,
    pub keys: &'a Keys,
    pub session: &'a SessionID,
    pub app: &'a App,
    pub theme: &'a Theme,
    pub syntax: &'a Arc<SyntaxTheme>,
    /// Syntax theme for reasoning text, with all tokens muted.
    pub thinking_syntax: &'a Arc<SyntaxTheme>,
    /// The categorical colors agents take by position.
    pub palette: &'a [Color],
    pub renderers: &'a CodeBlockRenderers,
    pub claims: &'a ToolClaims,
    pub events: Events,
    pub conceal: bool,
    /// `session.thinking` is `hide`.
    pub hide_thinking: bool,
    pub groups: &'a Rc<grouping::Settings>,
    pub toggles: &'a Toggles,
    pub tps: bool,
    /// `debug.turn_tokens` is `verbose`.
    pub verbose_tokens: bool,
    /// Whether the transcript shows images, and with rich media the files tools return (`useTranscriptMedia`).
    pub image_preview: bool,
    /// The `rich_media` flag: images and videos show as media tiles.
    pub rich_media: bool,
    /// `session.folded_media`: folded groups and hidden calls still show their tools' media.
    pub folded_media: bool,
    pub directory: Option<&'a str>,
    pub mode: ThemeMode,
    pub width: u16,
    /// The session pane's width less its padding (`contentWidth`).
    pub content: u16,
    /// What the rows lay out in: `content` less the scrollbar and its padding.
    pub rows: u16,
    pub session_agent: Option<&'a str>,
    /// The location's agents, hidden ones included.
    pub agents: &'a [AgentInfo],
    pub models: &'a [ModelInfo],
    /// The visible messages, oldest first.
    pub lookup: Messages<'a>,
    pub legacy: bool,
    /// Active Find state when Find is open with a query; `None` while closed.
    pub find: Option<&'a FindSnapshot>,
    /// What Quiet's live line reads beside its reply, read once until it changes ([`quiet::Around::get`]).
    pub around: &'a Cell<Option<quiet::Around>>,
}

impl Context<'_> {
    pub fn content_width(&self) -> usize {
        usize::from(self.content)
    }

    /// The rows' laid-out width (`content_width` less the scrollbar).
    pub fn rows_width(&self) -> usize {
        usize::from(self.rows)
    }

    pub fn message(&self, key: MessageKey) -> Option<&SessionMessageInfo> {
        self.lookup.get(key)
    }

    pub fn assistant(&self, key: MessageKey) -> Option<&SessionMessageAssistant> {
        self.lookup.assistant(key)
    }

    /// `local.agent.color`: the agent's own color, else the categorical color at its position among
    /// the visible agents; an agent the location does not list takes the first.
    pub fn agent_color(&self, agent: &str) -> Color {
        let mut visible = self.agents.iter().filter(|item| !item.hidden).enumerate();
        let Some((index, item)) = visible.find(|(_, item)| item.id.as_str() == agent) else { return self.palette[0] };
        let own = item.color.as_ref().and_then(|color| Color::parse(color.as_str()));
        own.unwrap_or(self.palette[index % self.palette.len()])
    }

    pub fn model_name(&self, model: &ModelRef) -> String {
        self.models
            .iter()
            .find(|item| item.provider_id == model.provider_id && item.id == model.id)
            .map_or_else(|| format!("{}/{}", model.provider_id.as_str(), model.id), |item| item.name.clone())
    }
}

/// A part of an assistant message: a text or a reasoning by its ordinal among its kind, a tool by its place in the
/// content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Text(usize),
    Reasoning(usize),
    Tool(usize),
}

impl Part {
    pub fn resolve<'a>(&self, message: &'a SessionMessageAssistant) -> Option<&'a SessionMessageAssistantContentItem> {
        let (want_text, ordinal) = match self {
            Self::Tool(index) => {
                return message
                    .content
                    .get(*index)
                    .filter(|item| matches!(item, SessionMessageAssistantContentItem::Tool(_)));
            }
            Self::Text(ordinal) => (true, *ordinal),
            Self::Reasoning(ordinal) => (false, *ordinal),
        };
        message
            .content
            .iter()
            .filter(|item| match item {
                SessionMessageAssistantContentItem::Text(_) => want_text,
                SessionMessageAssistantContentItem::Reasoning(_) => !want_text,
                _ => false,
            })
            .nth(ordinal)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Spec {
    Message(MessageKey),
    Part {
        message: MessageKey,
        part: Part,
    },
    Footer(MessageKey),
    TurnUsage {
        messages: Vec<MessageKey>,
        previous: Option<footer::CacheUsage>,
    },
    Group(grouping::Group),
    /// The row that ends the newest reply in Quiet.
    Reply(quiet::Reply),
    /// A compaction waiting in the inbox, by inbox ID.
    CompactionQueued(String),
}

/// Which row a widget shows: the same key keeps the widget.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowKey {
    Message(MessageKey),
    Part(MessageKey, Part),
    Footer(MessageKey),
    TurnUsage(MessageKey),
    Group(grouping::GroupId),
    /// A reply's last row, by the message that started it.
    Reply(MessageKey),
    /// A queued compaction, by a hash of its inbox ID.
    CompactionQueued(u64),
}

impl RowKey {
    /// The message the row shows, or starts with.
    fn message(self) -> Option<MessageKey> {
        match self {
            Self::Message(key) | Self::Part(key, _) | Self::Footer(key) | Self::TurnUsage(key) => Some(key),
            Self::Reply(key) => Some(key),
            Self::Group(id) => Some(id.message),
            Self::CompactionQueued(_) => None,
        }
    }

    /// The same row of the message `key`.
    fn with(self, key: MessageKey) -> Self {
        match self {
            Self::Message(_) => Self::Message(key),
            Self::Part(_, part) => Self::Part(key, part),
            Self::Footer(_) => Self::Footer(key),
            Self::TurnUsage(_) => Self::TurnUsage(key),
            Self::Group(id) => Self::Group(grouping::GroupId { message: key, ..id }),
            Self::Reply(_) => Self::Reply(key),
            Self::CompactionQueued(_) => self,
        }
    }
}

impl Spec {
    fn key(&self) -> RowKey {
        match self {
            Self::Message(key) => RowKey::Message(*key),
            Self::Part { message, part } => RowKey::Part(*message, *part),
            Self::Footer(key) => RowKey::Footer(*key),
            Self::TurnUsage { messages, .. } => RowKey::TurnUsage(messages.first().copied().unwrap_or(NO_MESSAGE)),
            Self::Group(group) => RowKey::Group(group.id(0).unwrap_or(grouping::GroupId {
                message: NO_MESSAGE,
                part: None,
                kind: group.kind,
                level: 0,
            })),
            Self::Reply(reply) => RowKey::Reply(reply.start),
            Self::CompactionQueued(id) => {
                let mut hasher = DefaultHasher::new();
                id.hash(&mut hasher);
                RowKey::CompactionQueued(hasher.finish())
            }
        }
    }

    /// The messages whose change re-renders the row: a turn's usage follows its last step, and a
    /// group every row in it.
    fn messages(&self, each: &mut dyn FnMut(MessageKey)) {
        match self {
            Self::Message(key) | Self::Footer(key) | Self::Part { message: key, .. } => each(*key),
            Self::TurnUsage { messages, .. } => messages.last().copied().into_iter().for_each(each),
            Self::Group(group) => group.each_entry(&mut |spec| spec.messages(each)),
            Self::Reply(reply) => reply.messages.iter().copied().chain([reply.start]).for_each(each),
            // No message: it changes with every row.
            Self::CompactionQueued(_) => each(NO_MESSAGE),
        }
    }
}

/// The key of no message, for a row that has none.
pub const NO_MESSAGE: MessageKey = MessageKey(u32::MAX);

/// `reduceSessionRows` without grouping and pending inputs.
pub fn reduce(messages: Messages<'_>, turn_tokens: bool) -> Vec<Spec> {
    let legacy = legacy(messages);
    let mut rows = Vec::new();
    let mut steps: Vec<(&SessionMessageAssistant, MessageKey)> = Vec::new();
    let mut previous_turn: Option<footer::CacheUsage> = None;
    let flush = |rows: &mut Vec<Spec>,
                 steps: &mut Vec<(&SessionMessageAssistant, MessageKey)>,
                 previous_turn: &mut Option<footer::CacheUsage>| {
        if !turn_tokens {
            return;
        }
        let used: Vec<_> = steps.drain(..).filter(|(step, _)| footer::total(step) > 0.0).collect();
        let Some((last, _)) = used.last() else { return };
        rows.push(Spec::TurnUsage {
            messages: used.iter().map(|(_, key)| *key).collect(),
            previous: previous_turn.clone(),
        });
        *previous_turn = Some(footer::CacheUsage::of(last));
    };
    // An execution failure that repeats the error of the turn's last step or compaction is
    // already on screen.
    let mut shown_error: Option<(String, String)> = None;
    for (position, message) in compaction::running_last(messages.visible) {
        let key = messages.key_at(position);
        let assistant = match message {
            SessionMessageInfo::Assistant(assistant) => assistant,
            SessionMessageInfo::Idle(idle) => {
                if let Some(error) = &idle.error
                    && shown_error.as_ref() != Some(&(error.r#type.clone(), error.message.clone()))
                {
                    rows.push(Spec::Message(key));
                }
                shown_error = None;
                flush(&mut rows, &mut steps, &mut previous_turn);
                continue;
            }
            SessionMessageInfo::Synthetic(synthetic)
                if is_side_thread_notice(message)
                    || synthetic.description.as_deref().is_none_or(|text| text.trim().is_empty()) =>
            {
                continue;
            }
            SessionMessageInfo::Compaction(compaction) => {
                match compaction {
                    SessionMessageCompaction::Failed(failed) => {
                        shown_error = Some((failed.error.r#type.clone(), failed.error.message.clone()))
                    }
                    SessionMessageCompaction::Completed(_) => {
                        shown_error = None;
                        previous_turn = None;
                    }
                    _ => {}
                }
                rows.push(Spec::Message(key));
                continue;
            }
            SessionMessageInfo::Unknown(_) => continue,
            _ => {
                rows.push(Spec::Message(key));
                continue;
            }
        };
        steps.push((assistant, key));
        shown_error = assistant.error.as_ref().map(|error| (error.r#type.clone(), error.message.clone()));
        let (mut texts, mut reasonings) = (0, 0);
        for (index, item) in assistant.content.iter().enumerate() {
            let part = match item {
                SessionMessageAssistantContentItem::Text(text) => {
                    texts += 1;
                    if text.text.trim().is_empty() {
                        continue;
                    }
                    Part::Text(texts - 1)
                }
                SessionMessageAssistantContentItem::Reasoning(reasoning) => {
                    reasonings += 1;
                    if reasoning.text.trim().is_empty() {
                        continue;
                    }
                    Part::Reasoning(reasonings - 1)
                }
                SessionMessageAssistantContentItem::Tool(_) => Part::Tool(index),
                SessionMessageAssistantContentItem::Unknown(_) => continue,
            };
            rows.push(Spec::Part { message: key, part });
        }
        let terminal = terminal(assistant);
        if terminal || assistant.retry.is_some() {
            rows.push(Spec::Footer(key));
        }
        if terminal && legacy {
            flush(&mut rows, &mut steps, &mut previous_turn);
        }
    }
    rows
}

/// Whether the turn of message `at` may have started before `messages`: neither an idle marker nor, in a legacy
/// session, a prompt comes at or before it. A steer or a reply's text in a long turn does not end it.
fn turn_cut(messages: &[SessionMessageInfo], at: usize, legacy: bool) -> bool {
    !messages.iter().take(at + 1).any(|message| match message {
        SessionMessageInfo::Idle(_) => !legacy,
        SessionMessageInfo::User(_) | SessionMessageInfo::Synthetic(_) => legacy,
        _ => false,
    })
}

/// The session has no idle markers, so a turn ends at the next prompt. The store remembers one it loaded, so a window
/// that holds none stays as it was.
pub fn legacy(messages: Messages<'_>) -> bool {
    match messages.transcript {
        Some(transcript) => !transcript.seen_idle(),
        None => !messages.visible.iter().any(|message| matches!(message, SessionMessageInfo::Idle(_))),
    }
}

/// A row's wrapper (`SessionRowView`: one blank line above) and its content. Groups mount their
/// children as rows too, without the blank line.
pub(crate) struct Row {
    pub(crate) wrapper: View,
    body: Body,
}

enum Body {
    Group(grouping::GroupView),
    User(user::User),
    Text(assistant::TextPart),
    Reasoning(reasoning::Reasoning),
    Tool(tools::dispatch::Tool),
    Footer(footer::Footer),
    Usage(footer::TurnUsage),
    Notice(skill::Notice),
    Shell(shell::Shell),
    Compaction(Rc<compaction::Compaction>),
    Queued(compaction::Queued),
    Error(errors::ExecutionError),
    Tail(quiet::Tail),
}

impl Row {
    pub(crate) fn new(cx: &Context<'_>, spec: &Spec) -> Self {
        let wrapper = View::new(cx.app).column().shrink(0.0).margin_edge(Edge::Top, 1);
        let body = Body::new(cx, spec, &wrapper);
        wrapper.add(body.root());
        Self { wrapper, body }
    }

    /// The header of the open group or compaction the row shows, and where it is.
    fn open(&self) -> Option<grouping::Open> {
        match &self.body {
            Body::Group(view) => view.open(),
            Body::Compaction(view) => view.open(),
            _ => None,
        }
    }

    fn restyle(&self, cx: &Context<'_>, spec: &Spec) {
        self.restyle_body(cx);
        self.update(cx, spec);
    }

    /// [`Self::restyle`] without the update that paints what the body left to it; a group updates its rows itself.
    pub(crate) fn restyle_body(&self, cx: &Context<'_>) {
        match &self.body {
            Body::Group(view) => view.restyle(cx),
            Body::User(view) => view.restyle(cx),
            Body::Text(view) => view.restyle(cx),
            Body::Reasoning(view) => view.restyle(cx),
            Body::Tool(view) => view.restyle(cx),
            Body::Footer(view) => view.restyle(cx),
            Body::Usage(view) => view.restyle(),
            Body::Notice(view) => view.restyle(),
            Body::Shell(view) => view.restyle(),
            Body::Compaction(view) => view.restyle(cx),
            Body::Queued(view) => view.restyle(cx),
            Body::Error(view) => view.restyle(cx),
            // The update paints it.
            Body::Tail(_) => {}
        }
    }

    pub(crate) fn update(&self, cx: &Context<'_>, spec: &Spec) {
        match (&self.body, spec) {
            (Body::Group(view), Spec::Group(group)) => view.update(cx, group, group.completed),
            (Body::User(view), Spec::Message(id)) => {
                if let Some(SessionMessageInfo::User(message)) = cx.message(*id) {
                    view.update(cx, message);
                }
            }
            (Body::Notice(view), Spec::Message(id)) => {
                if let Some(message) = cx.message(*id) {
                    view.update(cx, message);
                }
            }
            (Body::Shell(view), Spec::Message(id)) => {
                if let Some(SessionMessageInfo::Shell(message)) = cx.message(*id) {
                    view.update(cx, message);
                }
            }
            (Body::Compaction(view), Spec::Message(id)) => {
                if let Some(info @ SessionMessageInfo::Compaction(message)) = cx.message(*id) {
                    view.update(cx, *id, info.id(), message);
                }
            }
            (Body::Error(view), Spec::Message(id)) => {
                if let Some(message) = cx.message(*id) {
                    view.update(message);
                }
            }
            (Body::Text(view), Spec::Part { message, part }) => {
                if let Part::Text(ordinal) = *part
                    && let Some(assistant) = cx.assistant(*message)
                    && let Some(SessionMessageAssistantContentItem::Text(text)) = part.resolve(assistant)
                {
                    view.update(cx, assistant, ordinal, text);
                }
            }
            (Body::Reasoning(view), Spec::Part { message, part }) => {
                if let Some(assistant) = cx.assistant(*message)
                    && let Some(SessionMessageAssistantContentItem::Reasoning(reasoning)) = part.resolve(assistant)
                {
                    view.update(cx, assistant, reasoning);
                }
            }
            (Body::Tool(view), Spec::Part { message, part }) => {
                if let Some(assistant) = cx.assistant(*message)
                    && let Some(SessionMessageAssistantContentItem::Tool(tool)) = part.resolve(assistant)
                {
                    view.update(cx, assistant, tool);
                }
            }
            (Body::Footer(view), Spec::Footer(id)) => {
                if let Some(assistant) = cx.assistant(*id) {
                    view.update(cx, assistant);
                }
            }
            (Body::Usage(view), Spec::TurnUsage { messages, previous }) => {
                view.update(cx, messages, previous.as_ref());
            }
            // It shows and hides this row, blank row above included, on its own timer as well.
            (Body::Tail(view), Spec::Reply(_)) => view.update(cx),
            _ => {}
        }
    }

    pub(crate) fn update_find(&self, cx: &Context<'_>, spec: &Spec) {
        match (&self.body, spec) {
            (Body::User(view), Spec::Message(id)) => {
                if let Some(SessionMessageInfo::User(message)) = cx.message(*id) {
                    view.update_find(cx, message);
                }
            }
            // Find also opens and folds it.
            (Body::Compaction(_), Spec::Message(_)) => self.update(cx, spec),
            (Body::Text(view), Spec::Part { message, part }) => {
                if let Part::Text(ordinal) = *part
                    && let Some(assistant) = cx.assistant(*message)
                    && let Some(SessionMessageAssistantContentItem::Text(text)) = part.resolve(assistant)
                {
                    view.update_find(cx, assistant, ordinal, text);
                }
            }
            _ => {}
        }
    }
}

impl Body {
    fn new(cx: &Context<'_>, spec: &Spec, wrapper: &View) -> Self {
        match spec {
            Spec::Message(id) => match cx.message(*id) {
                Some(SessionMessageInfo::User(_)) => Body::User(user::User::new(cx)),
                Some(SessionMessageInfo::Shell(_)) => Body::Shell(shell::Shell::new(cx)),
                Some(SessionMessageInfo::Compaction(_)) => Body::Compaction(compaction::Compaction::new(cx)),
                Some(SessionMessageInfo::Idle(_)) => Body::Error(errors::ExecutionError::new(cx)),
                _ => Body::Notice(skill::Notice::new(cx)),
            },
            Spec::CompactionQueued(_) => Body::Queued(compaction::Queued::new(cx)),
            Spec::Part { part, .. } => match part {
                Part::Text(_) => Body::Text(assistant::TextPart::new(cx)),
                Part::Reasoning(_) => Body::Reasoning(reasoning::Reasoning::new(cx)),
                Part::Tool(_) => Body::Tool(tools::dispatch::Tool::new(cx)),
            },
            Spec::Footer(_) => Body::Footer(footer::Footer::new(cx)),
            Spec::TurnUsage { .. } => Body::Usage(footer::TurnUsage::new(cx)),
            Spec::Group(_) => Body::Group(grouping::GroupView::new(cx, 0)),
            Spec::Reply(_) => Body::Tail(quiet::Tail::new(cx, wrapper)),
        }
    }

    fn root(&self) -> &View {
        match self {
            Body::Group(view) => view.root(),
            Body::User(view) => view.root(),
            Body::Text(view) => view.root(),
            Body::Reasoning(view) => view.root(),
            Body::Tool(view) => view.root(),
            Body::Footer(view) => view.root(),
            Body::Usage(view) => view.root(),
            Body::Notice(view) => view.root(),
            Body::Shell(view) => view.root(),
            Body::Compaction(view) => view.root(),
            Body::Queued(view) => view.root(),
            Body::Error(view) => view.root(),
            Body::Tail(view) => view.root(),
        }
    }
}

fn thinking_syntax(syntax: &SyntaxTheme, foreground: Color) -> SyntaxTheme {
    let mut thinking = SyntaxTheme::new();
    for name in syntax.names() {
        if let Some(style) = syntax.get(name) {
            thinking.set(name, style.fg(foreground));
        }
    }
    thinking
}

/// Whether a row of `messages` reads the shells the store lists: a shell's, or a shell tool's.
fn reads_shells(messages: &[SessionMessageInfo]) -> bool {
    messages.iter().any(|message| match message {
        SessionMessageInfo::Shell(_) => true,
        SessionMessageInfo::Assistant(assistant) => assistant.content.iter().any(|item| {
            matches!(item, SessionMessageAssistantContentItem::Tool(tool) if ToolKind::of(&tool.name) == ToolKind::Shell)
        }),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn messages(value: serde_json::Value) -> Vec<SessionMessageInfo> {
        serde_json::from_value(value).unwrap()
    }

    fn assistant(id: &str, content: serde_json::Value, finish: Option<&str>) -> serde_json::Value {
        let mut message = json!({
            "id": id, "type": "assistant", "agent": "build",
            "model": { "providerID": "p", "id": "m" }, "time": { "created": 1 }, "content": content,
        });
        if let Some(finish) = finish {
            message["finish"] = json!(finish);
            message["tokens"] = json!({ "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } });
        }
        message
    }

    #[test]
    fn reduce_splits_assistants_into_parts_and_footers() {
        let list = messages(json!([
            { "id": "msg_1", "type": "user", "text": "hi", "time": { "created": 1 } },
            assistant("msg_2", json!([
                { "type": "reasoning", "text": "  " },
                { "type": "reasoning", "text": "think" },
                { "type": "text", "text": "a" },
                { "type": "tool", "id": "call_1", "name": "read", "state": { "status": "streaming", "input": "" }, "time": { "created": 1 } },
            ]), Some("tool-calls")),
            assistant("msg_3", json!([{ "type": "text", "text": "done" }]), Some("stop")),
            { "id": "msg_4", "type": "synthetic", "text": "hidden", "time": { "created": 1 } },
        ]));
        // Messages outside the store are keyed by their positions.
        let part = |message, part| Spec::Part { message: MessageKey(message), part };
        assert_eq!(
            reduce(Messages::of(&list), false),
            vec![
                Spec::Message(MessageKey(0)),
                part(1, Part::Reasoning(1)),
                part(1, Part::Text(0)),
                part(1, Part::Tool(3)),
                part(2, Part::Text(0)),
                Spec::Footer(MessageKey(2)),
            ]
        );
        let usage = reduce(Messages::of(&list), true);
        assert_eq!(
            usage.last(),
            Some(&Spec::TurnUsage { messages: vec![MessageKey(1), MessageKey(2)], previous: None })
        );
    }

    #[test]
    fn a_turn_reads_back_to_the_idle_marker_before_it() {
        let step = |id: &str, created: u64| {
            let mut step = assistant(id, json!([{ "type": "text", "text": "Reading on." }]), Some("stop"));
            step["time"] = json!({ "created": created, "completed": created + 1000 });
            step
        };
        let list = messages(json!([
            step("msg_1", 2000),
            { "id": "msg_2", "type": "user", "text": "Check the tests too.", "time": { "created": 5000 } },
            step("msg_3", 8000),
            { "id": "msg_4", "type": "idle", "outcome": "succeeded", "time": { "created": 9000 } },
            step("msg_5", 10_000),
        ]));
        // A reply's text or a steer does not start a turn in a session with idle markers; a legacy session's does.
        assert!(turn_cut(&list, 2, false) && !turn_cut(&list, 2, true) && !turn_cut(&list, 4, false));
        let duration = |at: usize, front| {
            let SessionMessageInfo::Assistant(step) = &list[at] else { panic!("{at} is no step") };
            footer::turn_duration(&list, step, Some(at), false, front)
        };
        // The turn a trim cut measures from when it started, not from the steer; the next turn does not.
        assert_eq!((duration(2, None), duration(2, Some(1000.0)), duration(4, Some(1000.0))), (4000.0, 8000.0, 1000.0));
    }

    #[test]
    fn a_shape_changes_with_the_rows_and_not_with_streamed_content() {
        let streaming = assistant(
            "msg_1",
            json!([
                { "type": "reasoning", "text": "think", "time": { "created": 1 } },
                { "type": "text", "text": "a" },
                { "type": "tool", "id": "call_1", "name": "read", "state": { "status": "streaming", "input": "" }, "time": { "created": 1 } },
            ]),
            None,
        );
        let base = shape(&messages(json!([streaming.clone()]))[0]);
        let edit = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut message = streaming.clone();
            change(&mut message);
            shape(&messages(json!([message]))[0])
        };
        assert_eq!(edit(&|m| m["content"][1]["text"] = json!("a longer answer")), base);
        assert_eq!(edit(&|m| m["content"][0]["text"] = json!("thinking more")), base);
        assert_eq!(
            edit(&|m| m["content"][2]["state"] = json!({ "status": "running", "input": {}, "metadata": {} })),
            base
        );
        assert_eq!(edit(&|m| m["content"].as_array_mut().unwrap().push(json!({ "type": "text", "text": "" }))), base);
        let changes: [&dyn Fn(&mut serde_json::Value); 8] = [
            &|m| m["content"][1]["text"] = json!("  "),
            // An empty text before the answer moves its ordinal.
            &|m| m["content"].as_array_mut().unwrap().insert(0, json!({ "type": "text", "text": "" })),
            &|m| m["content"][0]["time"]["completed"] = json!(2),
            &|m| m["content"][2]["name"] = json!("shell"),
            &|m| m["content"].as_array_mut().unwrap().insert(0, json!({ "type": "text", "text": "b" })),
            &|m| m["finish"] = json!("stop"),
            &|m| m["error"] = json!({ "type": "provider", "message": "boom" }),
            &|m| m["retry"] = json!({ "attempt": 1, "at": 2, "error": { "type": "provider", "message": "busy" } }),
        ];
        for change in changes {
            assert_ne!(edit(change), base);
        }
    }

    #[test]
    fn the_window_follows_the_tail_until_pinned() {
        let specs: Vec<Spec> = (0..100).map(|index| Spec::Message(MessageKey(index))).collect();
        let weights = vec![1; 100];
        assert_eq!(window_start(&Start::Tail, &specs, &weights), 100 - TAIL_ROWS);
        assert_eq!(window_start(&Start::Top, &specs, &weights), 0);
        let pinned = Start::Row(RowKey::Message(MessageKey(10)));
        assert_eq!(window_start(&pinned, &specs, &weights), 10);
        // A pinned row inside the tail still mounts the whole tail; a vanished one falls back.
        let late = Start::Row(RowKey::Message(MessageKey(90)));
        assert_eq!(window_start(&late, &specs, &weights), 100 - TAIL_ROWS);
        let gone = Start::Row(RowKey::Message(MessageKey(1000)));
        assert_eq!(window_start(&gone, &specs, &weights), 100 - TAIL_ROWS);
        assert_eq!(window_start(&Start::Tail, &specs[..5], &weights[..5]), 0);
        let mut heavy = weights.clone();
        heavy[95] = 10;
        assert_eq!(window_start(&Start::Tail, &specs, &heavy), 100 - TAIL_ROWS + 9);
    }
}
