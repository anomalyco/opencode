//! Code-mode execution details and nested tool calls.

use std::sync::Arc;

use opencode_api::generated::{SessionMessageAssistantTool, SessionMessageAssistantToolState, ToolContent};
use opencode_tui_ui::dialog::{DIALOG_INSET, DialogCx, FooterAction, FooterProps, footer};
use opencode_tui_ui::tool_info::{ToolInput, tool_metadata};
use opentui::syntax::SyntaxTheme;

use opencode_tui_ui::locale::duration;
use opentui::input::strip_ansi_sequences;

use crate::prelude::*;

pub struct Live {
    part: RefCell<Option<SessionMessageAssistantTool>>,
    /// A body and output given whole, such as an automation's, shown in place of the tool call's.
    given: RefCell<Option<Shown>>,
    /// Overrides the header status when a backgrounded `execute` call is still running.
    status: Option<&'static str>,
    /// What escape and the close label run in place of closing, to go back to the dialog this one opened from.
    back: Option<Rc<dyn Fn()>>,
    copied: Cell<Option<Copied>>,
    draw: RefCell<Option<Rc<dyn Fn()>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Copied {
    Code,
    Output,
}

impl Live {
    pub fn set(&self, part: SessionMessageAssistantTool) {
        if self.given.borrow().is_none() && self.part.borrow().as_ref() == Some(&part) {
            return;
        }
        *self.given.borrow_mut() = None;
        *self.part.borrow_mut() = Some(part);
        self.redraw();
    }

    pub fn set_note(&self, body: &str) {
        *self.part.borrow_mut() = None;
        *self.given.borrow_mut() = Some(script_note(body));
        self.redraw();
    }

    fn shown(&self) -> Shown {
        let mut shown = match (self.given.borrow().as_ref(), self.part.borrow().as_ref()) {
            (Some(given), _) => given.clone(),
            (None, Some(part)) => Shown::new(part),
            (None, None) => unreachable!("a dialog holds a tool call or a given body"),
        };
        if let Some(status) = self.status {
            shown.status = status.to_owned();
            shown.completed = false;
            shown.failed = false;
        }
        shown
    }

    fn redraw(&self) {
        let draw = self.draw.borrow().clone();
        if let Some(draw) = draw {
            draw();
        }
    }
}

/// Opens the dialog for `part` in place of any open dialog. The handle lives while the dialog is open.
pub fn show(tui: &Tui, part: SessionMessageAssistantTool) -> Weak<Live> {
    open(
        tui,
        Live {
            part: RefCell::new(Some(part)),
            given: RefCell::new(None),
            status: None,
            back: None,
            copied: Cell::new(None),
            draw: RefCell::default(),
        },
    )
}

fn script_note(body: &str) -> Shown {
    Shown::given(Given {
        title: "execute".to_owned(),
        status: "Running".to_owned(),
        label: "Code",
        filetype: None,
        body: body.to_owned(),
        output: None,
        failed: false,
    })
}

/// Opens the dialog for a running background script, showing a loading placeholder when `part` is not yet loaded.
/// Escape and the close label run `back`.
pub fn show_script(tui: &Tui, part: Option<SessionMessageAssistantTool>, back: Rc<dyn Fn()>) -> Weak<Live> {
    let given = part.is_none().then(|| script_note("Loading script…"));
    open(
        tui,
        Live {
            part: RefCell::new(part),
            given: RefCell::new(given),
            status: Some("Running"),
            back: Some(back),
            copied: Cell::new(None),
            draw: RefCell::default(),
        },
    )
}

/// A body and its output given whole, for [`show_given`].
#[derive(Clone)]
pub struct Given {
    pub title: String,
    pub status: String,
    /// The body's heading, such as `Code` or `Prompt`.
    pub label: &'static str,
    /// The body's language; prose, such as a prompt, has none and wraps by word.
    pub filetype: Option<&'static str>,
    pub body: String,
    pub output: Option<String>,
    pub failed: bool,
}

/// Opens the dialog for `given`, such as an automation's script and last output. Escape runs `back`.
pub fn show_given(tui: &Tui, given: Given, back: Rc<dyn Fn()>) {
    let live = Live {
        part: RefCell::new(None),
        given: RefCell::new(Some(Shown::given(given))),
        status: None,
        back: Some(back),
        copied: Cell::new(None),
        draw: RefCell::default(),
    };
    open(tui, live);
}

fn open(tui: &Tui, live: Live) -> Weak<Live> {
    let live = Rc::new(live);
    let handle = Rc::downgrade(&live);
    let weak = tui.weak();
    let keep = live.clone();
    tui.dialogs.replace(
        move |cx| view(cx, weak.clone(), &live, cx.theme.page()),
        Some(Box::new(move || drop(keep))),
        DialogOptions::new(DialogSize::XLarge).key("execute"),
    );
    tui.dialogs.set_centered(true);
    handle
}

fn view(cx: &Rc<DialogCx>, tui: Weak<Tui>, live: &Rc<Live>, page: Theme) -> View {
    let app = &cx.app;
    let syntax = opencode_tui_ui::code::syntax_theme(&page);
    let max_height = (u32::from(app.size().1) * 7 / 10).saturating_sub(6).max(3);

    let copy: Rc<dyn Fn(Copied)> = {
        let (tui, live) = (tui.clone(), Rc::downgrade(live));
        Rc::new(move |kind| {
            let (Some(tui), Some(live)) = (tui.upgrade(), live.upgrade()) else { return };
            let shown = live.shown();
            let Some(text) = (match kind {
                Copied::Code => shown.code,
                Copied::Output => shown.text,
            }) else {
                return;
            };
            if !crate::features::selection::put(&tui.app, &text) {
                tui.toasts.error("Failed to copy to clipboard");
                return;
            }
            live.copied.set(Some(kind));
            // A footer action runs inside the footer it replaces, so the redraw waits.
            let live = Rc::downgrade(&live);
            tui.app.defer(bind!(live, |live, _| live.redraw()));
        })
    };

    let (label, title) = {
        let shown = live.shown();
        (shown.label, shown.title)
    };
    let title =
        Text::new(app, title).fg(cx.theme.text.base).bold().grow(1.0).min_width(0).wrap(WrapMode::None).truncate(true);
    let status = Text::new(app, "").shrink(0.0);
    let head = header(
        cx,
        HeaderProps {
            title_view: Some(View::new(app).row().gap(2).grow(1.0).min_width(0).child(&title).child(&status).as_any()),
            gap: Some(2),
            on_close: live.back.clone(),
            ..HeaderProps::default()
        },
    );
    let scroll = cx.scroll_box().scrollbars(false);
    let body = View::new(app)
        .bg(page.background.raised.high)
        .margin_edge(Edge::Left, -(DIALOG_INSET as i32))
        .margin_edge(Edge::Right, -(DIALOG_INSET as i32))
        .child(&scroll);
    let foot = View::new(app);

    let draw: Rc<dyn Fn()> = {
        let (cx, live) = (Rc::downgrade(cx), Rc::downgrade(live));
        let (status, scroll, foot, copy) = (status.clone(), scroll.clone(), foot.clone(), copy.clone());
        Rc::new(move || {
            let (Some(cx), Some(live)) = (cx.upgrade(), live.upgrade()) else { return };
            let shown = live.shown();
            status.set_text(shown.status.clone());
            status.fg(if shown.failed { cx.theme.text.feedback.error.base } else { cx.theme.text.muted });
            let width = cx
                .dialogs
                .size()
                .width()
                .min(u32::from(cx.width()).saturating_sub(2))
                .saturating_sub(2 * DIALOG_INSET)
                .max(20) as usize;
            scroll.height(shown.height(width).min(max_height as usize) as u32);
            scroll.content_view().clear();
            scroll.content_view().add(&content(&cx.app, &page, &syntax, &shown, width));
            foot.clear();
            foot.add(&footer(
                &cx,
                FooterProps {
                    primary: [
                        (Copied::Code, format!("copy {}", label.to_lowercase()), "c"),
                        (Copied::Output, "copy output".to_owned(), "o"),
                    ]
                    .into_iter()
                    .map(|(kind, title, key)| {
                        let mut action = if live.copied.get() == Some(kind) {
                            let mut action = FooterAction::new("✓ copied");
                            action.color = Some(cx.theme.text.feedback.success.base);
                            action
                        } else {
                            FooterAction::new(title).key(key)
                        };
                        let copy = copy.clone();
                        action.on_trigger = Some(Rc::new(move || copy(kind)));
                        action
                    })
                    .collect(),
                    ..FooterProps::default()
                },
            ));
        })
    };
    *live.draw.borrow_mut() = Some(draw.clone());
    draw();
    cx.keep_scroll(&scroll);

    let scroll_by = |rows: f64| {
        let scroll = scroll.clone();
        move |_: Option<&str>, _: Option<&KeyEvent>| {
            scroll.scroll_by(0.0, rows);
        }
    };
    let copy_command = |kind: Copied| {
        let copy = copy.clone();
        move |_: Option<&str>, _: Option<&KeyEvent>| copy(kind)
    };
    let (top, bottom) = (scroll.clone(), scroll.clone());
    let page_rows = f64::from(max_height);
    cx.layer(KeymapLayer::new(vec![
        TuiCommand::inline("up", scroll_by(-1.0)).title("Scroll up").group("Execute"),
        TuiCommand::inline("down", scroll_by(1.0)).title("Scroll down").group("Execute"),
        TuiCommand::inline("pageup", scroll_by(-page_rows)).title("Previous page").group("Execute"),
        TuiCommand::inline("pagedown", scroll_by(page_rows)).title("Next page").group("Execute"),
        TuiCommand::inline("home", move |_, _| {
            top.scroll_to(0.0, 0.0);
        })
        .title("Scroll to code")
        .group("Execute"),
        TuiCommand::inline("end", move |_, _| {
            bottom.scroll_to(0.0, f64::MAX);
        })
        .title("Scroll to output")
        .group("Execute"),
        TuiCommand::inline("c", copy_command(Copied::Code))
            .title(format!("Copy {}", label.to_lowercase()))
            .group("Execute"),
        TuiCommand::inline("o", copy_command(Copied::Output)).title("Copy output").group("Execute"),
    ]));
    if let Some(back) = live.back.clone() {
        cx.layer(KeymapLayer::new(vec![
            TuiCommand::inline("escape", move |_, _| back()).title("Back").group("Dialog"),
        ]));
    }

    opencode_tui_ui::dialog::layout_view(cx, &head, &body, Some(&foot), DIALOG_INSET, 0)
}

#[derive(Clone)]
struct Shown {
    title: String,
    /// The body's heading and language.
    label: &'static str,
    filetype: Option<&'static str>,
    code: Option<String>,
    text: Option<String>,
    /// The output split into its JSON result and the warnings and logs after it.
    highlighted: Option<(String, Option<String>)>,
    failed: bool,
    completed: bool,
    status: String,
}

impl Shown {
    fn given(given: Given) -> Self {
        let text = given.output.filter(|text| !text.trim().is_empty());
        Self {
            highlighted: text.as_deref().and_then(highlighted),
            code: Some(given.body).filter(|body| !body.is_empty()),
            text,
            failed: given.failed,
            completed: true,
            status: given.status,
            title: given.title,
            label: given.label,
            filetype: given.filetype,
        }
    }

    fn new(part: &SessionMessageAssistantTool) -> Self {
        let state = &part.state;
        let code = ToolInput::of(state).get("code").non_empty().map(str::to_owned);
        let text = match state {
            SessionMessageAssistantToolState::Error(state) => {
                Some(strip_ansi_sequences(&state.error.message)).filter(|text| !text.is_empty())
            }
            SessionMessageAssistantToolState::Completed(state) => Some(strip_ansi_sequences(
                state
                    .content
                    .iter()
                    .filter_map(|item| match item {
                        ToolContent::Text(text) => Some(text.text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
                    .trim(),
            ))
            .filter(|text| !text.is_empty()),
            _ => None,
        };
        let failed = match state {
            SessionMessageAssistantToolState::Error(_) => true,
            SessionMessageAssistantToolState::Streaming(_) => false,
            state => tool_metadata(state).get("error") == Some(&Value::Bool(true)),
        };
        let took = part
            .time
            .completed
            .filter(|completed| *completed != 0.0)
            .map(|completed| format!(" · {}", duration(completed - part.time.ran.unwrap_or(part.time.created))))
            .unwrap_or_default();
        let status = match state {
            SessionMessageAssistantToolState::Streaming(_) => "Receiving code…".to_owned(),
            SessionMessageAssistantToolState::Running(_) => "Running".to_owned(),
            _ if failed => format!("Failed{took}"),
            _ => format!("Completed{took}"),
        };
        Self {
            title: "execute".to_owned(),
            label: "Code",
            filetype: Some("typescript"),
            highlighted: text.as_deref().and_then(highlighted),
            code,
            text,
            failed,
            completed: matches!(state, SessionMessageAssistantToolState::Completed(_)),
            status,
        }
    }

    fn digits(&self) -> usize {
        let lines = |text: Option<&str>| text.map_or(0, |text| text.split('\n').count());
        lines(self.code.as_deref())
            .max(lines(self.highlighted.as_ref().map(|(json, _)| json.as_str())))
            .max(1)
            .to_string()
            .len()
    }

    /// The scroll box's height before the dialog's cap: code and JSON wrap by character, so it is known.
    fn height(&self, width: usize) -> usize {
        let code_width = width.saturating_sub(self.digits() + 1).max(1);
        let output = match &self.highlighted {
            Some((json, rest)) => wrapped_rows(Some(json), code_width) + wrapped_rows(rest.as_deref(), code_width),
            None => wrapped_rows(self.text.as_deref(), width).max(1),
        };
        wrapped_rows(self.code.as_deref(), code_width).max(1) + output + 5
    }
}

fn content(app: &App, theme: &Theme, syntax: &Arc<SyntaxTheme>, shown: &Shown, width: usize) -> View {
    let digits = shown.digits();
    let code_width = width.saturating_sub(digits + 1).max(1);
    let heading = |label: &str| Text::new(app, label).fg(theme.text.muted).bold();
    let code = View::new(app).column().child(&heading(shown.label));
    match (&shown.code, shown.filetype) {
        (Some(value), Some(filetype)) => code.add(&guttered(app, theme, syntax, value, filetype, digits, code_width)),
        (Some(value), None) => code.add(&Text::new(app, value.clone()).fg(theme.text.base).wrap(WrapMode::Word)),
        (None, _) => code.add(&Text::new(app, "Waiting for code…").fg(theme.text.muted)),
    };
    let output = View::new(app).column().child(&heading("Output"));
    let text_fg = if shown.failed { theme.text.feedback.error.base } else { theme.text.base };
    match &shown.highlighted {
        Some((json, rest)) => {
            output.add(&guttered(app, theme, syntax, json, "json", digits, code_width));
            if let Some(rest) = rest {
                output.add(
                    &View::new(app)
                        .padding_edge(Edge::Left, (digits + 1) as u32)
                        .child(&Text::new(app, rest.clone()).fg(text_fg).wrap(WrapMode::Word)),
                );
            }
        }
        None => {
            let (text, fg) = match &shown.text {
                Some(text) => (text.clone(), text_fg),
                None if shown.completed => ("No output".to_owned(), theme.text.muted),
                None => ("Waiting for output…".to_owned(), theme.text.muted),
            };
            output.add(&Text::new(app, text).fg(fg).wrap(WrapMode::Word));
        }
    }
    View::new(app).column().gap(1).padding_x(DIALOG_INSET).padding_y(1).child(&code).child(&output)
}

/// `GutteredCode`: highlighted code, wrapped by character, after one left-aligned gutter of line numbers
/// that leaves continuation rows unnumbered.
pub(crate) fn guttered(
    app: &App,
    theme: &Theme,
    syntax: &Arc<SyntaxTheme>,
    content: &str,
    filetype: &str,
    digits: usize,
    width: usize,
) -> View {
    let gutter = content
        .split('\n')
        .enumerate()
        .flat_map(|(index, line)| {
            let rows = line.chars().count().div_ceil(width).max(1);
            std::iter::once(format!("{:<digits$}", index + 1)).chain(std::iter::repeat_n(" ".repeat(digits), rows - 1))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let code = opencode_tui_ui::code::view(app, theme, syntax, Some(filetype), content)
        .wrap(WrapMode::Char)
        .grow(1.0)
        .shrink(1.0)
        .min_width(0);
    View::new(app)
        .row()
        .gap(1)
        .width(Length::Percent(100.0))
        .child(&Text::new(app, gutter).fg(theme.text.muted).shrink(0.0).width(digits as u32))
        .child(&code)
}

/// `highlightedOutput` (`formatExecuteOutput`): a JSON result, indented because code mode returns it compact,
/// optionally followed by `Warnings:` and `Logs:` sections.
fn highlighted(text: &str) -> Option<(String, Option<String>)> {
    if !text.starts_with('{') && !text.starts_with('[') {
        return None;
    }
    let end =
        ["\n\nWarnings:\n", "\n\nLogs:\n"].iter().filter_map(|marker| text.find(marker)).min().unwrap_or(text.len());
    let json = serde_json::from_str::<Value>(&text[..end]).ok()?;
    let rest = text[end..].trim();
    Some((opencode_local::jsonc::stringify_pretty(&json), (!rest.is_empty()).then(|| rest.to_owned())))
}

fn wrapped_rows(text: Option<&str>, width: usize) -> usize {
    let Some(text) = text.filter(|text| !text.is_empty()) else { return 0 };
    text.split('\n').map(|line| line.chars().count().div_ceil(width.max(1)).max(1)).sum()
}
