//! Shell tool view with paged output for named shells.

use std::borrow::Cow;

use opencode_api::generated::ShellID;
use opencode_tui_ui::motion::Spinner;
use opencode_tui_ui::tool_info::ShellInput;
use opentui::input::strip_ansi_sequences;

use super::dispatch::{Block, BlockTool, Header, Props, Status, content_width, format_path, paint_badge, status_badge};
use crate::prelude::*;
use crate::routes::session::messages::list::{Context, Switch};
use crate::routes::session::messages::shell::{Output, collapse_shell_output};

const MAX_LINES: usize = 10;

pub struct Shell(Rc<Inner>);

struct Inner {
    tui: Weak<Tui>,
    app: App,
    theme: Live,
    block: BlockTool,
    /// Restyles the body in place, so a running spinner keeps its frame.
    paints: Paints,
    body: View,
    call: RefCell<Option<Call>>,
    /// The output of a call without a shell ID, or of a stopped one: kept apart from [`Call`], so an update that
    /// changes nothing compares it instead of copying it.
    printed: RefCell<Option<String>>,
    expanded: Switch,
    output: RefCell<Output>,
    was_running: Cell<bool>,
    listed: Cell<bool>,
    interval: Cell<Option<TimerId>>,
    painted: RefCell<Option<Paint>>,
}

#[derive(Clone, PartialEq)]
struct Call {
    shell: Option<String>,
    command: Option<String>,
    workdir: String,
    status: Status,
    background: bool,
    permission: bool,
    error: Option<String>,
    width: i64,
    directory: Option<String>,
}

#[derive(PartialEq)]
struct Paint {
    command: bool,
    running: bool,
    streaming: bool,
    expanded: bool,
    input: String,
    output: String,
    background: bool,
    permission: bool,
    /// In Quiet, where the live line alone spins.
    still: bool,
}

impl Shell {
    pub fn new(cx: &Context<'_>) -> Self {
        let block = BlockTool::new(cx);
        let body = View::new(cx.app).column().gap(1);
        block.children().add(&body);
        block.show_children(true);
        let inner = Rc::new(Inner {
            tui: cx.tui.weak(),
            app: cx.app.clone(),
            theme: cx.tui.live_theme(),
            block,
            paints: Paints::default(),
            body,
            call: RefCell::default(),
            printed: RefCell::default(),
            expanded: cx.toggles.switch(),
            output: RefCell::default(),
            was_running: Cell::new(false),
            listed: Cell::new(false),
            interval: Cell::new(None),
            painted: RefCell::default(),
        });
        inner.block.on_click(bind!(inner, |inner| {
            let expanded = inner.expanded.flip();
            inner.refresh();
            if expanded {
                inner.load(!inner.background_running());
            }
            inner.watch();
            inner.paint();
        }));
        Self(inner)
    }

    pub fn root(&self) -> &View {
        self.0.block.root()
    }

    pub fn restyle(&self, cx: &Context<'_>) {
        self.0.block.restyle();
        self.0.paints.restyle(cx.theme);
    }

    pub fn update(&self, cx: &Context<'_>, props: &Props<'_>) {
        let shell = props.metadata.get("shellID").and_then(serde_json::Value::as_str).map(str::to_owned);
        let status = props.status();
        // A session can move while its shell still runs in the original location.
        let directory = shell
            .as_ref()
            .and_then(|id| cx.state.shell(&ShellID(id.clone())).map(|shell| shell.location.directory.clone()))
            .or(cx.directory.map(str::to_owned));
        let stopped = stopped(props);
        let printed = || match stopped {
            Some((output, _)) => Some(Cow::Borrowed(output)),
            None if shell.is_some() => None,
            None => props.output(),
        };
        // A sibling's update or a refit changes none of the output: compare it with what shows before copying it.
        let same = match stopped {
            None if shell.is_none() => props.output_is(self.0.printed.borrow().as_deref()),
            _ => self.0.printed.borrow().as_deref() == printed().as_deref(),
        };
        if !same {
            *self.0.printed.borrow_mut() = printed().map(Cow::into_owned);
        }
        let call = Call {
            shell,
            command: ShellInput(props.input).command().str().map(str::to_owned),
            workdir: format_path(cx, ShellInput(props.input).workdir().str()),
            status,
            background: status == Status::Completed
                && props.metadata.get("status").and_then(serde_json::Value::as_str) == Some("running"),
            permission: props.permission,
            error: stopped.map(|(_, notice)| notice).or(props.error()).map(str::to_owned),
            width: content_width(cx),
            directory,
        };
        let listed = call.shell.as_ref().is_some_and(|id| cx.state.shell(&ShellID(id.clone())).is_some());
        let unchanged = self.0.listed.replace(listed) == listed && same && self.0.call.borrow().as_ref() == Some(&call);
        let first = self.0.call.replace(Some(call)).is_none();
        self.0.expanded.key(format!("shell {}", props.part.id));
        // A row built again for a call the reader opened reads its output, as the click that opened it did.
        if first && self.0.expanded.get() {
            self.0.load(!self.0.background_running());
        }
        self.0.watch();
        // A change to another part of the message updates this row too: nothing it shows changed.
        if !unchanged {
            self.0.paint();
        }
    }
}

/// `stoppedShell`: a call the user stopped fails with its output followed by a notice, which its metadata names. Its
/// output shows like a finished call's and only the notice as the error. A plugin that rewrote the error gets it shown
/// as is.
fn stopped<'a>(props: &'a Props<'_>) -> Option<(&'a str, &'a str)> {
    if props.status() != Status::Error || props.metadata.get("interrupted") != Some(&serde_json::Value::Bool(true)) {
        return None;
    }
    let notice =
        props.metadata.get("notice").and_then(serde_json::Value::as_str).filter(|notice| !notice.is_empty())?;
    let output = props.error()?.strip_suffix(notice)?;
    Some((output.trim_end_matches('\n'), notice))
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.0.stop();
    }
}

impl Inner {
    fn background_running(&self) -> bool {
        self.listed.get()
    }

    fn refresh(&self) {
        let Some(id) = self.call.borrow().as_ref().and_then(|call| call.shell.clone()) else { return };
        let listed = self.tui.upgrade().is_some_and(|tui| tui.data.read(|state| state.shell(&ShellID(id)).is_some()));
        self.listed.set(listed);
    }

    /// The polling effect: read the output every second while the shell runs (a background one only
    /// while expanded), and drain it once when the shell stops.
    fn watch(self: &Rc<Self>) {
        if !self.background_running() {
            self.stop();
            if self.was_running.replace(false) {
                self.load(true);
            }
            return;
        }
        self.was_running.set(true);
        let background = self.call.borrow().as_ref().is_some_and(|call| call.background);
        if background && !self.expanded.get() {
            self.stop();
            return;
        }
        if self.interval.get().is_some() {
            return;
        }
        self.load(false);
        let timer = self.app.set_interval(
            Duration::from_secs(1),
            bind!(self, |inner, _| {
                inner.refresh();
                if inner.background_running() {
                    inner.load(false);
                    return;
                }
                inner.watch();
                inner.paint();
            }),
        );
        self.interval.set(Some(timer));
    }

    fn stop(&self) {
        if let Some(timer) = self.interval.take() {
            self.app.cancel_timer(timer);
        }
    }

    fn load(self: &Rc<Self>, drain: bool) {
        let (id, directory) = {
            let call = self.call.borrow();
            let Some(call) = call.as_ref() else { return };
            if call.status == Status::Completed && self.printed.borrow().is_some() {
                return;
            }
            let Some(id) = &call.shell else { return };
            (ShellID(id.clone()), call.directory.clone())
        };
        let Some(tui) = self.tui.upgrade() else { return };
        let pages = self.output.borrow_mut().start(tui.data.client(), id, directory, drain);
        let Some(pages) = pages else { return };
        tui.app.spawn(
            pages,
            bind!(self, |inner, _, pages| {
                let read = inner.output.borrow_mut().finish(pages);
                if read.again {
                    inner.load(true);
                }
                // A poll of a running shell that read nothing shows nothing new.
                if read.changed {
                    inner.paint();
                }
            }),
        );
    }

    fn paint(&self) {
        let call = self.call.borrow();
        let Some(call) = call.as_ref() else { return };
        let theme = &self.theme.get();
        let expanded = self.expanded.get();
        let running = call.status == Status::Running || self.background_running();
        let still = self.block.still();
        let spins = running && !still;
        let output = self.output_text(call, expanded);
        let max_chars = MAX_LINES * (call.width - 8 - if spins { 2 } else { 0 }).max(20) as usize;
        let prefix = if !call.workdir.is_empty() && call.workdir != "." {
            format!("cd {} && ", call.workdir)
        } else {
            String::new()
        };
        let input = match &call.command {
            Some(command) if !command.is_empty() => {
                format!("{}{prefix}{command}", if spins { "" } else { "$ " })
            }
            _ => String::new(),
        };
        let collapsed = collapse_shell_output(&input, &output, MAX_LINES, max_chars);
        self.block.set(Block {
            header: Header::None,
            spinner: false,
            permission: call.permission,
            error: call.error.clone(),
            clickable: call.shell.is_some() || collapsed.overflow,
            width: call.width,
        });
        let paint = Paint {
            command: call.command.as_deref().is_some_and(|command| !command.is_empty()),
            running,
            streaming: call.status == Status::Streaming,
            expanded,
            input: if expanded { input } else { collapsed.input },
            output: if expanded { output } else { collapsed.output },
            background: call.background,
            permission: call.permission,
            still,
        };
        if self.painted.borrow().as_ref() == Some(&paint) {
            return;
        }
        let app = &self.app;
        let body = &self.body;
        body.clear();
        self.paints.clear();
        let wrap = if expanded { WrapMode::Word } else { WrapMode::Char };
        let limit = |text: Text| if expanded { text } else { text.max_height(2) };
        let permission = paint.permission;
        let color = move |theme: &Theme| if permission { theme.text.feedback.warning.base } else { theme.text.base };
        let spinner = |spinner: Spinner| {
            let painted = spinner.clone();
            self.paints.add(theme, move |theme| painted.set_color(color(theme)));
            spinner
        };
        let text = |text: Text, fg: fn(&Theme) -> Color| {
            let painted = text.clone();
            self.paints.add(theme, move |theme| {
                painted.fg(fg(theme));
            });
            text
        };
        if !paint.command {
            if (paint.running || paint.streaming) && !paint.still {
                body.add(&spinner(Spinner::new(app).label("Writing command…")));
            } else {
                body.add(&text(Text::new(app, "Writing command…"), |theme| theme.text.muted));
            }
        } else {
            if paint.running && !paint.still {
                let spinner = spinner(Spinner::new(app));
                let input = limit(Text::new(app, paint.input.clone()).wrap(wrap).grow(1.0).min_width(0));
                let painted = input.clone();
                self.paints.add(theme, move |theme| {
                    painted.fg(color(theme));
                });
                body.add(&View::new(app).row().gap(1).child(&spinner).child(&input));
            } else {
                body.add(&text(limit(Text::new(app, paint.input.clone()).wrap(wrap)), |theme| theme.text.base));
            }
            if !paint.output.is_empty() {
                body.add(&text(Text::new(app, paint.output.clone()), |theme| theme.text.muted));
            }
        }
        if paint.background {
            let badge = status_badge(app, theme, "Background", true);
            body.add(&badge);
            self.paints.keep(move |theme| paint_badge(&badge, theme, true));
        }
        *self.painted.borrow_mut() = Some(paint);
    }

    fn output_text(&self, call: &Call, expanded: bool) -> String {
        if call.status == Status::Streaming {
            return String::new();
        }
        let printed = self.printed.borrow();
        if call.shell.is_none() {
            return strip_ansi_sequences(printed.as_deref().unwrap_or_default().trim());
        }
        if call.background && !expanded {
            return String::new();
        }
        if call.status == Status::Completed
            && let Some(output) = printed.as_deref()
        {
            return strip_ansi_sequences(output.trim());
        }
        let loaded = self.output.borrow();
        let source = if loaded.text.is_empty() { printed.as_deref().unwrap_or_default() } else { loaded.text.as_str() };
        let text = strip_ansi_sequences(source.trim());
        if loaded.truncated {
            return format!("[earlier output omitted]\n{text}");
        }
        text
    }
}
