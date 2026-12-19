//! Scroll commands, history loading, and the jump-to-latest hint.

use opencode_local::cli_config::{Grouping, Info, SubmitScroll, Verbosity, Visibility};
use opentui::input::MouseEventKind;

use super::grouping::DEFAULT_VERBOSITY;
use super::messages::list::{ScrollAnchor, Transcript};
use crate::dialogs::settings;
use crate::prelude::*;

pub struct Controls(pub(super) Rc<Inner>);

pub(super) struct Inner {
    pub(super) tui: Weak<Tui>,
    pub(super) this: Weak<Inner>,
    pub(super) transcript: Transcript,
    theme: RefCell<Theme>,
    latest: View,
    latest_text: Text,
    latest_hover: Cell<bool>,
    /// Space after the rows, so a message near the end can align to the top (`NAVIGATION_SLACK_ID`).
    slack: View,
    pub(super) slack_height: Cell<f64>,
    /// The message navigation aligned last (`navigationMessage`).
    pub(super) navigation: RefCell<Option<String>>,
    /// `session.first` is loading the history.
    pub(super) first_jump: Cell<bool>,
    /// Counts `session.first`'s jumps, so the page read of one that ended ends no later one.
    jumps: Cell<u64>,
    away: Cell<bool>,
    /// The transcript's last row, where Quiet's live line is, is out of the view ([`Inner::line_away`]).
    line_away: Cell<bool>,
    /// The prompt whose footer counts the background work in the line's place while it is out of view.
    prompt: RefCell<Weak<crate::prompt::editor::Inner>>,
    chrome: RefCell<Weak<crate::subagents::chrome::Inner>>,
    scrollbar: Cell<bool>,
    /// Do not overwrite the saved position until restoration finishes.
    restored: Cell<bool>,
    layers: RefCell<Vec<Disposer>>,
    /// The terminal resize handler, which ends message navigation.
    resize: Cell<Option<HandlerId>>,
    /// The settings listener, until the controls drop.
    settings: RefCell<Option<Disposer>>,
    /// The settings that lay the rows out, as the listener last read them.
    arrangement: Cell<Arrangement>,
}

/// The settings that lay the rows out: grouping, verbosity, thinking and the Quiet transcript experiment.
type Arrangement = (Option<Grouping>, Option<Verbosity>, Option<Visibility>, bool);

fn arrangement(info: &Info) -> Arrangement {
    let session = info.session.as_ref();
    (
        session.and_then(|session| session.grouping),
        session.and_then(|session| session.verbosity),
        session.and_then(|session| session.thinking),
        info.experiment(super::grouping::QUIET_TRANSCRIPT),
    )
}

impl Controls {
    pub fn new(tui: &Tui, transcript: &Transcript) -> Self {
        let app = &tui.app;
        let theme = tui.page();
        let latest_text = Text::new(app, "Jump to latest ↓").fg(theme.text.action.secondary.base);
        let latest = View::new(app).padding_edge(Edge::Left, 1).visible(false).child(&latest_text);
        transcript.status().add(&latest);
        // Visible while empty too, so its place marks the end of the rows.
        let slack = View::new(app).shrink(0.0).height(0);
        transcript.scroll().add(&slack);
        let inner = Rc::new_cyclic(|this| Inner {
            tui: tui.weak(),
            this: this.clone(),
            transcript: transcript.clone(),
            theme: RefCell::new(theme),
            latest,
            latest_text,
            latest_hover: Cell::new(false),
            slack,
            slack_height: Cell::new(0.0),
            navigation: RefCell::default(),
            first_jump: Cell::new(false),
            jumps: Cell::new(0),
            away: Cell::new(false),
            line_away: Cell::new(false),
            prompt: RefCell::default(),
            chrome: RefCell::default(),
            scrollbar: Cell::new(false),
            restored: Cell::new(false),
            layers: RefCell::default(),
            resize: Cell::new(None),
            settings: RefCell::default(),
            arrangement: Cell::new(arrangement(&tui.settings.info())),
        });
        inner.install(tui);
        Self(inner)
    }

    pub fn restyle(&self, tui: &Tui) {
        *self.0.theme.borrow_mut() = tui.page();
        self.0.paint();
    }

    /// Follow a submission to the newest rows unless `session.submit_scroll` is `keep`. The prompt's footer hears as
    /// the reader scrolls Quiet's live line away and back.
    pub fn follow_chrome(&self, chrome: &crate::subagents::chrome::Chrome) {
        *self.0.chrome.borrow_mut() = chrome.weak();
    }

    pub fn follow_submits(&self, prompt: &crate::prompt::editor::Prompt) {
        *self.0.prompt.borrow_mut() = prompt.weak();
        let weak = Rc::downgrade(&self.0);
        prompt.on_submit(move |tui| {
            let keep =
                tui.settings.info().session.and_then(|session| session.submit_scroll) == Some(SubmitScroll::Keep);
            // Short of the tail, the window would not show the submission at all.
            let Some(inner) = weak.upgrade() else { return };
            let detached = inner
                .transcript
                .session()
                .is_some_and(|session| tui.data.read(|state| state.has_newer_messages(&session)));
            if !keep || detached {
                inner.to_bottom(tui);
            }
        });
    }

    /// Once the session's first sync is done, returns to where the reader left the tab, unless they
    /// moved meanwhile (`restoreScrollPosition`).
    pub fn restore(&self, tui: &Tui) {
        let inner = &self.0;
        let Some(session) = inner.transcript.session() else { return };
        // A window short of the tail is away from the bottom without a move of the reader's.
        let detached = tui.data.read(|state| state.has_newer_messages(&session));
        let anchor = (!inner.is_away() || detached)
            .then(|| tui.tabs.scroll_anchor(tui, &session.0))
            .flatten()
            .filter(|anchor| inner.transcript.mount_around(tui, anchor));
        let Some(anchor) = anchor else { return inner.restored.set(true) };
        inner.transcript.scroll().sticky(false);
        inner.restore_step(tui, anchor);
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(tui) = self.tui.upgrade() {
            self.save_anchor(&tui, self.is_away());
            if let (true, Some(session)) = (self.line_away.get(), self.transcript.session()) {
                crate::plugins::host::scrolled_away(&tui, &session, false);
            }
            dispose(&tui, std::mem::take(&mut *self.layers.borrow_mut()));
            if let Some(id) = self.resize.take() {
                tui.app.remove_handler(id);
            }
        }
    }
}

/// Unregisters `layers`. A command may drop the view while the keymap runs it, so they go afterwards.
fn dispose(tui: &Tui, layers: Vec<Disposer>) {
    tui.app.defer(move |_| drop(layers));
}

impl Inner {
    fn install(&self, tui: &Tui) {
        self.configure(&tui.settings.info());
        let weak = self.this.clone();
        *self.settings.borrow_mut() = Some(tui.settings.subscribe(bind!(weak, |inner, tui| {
            let info = tui.settings.info();
            inner.configure(&info);
            inner.register(tui);
            // Message navigation's slack was laid out for the rows another grouping, verbosity, thinking or experiment
            // showed.
            let rows = arrangement(&info);
            if inner.arrangement.replace(rows) != rows {
                inner.clear_navigation();
            }
            // A verbosity that folds more can leave the rows shorter than the view. At the tail nothing is below them.
            if inner.transcript.at_end() {
                return;
            }
            after_layout(
                &tui.app,
                bind!(inner.this, |inner| {
                    if let Some(tui) = inner.tui.upgrade() {
                        inner.fill(&tui);
                    }
                }),
            );
        })));
        let weak = self.this.clone();
        self.latest.mouse_pointer(MousePointer::POINTER).on_click(bind!(weak, |inner, _, _| {
            let Some(tui) = inner.tui.upgrade() else { return };
            inner.to_bottom(&tui);
        }));
        let weak = self.this.clone();
        self.latest.on_hover(bind!(weak, |inner, _, hovered| {
            inner.latest_hover.set(hovered);
            inner.paint();
        }));
        // The wheel and the content's growth move the view; the label follows after they settle. The wheel ends message
        // navigation and drops its slack, as the keys do.
        let weak = self.this.clone();
        self.transcript.scroll().on_mouse(move |cx, event| {
            if !matches!(event.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) {
                return;
            }
            let Some(inner) = weak.upgrade() else { return };
            // Clearing the slack follows the bottom it laid out, which a step up then leaves: following waits for the
            // layout without the slack, and returns with the tail if the view is at the bottom then.
            let from_slack = event.kind == MouseEventKind::ScrollUp && inner.slack_height.get() > 0.0;
            inner.clear_navigation();
            if from_slack {
                inner.transcript.scroll().sticky(false);
                after_layout(
                    cx.app(),
                    bind!(weak, |inner| {
                        if let Some(tui) = inner.tui.upgrade()
                            && !inner.is_away()
                        {
                            inner.transcript.follow(&tui, true);
                        }
                        inner.update_away();
                    }),
                );
            }
            cx.set_timeout(Duration::ZERO, bind!(weak, |inner, _| inner.update_away()));
        });
        self.transcript.scroll().content_view().on_resize(bind!(self.this, |inner, _, _| {
            if !inner.transcript.resizing() {
                inner.update_away();
            }
        }));
        // The view's own height changes as the prompt grows or shrinks, or a dock or Find's bar comes or goes; the hint
        // and Quiet's line follow once the view follows its bottom.
        self.transcript.scroll().on_resize(bind!(self.this, |inner, cx, _| {
            after_layout(
                cx.app(),
                bind!(inner.this, |inner| {
                    if !inner.transcript.resizing() {
                        inner.update_away();
                    }
                }),
            );
        }));
        self.transcript.on_placed(bind!(self.this, |inner| inner.update_away()));
        self.transcript.on_regroup(bind!(self.this, |inner| inner.clear_navigation()));
        // A resize ends message navigation and drops its slack; the hint follows once the new size is laid out.
        self.resize.set(Some(tui.app.on_resize(bind!(self.this, |inner, cx, _, _| {
            inner.clear_navigation();
            inner.update_away_after_resize(cx.app());
        }))));
        let weak = self.this.clone();
        self.transcript.publish(
            tui,
            Rc::new(move |verb| {
                if let Some(inner) = weak.upgrade() {
                    inner.plugin_scroll(verb);
                }
            }),
        );
        self.register(tui);
    }

    /// A plugin's verb on the published transcript (`Viewport::Transcript`), along the wheel's path in the direction
    /// it asks for, also at an edge: `session.first`'s jump and message navigation end, the window reveals rows or
    /// follows, the hint and the tab's anchor follow, and the plugins told about the transcript hear of the move.
    /// `Edge::Bottom` is the tail, as "Jump to latest" goes.
    fn plugin_scroll(&self, verb: &opencode_plugin::abi::v2::Scroll) {
        use opencode_plugin::abi::v2::{Edge, Scroll};
        let Some(tui) = self.tui.upgrade() else { return };
        self.transcript.clear_resize_pin();
        let scroll = self.transcript.scroll();
        let (_, top) = scroll.scroll_position();
        let up = match verb {
            Scroll::By { rows } => {
                scroll.scroll_by(0.0, f64::from(*rows));
                *rows < 0
            }
            Scroll::Offset { offset } => {
                scroll.scroll_to(0.0, f64::from(*offset));
                f64::from(*offset) < top
            }
            Scroll::Edge { edge: Edge::Top } => {
                scroll.scroll_to(0.0, 0.0);
                true
            }
            Scroll::Edge { edge: Edge::Bottom } => {
                self.to_bottom(&tui);
                opencode_plugin::behave::transcript_moved(&tui.app);
                return;
            }
            _ => return,
        };
        self.clear_navigation();
        if !(up && self.transcript.reveal_older(&tui) || !up && self.transcript.reveal_newer(&tui)) {
            self.transcript.follow(&tui, !up);
        }
        self.update_away();
        opencode_plugin::behave::transcript_moved(&tui.app);
    }

    /// "Jump to latest" and the scrollbar in the theme.
    fn paint(&self) {
        let theme = self.theme.borrow();
        let action = &theme.text.action.secondary;
        self.latest_text.fg(if self.latest_hover.get() { action.hovered } else { action.base });
        self.transcript.scroll().scrollbar_colors(theme.border.base, theme.decrease(&theme.background.raised.base, 1));
    }

    fn configure(&self, info: &Info) {
        let session = info.session.as_ref();
        let scrollbar = session.and_then(|session| session.scrollbar).unwrap_or(false);
        self.scrollbar.set(scrollbar);
        let scroll = self.transcript.scroll();
        scroll.scrollbars(scrollbar);
        self.paint();
        self.transcript.pad_for_scrollbar(u16::from(scrollbar));
        opencode_tui_ui::scroll::apply(scroll, crate::dialogs::scroll_config(info));
    }

    /// Register scroll commands with their focus and mode restrictions.
    pub(super) fn register(&self, tui: &Tui) {
        dispose(tui, std::mem::take(&mut *self.layers.borrow_mut()));
        let command = |id: &str, title: &str, run: fn(&Inner, &Tui)| {
            TuiCommand::new(
                id,
                bind!(self.this, |inner, _, _| {
                    let Some(tui) = inner.tui.upgrade() else { return };
                    run(&inner, &tui);
                    tui.dialogs.clear();
                }),
            )
            .title(title)
            .group("Session")
            .bind(Bind::Off)
        };
        let info = tui.settings.info();
        let session = info.session.unwrap_or_default();
        let grouping = session.grouping != Some(Grouping::None);
        let verbosity = session.verbosity.unwrap_or(DEFAULT_VERBOSITY);
        let commands = vec![
            command("session.page.up", "Page up", |inner, tui| inner.move_by(tui, -inner.height() / 2.0)),
            command("session.page.down", "Page down", |inner, tui| inner.move_by(tui, inner.height() / 2.0)),
            command("session.line.up", "Line up", |inner, tui| inner.move_by(tui, -1.0)),
            command("session.line.down", "Line down", |inner, tui| inner.move_by(tui, 1.0)),
            command("session.half.page.up", "Half page up", |inner, tui| inner.move_by(tui, -inner.height() / 4.0)),
            command("session.half.page.down", "Half page down", |inner, tui| inner.move_by(tui, inner.height() / 4.0)),
            command("session.first", "First message", Inner::first),
            command("session.last", "Last message", Inner::to_bottom),
            command("session.toggle.scrollbar", "Toggle session scrollbar", |inner, tui| {
                let next = !inner.scrollbar.get();
                set(tui, "scrollbar", Value::Bool(next));
            }),
            command(
                "session.toggle.exploration_grouping",
                if grouping { "Show tool calls individually" } else { "Group related tool calls" },
                |_, tui| {
                    let grouping =
                        tui.settings.info().session.and_then(|session| session.grouping) != Some(Grouping::None);
                    set(tui, "grouping", Value::from(if grouping { "none" } else { "auto" }));
                },
            ),
            command(
                "session.verbosity.cycle",
                &format!("Verbosity: {}", opencode_tui_ui::locale::titlecase(verbosity.as_str())),
                |_, tui| {
                    let current =
                        tui.settings.info().session.and_then(|session| session.verbosity).unwrap_or(DEFAULT_VERBOSITY);
                    let next = match current {
                        Verbosity::Low => "medium",
                        Verbosity::Medium => "high",
                        Verbosity::High => "low",
                    };
                    set(tui, "verbosity", Value::from(next));
                },
            )
            .palette(),
            // Rust-only (E08-sticky-group-header), without a key: key names come from TypeScript. Listed while the first
            // line shows an open group's header.
            command("session.group.collapse", "Collapse group", |inner, tui| inner.transcript.collapse_group(tui))
                .palette()
                .enabled({
                    let this = self.this.clone();
                    Condition::when(move || this.upgrade().is_some_and(|inner| inner.transcript.collapsible()))
                }),
            // Without a key. Listed while a compaction with a summary is on screen.
            command("session.compaction.toggle", "Toggle compaction summary", |inner, tui| {
                inner.transcript.toggle_compaction(tui)
            })
            .palette()
            .enabled({
                let this = self.this.clone();
                Condition::when(move || this.upgrade().is_some_and(|inner| inner.transcript.shows_compaction()))
            }),
            command("session.messages_last_user", "Jump to last user message", Inner::last_user),
            command("session.message.next", "Next message", |inner, tui| inner.to_message(tui, true, false)),
            command("session.message.previous", "Previous message", |inner, tui| inner.to_message(tui, false, false)),
            command("session.message.user.next", "Next user message", |inner, tui| inner.to_message(tui, true, true)),
            command("session.message.user.previous", "Previous user message", |inner, tui| {
                inner.to_message(tui, false, true)
            }),
        ];
        let layers = [
            KeymapLayer::global(commands),
            // Not while the media viewer covers the transcript.
            KeymapLayer::global(Vec::new())
                .enabled(Condition::when(bind!(tui, |tui| !tui.media.viewer_open())))
                .bindings([
                    "session.page.up",
                    "session.page.down",
                    "session.line.up",
                    "session.line.down",
                    "session.half.page.up",
                    "session.half.page.down",
                ]),
            KeymapLayer::default().bindings([
                "session.first",
                "session.last",
                "session.toggle.scrollbar",
                "session.toggle.exploration_grouping",
                "session.verbosity.cycle",
                "session.messages_last_user",
                "session.message.next",
                "session.message.previous",
                "session.message.user.next",
                "session.message.user.previous",
            ]),
        ];
        for layer in layers {
            match tui.keymap.layer(layer) {
                Ok(disposer) => self.layers.borrow_mut().push(disposer),
                Err(error) => log::error!("session scroll keymap layer: {error}"),
            }
        }
    }

    pub(super) fn height(&self) -> f64 {
        f64::from(self.transcript.scroll().rect().height)
    }

    /// The height of what the slack follows. The content fills the viewport at least, so its own height can count
    /// rows that are not there.
    pub(super) fn rows_height(&self) -> f64 {
        let top = self.transcript.scroll().content_view().rect().screen_y;
        self.slack.rect().screen_y - top
    }

    /// `moveTranscript`: scrolls by `delta` rows. Near the top, older rows mount first and the move
    /// follows once they are laid out.
    fn move_by(&self, tui: &Tui, delta: f64) {
        self.clear_navigation();
        self.transcript.clear_resize_pin();
        let scroll = self.transcript.scroll().clone();
        if delta < 0.0 && self.transcript.reveal_older(tui) || delta > 0.0 && self.transcript.reveal_newer(tui) {
            let weak = self.this.clone();
            after_layout(&tui.app, move || {
                if let Some(inner) = weak.upgrade() {
                    inner.transcript.clear_resize_pin();
                }
                scroll.scroll_by(0.0, delta);
                if let Some(inner) = weak.upgrade() {
                    inner.update_away();
                }
            });
            return;
        }
        scroll.scroll_by(0.0, delta);
        self.transcript.follow(tui, delta > 0.0);
        self.update_away();
    }

    /// `session.first`: reads the first page in place of the loaded ones (unless they hold it), mounts the oldest rows,
    /// and scrolls to the top. The history hint shows meanwhile.
    fn first(&self, tui: &Tui) {
        if self.first_jump.get() {
            return;
        }
        self.clear_navigation();
        self.first_jump.set(true);
        self.jumps.set(self.jumps.get() + 1);
        let jump = self.jumps.get();
        self.transcript.hint().visible(true);
        self.update_away();
        let weak = self.this.clone();
        self.transcript.load_window(
            tui,
            None,
            bind!(weak, |inner, tui, result| {
                if !inner.jumping(jump) {
                    return;
                }
                match result {
                    Ok(true) => {}
                    // Another window read ended this one.
                    Ok(false) => return inner.end_first_jump(),
                    Err(error) => {
                        inner.end_first_jump();
                        return tui.toasts.error(error);
                    }
                }
                inner.transcript.mount_head(tui);
                let scroll = inner.transcript.scroll();
                scroll.sticky(false);
                scroll.scroll_to(0.0, 0.0);
                after_layout(
                    &tui.app,
                    bind!(inner.this, |inner| {
                        if let Some(tui) = inner.tui.upgrade() {
                            inner.fill_head(&tui, jump);
                        }
                    }),
                );
            }),
        );
    }

    /// `session.first`'s jump `jump` runs: no move of the reader's ended it, and no later jump began.
    fn jumping(&self, jump: u64) -> bool {
        self.first_jump.get() && self.jumps.get() == jump
    }

    /// Ends `session.first`'s jump at the top once the head is laid out. Folded turns can leave the head shorter than
    /// the view: it takes the rows below it first, until it fills (see [`Self::below`]). A move of the reader's
    /// meanwhile ends the jump, and with it the page read (`clear_navigation`).
    fn fill_head(&self, tui: &Tui, jump: u64) {
        if !self.jumping(jump) {
            return;
        }
        self.transcript.scroll().scroll_to(0.0, 0.0);
        let below = self.rows_height() < self.height()
            && self.below(tui, move |inner, tui, more| {
                if !inner.jumping(jump) {
                    return;
                }
                match more {
                    true => inner.fill_head(tui, jump),
                    false => inner.end_first_jump(),
                }
            });
        if !below {
            self.end_first_jump();
        }
    }

    /// Takes the rows below while the rows stop short of the view (see [`Self::below`]), once a change shortened them or
    /// grew the view, unless the reader moves meanwhile. Rows short of the view do not resize the content, so the hint
    /// follows here.
    fn fill(&self, tui: &Tui) {
        if self.first_jump.get() {
            return;
        }
        let (_, at) = self.transcript.scroll().scroll_position();
        let short = self.rows_height() < self.height();
        let below = short
            && self.below(tui, move |inner, tui, more| {
                if more && inner.transcript.scroll().scroll_position().1 == at {
                    inner.fill(tui);
                }
            });
        if !below {
            self.update_away();
        }
    }

    /// Mounts the rows below the window, or past the loaded ones reads the next newer page while the window stops short
    /// of the tail and holds fewer than [`opencode_store::MAX_MESSAGES`]. `then` runs once what came is laid out, with
    /// whether anything did (a page that fails or does not publish does not). Returns false when nothing is below.
    pub(super) fn below(&self, tui: &Tui, then: impl FnOnce(&Inner, &Tui, bool) + 'static) -> bool {
        let laid = bind!(self.this, |inner, tui: &Tui, more: bool| {
            after_layout(
                &tui.app,
                bind!(inner.this, |inner| {
                    if let Some(tui) = inner.tui.upgrade() {
                        then(&inner, &tui, more);
                    }
                }),
            )
        });
        if self.transcript.mount_newer(tui) {
            laid(tui, true);
            return true;
        }
        let room = self.transcript.session().is_some_and(|session| {
            tui.data.read(|state| state.messages(&session).len() < opencode_store::MAX_MESSAGES)
        });
        room && self.transcript.load_newer(tui, laid)
    }

    fn end_first_jump(&self) {
        self.first_jump.set(false);
        self.transcript.hint().visible(false);
        self.update_away();
    }

    pub(super) fn to_bottom(&self, tui: &Tui) {
        self.clear_navigation();
        // A window short of the tail stays so until the newest page lands, and "Jump to latest" with it.
        if let Some(session) = self.transcript.session() {
            tui.app.spawn(
                tui.data.message_latest(&session),
                bind!(self.this, |inner, _, result: Result<(), opencode_store::Error>| {
                    if let (Err(error), Some(tui)) = (result, inner.tui.upgrade()) {
                        tui.toasts.error(error.tui_message());
                    }
                    inner.update_away();
                }),
            );
        }
        self.transcript.to_tail(tui);
        self.away.set(false);
        self.hand_off(false);
        self.latest.visible(false);
        self.save_anchor(tui, false);
    }

    /// One step of `restoreScrollPosition` after a layout: puts the anchor's row back at its distance
    /// from the top, mounting newer rows or adding back the anchor's slack while the target is past the end. Only a
    /// row aligned at or below the top had slack to add back. Rows that shrank or a view that grew since can leave the
    /// target past the end still: the view then returns to the bottom rather than show blank rows below the last one.
    fn restore_step(&self, tui: &Tui, anchor: ScrollAnchor) {
        after_layout(
            &tui.app,
            bind!(self.this, |inner| {
                let Some(tui) = inner.tui.upgrade() else { return };
                let Some(target) = inner.transcript.anchor_top(&tui, &anchor) else {
                    inner.restored.set(true);
                    return inner.to_bottom(&tui);
                };
                let content = f64::from(inner.transcript.scroll().content_view().rect().height);
                let viewport = inner.height();
                let max = (content - viewport).max(0.0);
                if target > max {
                    if inner.transcript.mount_newer(&tui) {
                        return inner.restore_step(&tui, anchor);
                    }
                    let slack = super::navigation::slack(target, viewport, inner.rows_height());
                    if anchor.screen_y >= 0.0 && slack <= anchor.slack && slack > inner.slack_height.get() {
                        inner.set_slack(slack);
                        return inner.restore_step(&tui, anchor);
                    }
                }
                inner.restored.set(true);
                if target > max && inner.transcript.at_end() {
                    return inner.to_bottom(&tui);
                }
                inner.transcript.scroll().scroll_to(0.0, target.min(max));
                inner.update_away();
            }),
        );
    }

    /// `saveScrollAnchor`: the tab keeps the reader's row while they are away from the bottom.
    fn save_anchor(&self, tui: &Tui, away: bool) {
        if !self.restored.get() {
            return;
        }
        let Some(session) = self.transcript.session() else { return };
        let anchor = away.then(|| self.transcript.anchor(tui, self.slack_height.get())).flatten();
        tui.tabs.set_scroll_anchor(tui, &session.0, anchor);
    }

    pub(super) fn clear_navigation(&self) {
        if self.first_jump.replace(false) {
            self.transcript.hint().visible(false);
            // The first page, if it still comes, moves nothing now, and nor does a newer page.
            if let (Some(tui), Some(session)) = (self.tui.upgrade(), self.transcript.session()) {
                tui.data.message_window_cancel(&session);
                self.transcript.cancel_newer();
            }
        }
        let had = self.navigation.replace(None).is_some() || self.slack_height.get() > 0.0;
        if had {
            self.set_slack(0.0);
        }
    }

    pub(super) fn set_slack(&self, height: f64) {
        self.slack_height.set(height);
        self.slack.height(height.max(0.0) as u16);
        let navigating = self.navigation.borrow().is_some() || height > 0.0;
        self.transcript.navigating(navigating, height);
        self.transcript.scroll().sticky(!navigating && self.transcript.at_end() && !self.transcript.resizing());
    }

    /// Waits for the resize layout and any deferred `refit` or `mount_newer` re-anchor before updating the hint.
    fn update_away_after_resize(&self, app: &App) {
        let mut first = true;
        let weak = self.this.clone();
        app.animate(move |_, _| {
            if std::mem::take(&mut first) {
                return true;
            }
            let Some(inner) = weak.upgrade() else { return false };
            if inner.transcript.resizing() {
                return true;
            }
            inner.update_away();
            if let Some(tui) = inner.tui.upgrade() {
                inner.fill(&tui);
            }
            false
        });
    }

    /// `updateAwayFromBottom`: shows "Jump to latest" while the reader is away from the bottom.
    pub(super) fn update_away(&self) {
        let away = self.is_away();
        self.away.set(away);
        self.hand_off(self.line_away());
        self.latest.visible(away && !self.first_jump.get());
        if !away && !self.transcript.resizing() {
            self.transcript.scroll().sticky(true);
        }
        if let Some(tui) = self.tui.upgrade() {
            self.save_anchor(&tui, away);
        }
    }

    /// As the transcript's last row leaves the view or comes back, Quiet's live line and the prompt footer's pill hand
    /// the count of the background work to each other: the footer shows the pill while the reader is away, and the line
    /// fades in as they come back. Before the reader's place is restored, the line shows at once.
    fn hand_off(&self, away: bool) {
        if self.line_away.replace(away) == away {
            return;
        }
        let quiet = self.transcript.quiet();
        if let (Some(tui), Some(session)) = (self.tui.upgrade(), self.transcript.session()) {
            crate::plugins::host::scrolled_away(&tui, &session, away);
            // Only the footer reads it, and only while there is work to count; a fade it began draws itself on.
            if quiet
                && tui.data.read(|state| {
                    state.status(&session) == opencode_store::SessionStatus::Running
                        || crate::subagents::Busy::read(state, &session).any()
                })
            {
                let prompt = self.prompt.borrow().clone();
                let chrome = self.chrome.borrow().clone();
                tui.app.defer(bind!(tui, |tui, _| {
                    let changed = opencode_plugin::abi::Changed { local: true, ..Default::default() };
                    if let Some(prompt) = prompt.upgrade() {
                        prompt.tell_footer(&tui, &changed);
                    }
                    if let Some(chrome) = chrome.upgrade() {
                        chrome.tell_footer(&tui, &changed);
                    }
                }));
            }
        }
        if quiet && !away && self.restored.get() {
            self.transcript.fade_in_line();
        }
    }

    /// Whether the transcript's last row, where Quiet's live line is, is out of the view: the reader scrolled up from
    /// it, a tall revert banner below the rows pushed it above the view, or the window stops short of it. Message
    /// navigation's slack, the background hint and the revert banner below the rows leave it in view otherwise. The
    /// rows end where the content does but for those: the content view's resize, which runs this, comes before its rows
    /// are laid out in that round, so a row's place, the slack's too, is still the last frame's.
    fn line_away(&self) -> bool {
        let scroll = self.transcript.scroll();
        let below = self.slack_height.get() + self.transcript.trailing_height();
        let rows = f64::from(scroll.content_view().rect().height) - below;
        let top = scroll.scroll_position().1;
        !self.transcript.at_end() || top < (rows - self.height()).max(0.0).floor() || rows > 0.0 && top >= rows
    }

    fn is_away(&self) -> bool {
        let scroll = self.transcript.scroll();
        let (_, top) = scroll.scroll_position();
        let content = f64::from(scroll.content_view().rect().height);
        let bottom = (content - self.height()).max(0.0);
        self.navigation.borrow().is_some()
            || self.slack_height.get() > 0.0
            || self.first_jump.get()
            || !self.transcript.at_end()
            || top < bottom.floor()
    }
}

fn set(tui: &Tui, key: &'static str, value: Value) {
    settings::update(tui, move |root| settings::set_path(root, &["session", key], value));
}

/// Runs `continuation` once the next frame is laid out (`scroll.afterLayout`): the first step runs
/// before that frame, the second before the one after it.
pub(super) fn after_layout(app: &App, continuation: impl FnOnce() + 'static) {
    let mut continuation = Some(continuation);
    let mut first = true;
    app.animate(move |_, _| {
        if std::mem::take(&mut first) {
            return true;
        }
        if let Some(continuation) = continuation.take() {
            continuation();
        }
        false
    });
}
