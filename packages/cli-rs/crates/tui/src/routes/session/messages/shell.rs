//! Shell commands with their collapsible output and exit status.

use opencode_api::client::Client;
use opencode_api::generated::{
    LocationQueryInput, SessionMessageShell, SessionMessageShellExit, SessionMessageShellStatus, ShellID,
    ShellOutputInput,
};
use opencode_store::Data;
use opencode_tui_ui::motion::Spinner;
use opencode_util::text_boundary;
use opentui::input::strip_ansi_sequences;
use unicode_width::UnicodeWidthChar;

use super::list::{Context, Switch};

use crate::prelude::*;

/// Output retention and request limit, in UTF-16 code units.
const LIMIT: usize = 1024 * 1024;
const MAX_LINES: usize = 10;

pub struct Shell(Rc<Inner>);

struct Inner {
    app: App,
    theme: Live,
    data: Data,
    root: View,
    header: View,
    command: Text,
    output: Text,
    error: Text,
    props: RefCell<Option<Props>>,
    /// The message's output once the shell ended: kept apart from [`Props`], so an update that changes nothing
    /// compares it instead of copying it.
    printed: RefCell<Option<String>>,
    spinning: Cell<Option<bool>>,
    spinner: RefCell<Option<Spinner>>,
    expanded: Switch,
    hover: Cell<bool>,
    expandable: Cell<bool>,
    read: RefCell<Read>,
    this: Weak<Inner>,
}

#[derive(Clone, PartialEq)]
struct Props {
    shell: ShellID,
    command: String,
    running: bool,
    error: Option<String>,
    background: bool,
    location: Option<String>,
    width: usize,
    /// In Quiet, where the live line alone spins.
    still: bool,
}

#[derive(Default)]
struct Read {
    output: Output,
    was_running: bool,
    timer: Option<TimerId>,
}

/// Retain the tail of shell output across pages. Advance by the server cursor, not the length of the stripped display
/// text.
#[derive(Default)]
pub(crate) struct Output {
    pub(crate) text: String,
    pub(crate) truncated: bool,
    cursor: i64,
    reading: Reading,
}

#[derive(Default, PartialEq)]
enum Reading {
    #[default]
    Idle,
    Running,
    ThenDrain,
}

/// What one [`Output::start`] read: the pages' output, the cursor after them, and whether it skipped ahead.
pub(crate) type Pages = (Vec<String>, i64, bool);

/// What [`Output::finish`] did with a read.
pub(crate) struct Finished {
    /// Another drain was asked for while it ran.
    pub(crate) again: bool,
    /// The text changed: the read found output, or skipped some.
    pub(crate) changed: bool,
}

impl Output {
    /// Reads from the cursor; `drain` keeps reading to the end, skipping to the last [`LIMIT`] characters. `None`
    /// while a read runs: a drain asked meanwhile runs once it ends.
    pub(crate) fn start(
        &mut self,
        client: &Client,
        id: ShellID,
        directory: Option<String>,
        drain: bool,
    ) -> Option<impl Future<Output = Pages> + Send + use<>> {
        if self.reading != Reading::Idle {
            if drain {
                self.reading = Reading::ThenDrain;
            }
            return None;
        }
        self.reading = Reading::Running;
        let client = client.clone();
        let start = self.cursor;
        let location = directory.map(|directory| LocationQueryInput { directory: Some(directory) });
        Some(async move {
            let mut chunks = Vec::new();
            let mut cursor = start;
            let mut skipped = false;
            loop {
                let input = ShellOutputInput {
                    id: id.clone(),
                    location: location.clone(),
                    cursor: Some(cursor),
                    limit: Some(LIMIT as i64),
                };
                let Ok(response) = client.shell_output(&input).await else { break };
                let data = response.data;
                if !data.output.is_empty() {
                    chunks.push(data.output);
                }
                if data.cursor <= cursor {
                    break;
                }
                cursor = data.cursor;
                if !drain || cursor >= data.size {
                    break;
                }
                let tail = cursor.max(data.size - LIMIT as i64);
                if tail > cursor {
                    cursor = tail;
                    skipped = true;
                }
            }
            (chunks, cursor, skipped)
        })
    }

    /// Appends the finished read.
    pub(crate) fn finish(&mut self, (chunks, cursor, skipped): Pages) -> Finished {
        let changed = !chunks.is_empty() || skipped && !self.truncated;
        for chunk in chunks {
            let next = strip_ansi_sequences(&format!("{}{chunk}", self.text));
            let tail = text_boundary::tail(&next, LIMIT);
            self.text = if tail.len() < next.len() {
                self.truncated = true;
                tail.to_owned()
            } else {
                next
            };
        }
        self.truncated |= skipped;
        self.cursor = cursor;
        Finished { again: std::mem::take(&mut self.reading) == Reading::ThenDrain, changed }
    }
}

impl Shell {
    pub fn new(cx: &Context<'_>) -> Self {
        let theme = cx.theme;
        let raised = theme.background.raised.base;
        let command = Text::new(cx.app, "").fg(theme.text.base);
        let header = View::new(cx.app).column();
        let output = Text::new(cx.app, "").fg(theme.text.muted).visible(false);
        let body = View::new(cx.app).column().gap(1).child(&header).child(&output);
        let error = Text::new(cx.app, "").fg(theme.text.feedback.error.base).visible(false);
        let root = View::new(cx.app)
            .column()
            .shrink(0.0)
            .gap(1)
            .padding_edge(Edge::Top, 1)
            .padding_edge(Edge::Bottom, 1)
            .padding_edge(Edge::Left, 2)
            .padding_edge(Edge::Right, 2)
            .border(BorderStyle::Heavy)
            .border_sides(Sides::LEFT)
            .border_color(theme.background.base)
            .bg(raised)
            .child(&body)
            .child(&error);
        let inner = Rc::new_cyclic(|this| Inner {
            app: cx.app.clone(),
            theme: cx.tui.live_theme(),
            data: cx.tui.data.clone(),
            root,
            header,
            command,
            output,
            error,
            props: RefCell::default(),
            printed: RefCell::default(),
            spinning: Cell::new(None),
            spinner: RefCell::default(),
            expanded: cx.toggles.switch(),
            hover: Cell::new(false),
            expandable: Cell::new(false),
            read: RefCell::default(),
            this: this.clone(),
        });
        inner.root.on_hover(bind!(inner, |inner, _, hovered| {
            inner.root.mouse_pointer(opencode_tui_ui::click_pointer(inner.expandable.get()));
            inner.hover.set(hovered);
            inner.paint_background();
        }));
        inner.root.on_click(bind!(inner, |inner, _, _| {
            if !inner.expandable.get() {
                return;
            }
            if inner.expanded.flip() {
                let background = inner.props.borrow().as_ref().is_some_and(|props| props.background);
                inner.load(!background);
            }
            inner.render();
        }));
        Self(inner)
    }

    pub fn root(&self) -> &View {
        &self.0.root
    }

    pub fn restyle(&self) {
        let inner = &self.0;
        let theme = inner.theme.get();
        inner.command.fg(theme.text.base);
        inner.output.fg(theme.text.muted);
        inner.error.fg(theme.text.feedback.error.base);
        inner.root.border_color(theme.background.base);
        if let Some(spinner) = &*inner.spinner.borrow() {
            spinner.set_color(theme.text.base);
        }
        inner.paint_background();
    }

    pub fn update(&self, cx: &Context<'_>, message: &SessionMessageShell) {
        let error = match &message.status {
            SessionMessageShellStatus::Killed => Some("Command cancelled".to_owned()),
            SessionMessageShellStatus::Timeout => Some("Command timed out".to_owned()),
            _ => match &message.exit {
                Some(SessionMessageShellExit::Number(code)) if *code != 0.0 => {
                    Some(format!("Command exited with code {code}"))
                }
                Some(SessionMessageShellExit::String(code)) => Some(format!("Command exited with code {code}")),
                _ => None,
            },
        };
        let shell = cx.state.shell(&message.shell_id);
        let props = Props {
            shell: message.shell_id.clone(),
            command: message.command.clone(),
            running: message.status == SessionMessageShellStatus::Running,
            error,
            background: shell.is_some(),
            // A session can move while its shell still runs in the original location.
            location: shell.map(|shell| shell.location.directory.clone()).or_else(|| cx.directory.map(str::to_owned)),
            width: cx.content_width(),
            still: cx.groups.quiet(),
        };
        let printed = message.output.as_ref().map(|output| output.output.as_str());
        if self.0.printed.borrow().as_deref() != printed {
            *self.0.printed.borrow_mut() = printed.map(str::to_owned);
        } else if self.0.props.borrow().as_ref() == Some(&props) {
            return;
        }
        let background = props.background;
        let first = self.0.props.replace(Some(props)).is_none();
        self.0.expanded.key(format!("shell {}", message.id));
        // A row built again for a shell the reader opened reads its output, as the click that opened it did.
        if first && self.0.expanded.get() {
            self.0.load(!background);
        }
        self.0.poll(background);
        self.0.render();
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        if let Some(timer) = self.0.read.borrow_mut().timer.take() {
            self.0.app.cancel_timer(timer);
        }
    }
}

impl Inner {
    /// Reads output every second while the shell runs, and everything left once it stops.
    fn poll(&self, running: bool) {
        let mut read = self.read.borrow_mut();
        if !running {
            if let Some(timer) = read.timer.take() {
                self.app.cancel_timer(timer);
            }
            let drain = std::mem::take(&mut read.was_running);
            drop(read);
            if drain {
                self.load(true);
            }
            return;
        }
        read.was_running = true;
        if read.timer.is_some() {
            return;
        }
        read.timer =
            Some(self.app.set_interval(Duration::from_secs(1), bind!(self.this, |inner, _| inner.load(false))));
        drop(read);
        self.load(false);
    }

    fn load(&self, drain: bool) {
        let Some(props) = self.props.borrow().clone() else { return };
        if !props.running && self.printed.borrow().is_some() {
            return;
        }
        let pages = self.read.borrow_mut().output.start(self.data.client(), props.shell, props.location, drain);
        let Some(pages) = pages else { return };
        self.app.spawn(
            pages,
            bind!(self.this, |inner, _, pages| {
                let read = inner.read.borrow_mut().output.finish(pages);
                // A poll of a running shell that read nothing shows nothing new.
                if read.changed {
                    inner.render();
                }
                if read.again {
                    inner.load(true);
                }
            }),
        );
    }

    fn render(&self) {
        let Some(props) = self.props.borrow().clone() else { return };
        let theme = &self.theme.get();
        let spins = (props.running || props.background) && !props.still;
        let expanded = self.expanded.get();
        let output = {
            let read = &self.read.borrow().output;
            match (&*self.printed.borrow(), props.running) {
                (Some(output), false) => strip_ansi_sequences(output.trim()),
                (output, _) => {
                    let current =
                        if read.text.is_empty() { output.as_deref().unwrap_or_default() } else { read.text.as_str() };
                    let text = strip_ansi_sequences(current.trim());
                    if read.truncated { format!("[earlier output omitted]\n{text}") } else { text }
                }
            }
        };
        let width = props.width;
        let max_chars = MAX_LINES * 20.max(width.saturating_sub(8 + if spins { 2 } else { 0 }));
        let input = format!("{}{}", if spins { "" } else { "$ " }, props.command);
        let collapsed = collapse_shell_output(&input, &output, MAX_LINES, max_chars);
        let (input, output) = if expanded { (input, output) } else { (collapsed.input, collapsed.output) };
        // A shell message always has an ID, so its output can always open.
        self.expandable.set(true);
        self.paint_background();

        if self.spinning.replace(Some(spins)) != Some(spins) {
            self.header.clear();
            self.spinner.take();
            if spins {
                let spinner = Spinner::new(&self.app).color(theme.text.base);
                let row = View::new(&self.app)
                    .row()
                    .gap(1)
                    .child(&spinner)
                    .child(&self.command.clone().grow(1.0).min_width(0));
                self.header.add(&row);
                *self.spinner.borrow_mut() = Some(spinner);
            } else {
                self.header.add(&self.command);
            }
        }
        self.command.wrap(if expanded { WrapMode::Word } else { WrapMode::Char });
        if expanded {
            self.command.max_height(Length::Undefined);
        } else {
            self.command.max_height(2);
        }
        self.command.set_text(input);
        self.output.visible(!output.is_empty());
        self.output.set_text(output);
        self.error.visible(props.error.is_some());
        if let Some(error) = &props.error {
            self.error.set_text(strip_ansi_sequences(error));
        }
    }

    fn paint_background(&self) {
        let raised = self.theme.get().background.raised.base;
        self.root.bg(if self.hover.get() && self.expandable.get() {
            self.theme.get().decrease(&raised, 1)
        } else {
            raised
        });
    }
}

pub struct Collapsed {
    pub input: String,
    pub output: String,
    pub overflow: bool,
}

pub fn collapse_shell_output(input: &str, output: &str, max_lines: usize, max_chars: usize) -> Collapsed {
    if input.is_empty() {
        let overflow = overflows(output, max_lines, max_chars);
        return Collapsed {
            input: String::new(),
            output: if overflow { collapse_tail(output, max_lines, max_chars) } else { output.to_owned() },
            overflow,
        };
    }
    let line_chars = (max_chars / max_lines.max(1)).max(1);
    let (command, command_overflow, command_lines) = collapse_command(input, max_lines.min(2), line_chars);
    if output.is_empty() {
        return Collapsed { input: command, output: String::new(), overflow: command_overflow };
    }
    let lines = max_lines.saturating_sub(command_lines + 1).max(1);
    let chars = max_chars.saturating_sub(command.chars().count() + 2).max(1);
    let overflow = overflows(output, lines, chars);
    Collapsed {
        input: command,
        output: if overflow { collapse_tail(output, lines, chars) } else { output.to_owned() },
        overflow: command_overflow || overflow,
    }
}

/// Whether `output` has more than `max_lines` lines or `max_chars` characters. It reads no further than that, as the
/// collapsed previews do: a row shows ten lines of an output of any size.
fn overflows(output: &str, max_lines: usize, max_chars: usize) -> bool {
    max_lines == 0 || newlines(output).nth(max_lines - 1).is_some() || output.chars().nth(max_chars).is_some()
}

fn newlines(text: &str) -> impl DoubleEndedIterator<Item = usize> + '_ {
    text.bytes().enumerate().filter_map(|(at, byte)| (byte == b'\n').then_some(at))
}

/// `collapseToolOutput`: the first `max_lines` lines and `max_chars` characters, and whether it cut.
pub(crate) fn collapse_tool_output(output: &str, max_lines: usize, max_chars: usize) -> (String, bool) {
    if !overflows(output, max_lines, max_chars) {
        return (output.to_owned(), false);
    }
    let end = if max_lines == 0 { Some(0) } else { newlines(output).nth(max_lines - 1) };
    let head = &output[..end.unwrap_or(output.len())];
    let ellipsis = end.is_some() && max_lines > 0;
    if head.chars().take(max_chars + 1).count() + usize::from(ellipsis) > max_chars {
        let cut = head.char_indices().nth(max_chars.saturating_sub(1)).map_or(head.len(), |(at, _)| at);
        return (format!("{}…", &head[..cut]), true);
    }
    (format!("{head}{}", if ellipsis { "…" } else { "" }), true)
}

pub(crate) fn collapse_command(input: &str, max_lines: usize, line_width: usize) -> (String, bool, usize) {
    let mut visible: Vec<char> = Vec::new();
    let mut lines = 1;
    let mut width = 0;
    let mut overflow = false;
    for character in input.chars() {
        if character == '\n' {
            if lines >= max_lines {
                overflow = true;
                break;
            }
            visible.push(character);
            lines += 1;
            width = 0;
            continue;
        }
        let next = character.width().unwrap_or(0);
        if width + next > line_width {
            if lines >= max_lines {
                overflow = true;
                break;
            }
            lines += 1;
            width = 0;
        }
        visible.push(character);
        width += next;
    }
    if !overflow {
        return (input.to_owned(), false, lines);
    }
    if width >= line_width {
        visible.pop();
    }
    let mut text: String = visible.into_iter().collect();
    text.push('…');
    (text, true, lines)
}

/// `collapseTail`: `(N earlier lines)` and the last lines that fit.
pub(crate) fn collapse_tail(output: &str, max_lines: usize, max_chars: usize) -> String {
    if !overflows(output, max_lines, max_chars) {
        return output.to_owned();
    }
    let count = (newlines(output).count() + 1).saturating_sub(max_lines.saturating_sub(1)).max(1);
    let label = format!("({count} earlier {})", if count == 1 { "line" } else { "lines" });
    if max_lines <= 1 {
        return label;
    }
    let start = newlines(output).nth_back(max_lines - 2).map_or(0, |at| at + 1);
    let available = max_chars as isize - label.chars().count() as isize - 1;
    if available <= 0 {
        return label;
    }
    let preview = &output[start..];
    let cut = preview.char_indices().nth_back(available as usize - 1).map_or(0, |(at, _)| at);
    format!("{label}\n{}", &preview[cut..])
}

#[cfg(test)]
mod tests {
    use super::*;

    // `tput sgr0` resets the character set before the SGR reset; neither sequence produces text.
    #[test]
    fn the_output_drops_a_charset_reset() {
        let mut output = Output::default();
        output.finish((vec!["ok\u{1b}(B\u{1b}[mdone".into()], 1, false));
        assert_eq!(output.text, "okdone");
    }

    // The cap falls between the emoji's surrogate halves.
    #[test]
    fn the_retained_tail_starts_on_a_whole_character() {
        let rest = format!("{}{}", format!("{}\n", "x".repeat(1023)).repeat(1023), "x".repeat(1023));
        let mut output = Output::default();
        output.finish((vec!["😀".into(), rest.clone()], 1, false));
        assert!(output.truncated);
        assert_eq!(output.text, rest);
    }
}
