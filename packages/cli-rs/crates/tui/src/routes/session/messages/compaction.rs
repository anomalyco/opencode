//! Transcript rows for running, queued, and completed compactions. A completed one's summary folds under its line like a
//! group's body ([`grouping`]).

use opencode_api::generated::{SessionMessageCompaction, TokenUsageInfo};
use opencode_store::MessageKey;
use opencode_tui_ui::motion::Spinner;
use opentui::widget::Markdown;

use super::super::find::{FindPartId, FindPartKey};
use super::super::find_view::FindMarkdown;
use super::super::grouping::{self, Header, HeaderColor};
use super::list::{Context, Events, RowEvent, RowKey};
use crate::features::session_links::{self, Links};
use crate::prelude::*;

pub struct Compaction {
    root: View,
    line: View,
    left: View,
    label: View,
    right: View,
    body: View,
    theme: Live,
    settings: Rc<grouping::Settings>,
    events: Events,
    /// The message, while it has a summary to fold.
    fold: RefCell<Option<(MessageKey, String)>>,
    hover: Cell<bool>,
    /// The label's texts, so a hover only recolors them.
    texts: RefCell<Vec<Text>>,
    markdown: Markdown,
    _links: Rc<Links>,
    find: FindMarkdown,
    rendered: RefCell<Option<Rendered>>,
    stale: Cell<bool>,
}

#[derive(Clone, PartialEq)]
struct Rendered {
    status: Status,
    title: &'static str,
    usage: Option<String>,
    content: String,
    /// Whether the summary shows, if there is one to fold.
    open: Option<bool>,
    /// Find's matches in a folded summary.
    matches: usize,
    /// In Quiet, where the live line alone spins.
    still: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl Compaction {
    pub fn new(cx: &Context<'_>) -> Rc<Self> {
        let (left, label, right) = rule(cx);
        let markdown = opencode_tui_ui::markdown::view(cx.app, cx.theme, cx.syntax, cx.renderers, cx.conceal, true);
        let links = session_links::attach(cx.tui, &markdown, cx.renderers);
        let body =
            View::new(cx.app).padding_edge(Edge::Top, 1).padding_edge(Edge::Left, 3).visible(false).child(&markdown);
        let line = View::new(cx.app).row().align_items(Align::Center).child(&left).child(&label).child(&right);
        let root = View::new(cx.app).column().shrink(0.0).child(&line).child(&body);
        let view = Rc::new(Self {
            root,
            line,
            left,
            label,
            right,
            body,
            theme: cx.tui.live_theme(),
            settings: cx.groups.clone(),
            events: cx.events.clone(),
            fold: RefCell::default(),
            hover: Cell::new(false),
            texts: RefCell::default(),
            markdown,
            _links: links,
            find: FindMarkdown::default(),
            rendered: RefCell::default(),
            stale: Cell::new(false),
        });
        view.line.on_click(bind!(view, |view, cx, _| {
            if cx.app().selected_text().is_none_or(|text| text.is_empty()) {
                view.toggle();
            }
        }));
        view.line.on_hover(bind!(view, |view, _, hovered| {
            view.hover.set(hovered);
            if view.foldable() {
                let text = view.theme.get().text;
                view.texts.borrow().iter().for_each(|label| {
                    label.fg(if hovered { text.base } else { text.muted });
                });
            }
        }));
        // Later than the line's, so both have this layout round's places.
        view.body.on_resize(bind!(view, |view, _, _| view.events.send(RowEvent::Placed)));
        view
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn foldable(&self) -> bool {
        self.fold.borrow().is_some()
    }

    pub fn folded(&self) -> bool {
        self.rendered.borrow().as_ref().is_some_and(|rendered| rendered.open == Some(false))
    }

    /// Whether the folded line shows another count than Find's.
    pub fn miscounts(&self, cx: &Context<'_>) -> bool {
        let (fold, rendered) = (self.fold.borrow(), self.rendered.borrow());
        let (Some((_, id)), Some(rendered), Some(find)) = (&*fold, &*rendered, cx.find) else { return false };
        self.folded() && rendered.matches != find.matches(&FindPartKey::message(id))
    }

    /// Opens or closes the summary, and keeps its line where it is on screen.
    pub fn toggle(&self) {
        let Some((key, id)) = self.fold.borrow().clone() else { return };
        let open = self.settings.compaction_expanded(&id);
        let closed = if open { self.body.rect().height } else { 0.0 };
        self.settings.set_expanded(id, !open);
        self.events.send(RowEvent::Toggled { held: Some(RowKey::Message(key)), closed });
    }

    /// The open summary's line and where it is, as [`grouping::GroupView::open`].
    pub fn open(&self) -> Option<grouping::Open> {
        let (key, name) = self.fold.borrow().clone()?;
        let rendered = self.rendered.borrow();
        let rendered = rendered.as_ref().filter(|rendered| rendered.open == Some(true))?;
        let usage = rendered.usage.as_ref().map(|usage| format!(" · {usage}")).unwrap_or_default();
        let label = format!("{}{usage}", rendered.title);
        let body = self.body.rect();
        Some(grouping::Open {
            row: RowKey::Message(key),
            name,
            header: Header { icon: "−", label, spinner: false, color: HeaderColor::Muted },
            top: self.line.rect().screen_y,
            x: self.label.rect().screen_x + 1.0,
            end: body.screen_y + f64::from(body.height),
            closed: body.height,
        })
    }

    pub fn restyle(&self, cx: &Context<'_>) {
        let colors = opencode_tui_ui::markdown::view_colors(cx.theme, cx.syntax);
        opencode_tui_ui::markdown::restyle(&self.markdown, cx.theme, colors, cx.syntax);
        self.stale.set(true);
    }

    pub fn update(&self, cx: &Context<'_>, key: MessageKey, message_id: &str, message: &SessionMessageCompaction) {
        let (status, text, tokens, native) = match message {
            SessionMessageCompaction::Running(_) => (Status::Running, "", None, false),
            SessionMessageCompaction::Completed(done) => (
                Status::Completed,
                done.summary.as_str(),
                done.tokens.as_ref(),
                done.native.as_ref().is_some_and(|native| native.get("messages").is_some_and(truthy)),
            ),
            SessionMessageCompaction::Failed(failed) if failed.error.r#type == "aborted" => {
                (Status::Cancelled, "", failed.tokens.as_ref(), false)
            }
            SessionMessageCompaction::Failed(failed) => {
                (Status::Failed, failed.error.message.as_str(), failed.tokens.as_ref(), false)
            }
            SessionMessageCompaction::Unknown(_) => return,
        };
        let content = text.trim();
        // A running one shows no summary, and a failure shows its error.
        let foldable = status == Status::Completed && !content.is_empty();
        *self.fold.borrow_mut() = foldable.then(|| (key, message_id.to_owned()));
        self.line.mouse_pointer(if foldable { MousePointer::POINTER } else { MousePointer::DEFAULT });
        let open = foldable.then(|| cx.groups.compaction_expanded(message_id));
        let folded = open == Some(false);
        let rendered = Rendered {
            status,
            title: if native { "Provider compaction" } else { "Compaction" },
            usage: (status != Status::Running).then(|| tokens.and_then(usage)).flatten(),
            content: content.to_owned(),
            open,
            matches: cx.find.filter(|_| folded).map_or(0, |find| find.matches(&FindPartKey::message(message_id))),
            still: cx.groups.quiet(),
        };
        self.markdown.conceal(cx.conceal);
        if !self.stale.replace(false) && self.rendered.borrow().as_ref() == Some(&rendered) {
            if !rendered.content.is_empty() {
                self.find.sync(cx, &self.markdown, &self._links, message_id, FindPartId::Message, &rendered.content);
            }
            return;
        }
        let theme = cx.theme;
        let color = if status == Status::Failed { theme.text.feedback.error.base } else { theme.text.muted };
        self.left.border_color(color);
        self.right.border_color(color);
        self.label.clear();
        let color = if foldable && self.hover.get() { theme.text.base } else { color };
        let mut texts = Vec::new();
        match status {
            // In Quiet the live line says it compacts, and alone spins.
            Status::Running if !rendered.still => {
                self.label.add(&Spinner::new(cx.app).color(color));
            }
            Status::Failed => texts.push(Text::new(cx.app, "✗")),
            _ => {}
        }
        if let Some(open) = open {
            texts.push(Text::new(cx.app, if open { "−" } else { "+" }));
        }
        texts.push(Text::new(cx.app, rendered.title));
        if status == Status::Cancelled {
            texts.push(Text::new(cx.app, "· cancelled"));
        }
        if let Some(usage) = &rendered.usage {
            texts.push(Text::new(cx.app, format!("· {usage}")));
        }
        if rendered.matches > 0 {
            let matches = format!("{} {}", rendered.matches, if rendered.matches == 1 { "match" } else { "matches" });
            let mark = Style::new().bg(theme.find.background.r#match);
            texts.push(Text::new(cx.app, vec![Span::raw("· "), Span::styled(matches, mark)]));
        }
        texts.iter().for_each(|text| {
            self.label.add(&text.fg(color));
        });
        *self.texts.borrow_mut() = texts;
        // Streams only while it runs, so a finished summary's last line is final (#63989).
        self.markdown.streaming(status == Status::Running);
        let previous = self.rendered.borrow().as_ref().map(|r| r.content.clone());
        let defer_feed =
            cx.find.is_some() && !rendered.content.is_empty() && self.markdown.with_markdown(str::is_empty);
        if !defer_feed && previous.as_deref() != Some(rendered.content.as_str()) {
            self.find.feed(&self.markdown, rendered.content.as_str(), cx.find.is_some());
        }
        self.body.visible(!rendered.content.is_empty() && !folded);
        if !rendered.content.is_empty() {
            self.find.sync(cx, &self.markdown, &self._links, message_id, FindPartId::Message, &rendered.content);
        }
        *self.rendered.borrow_mut() = Some(rendered);
    }
}

/// A compaction waiting in the inbox: `◇ Compaction queued` on a rule in the border color.
pub struct Queued {
    root: View,
    rules: [View; 2],
    texts: [Text; 2],
}

impl Queued {
    pub fn new(cx: &Context<'_>) -> Self {
        let (left, label, right) = rule(cx);
        let texts = [Text::new(cx.app, "◇"), Text::new(cx.app, "Compaction queued")];
        texts.iter().for_each(|text| {
            label.add(text);
        });
        let root =
            View::new(cx.app).row().shrink(0.0).align_items(Align::Center).child(&left).child(&label).child(&right);
        let queued = Self { root, rules: [left, right], texts };
        queued.restyle(cx);
        queued
    }

    pub fn restyle(&self, cx: &Context<'_>) {
        self.rules.iter().for_each(|rule| {
            rule.border_color(cx.theme.border.base);
        });
        self.texts.iter().for_each(|text| {
            text.fg(cx.theme.text.muted);
        });
    }

    pub fn root(&self) -> &View {
        &self.root
    }
}

/// Running compactions follow the other rows because they wait for the turn. Each message comes with its position.
pub fn running_last(messages: &[SessionMessageInfo]) -> impl Iterator<Item = (usize, &SessionMessageInfo)> {
    let running = |(_, message): &(usize, &SessionMessageInfo)| {
        matches!(message, SessionMessageInfo::Compaction(SessionMessageCompaction::Running(_)))
    };
    messages.iter().enumerate().filter(move |item| !running(item)).chain(messages.iter().enumerate().filter(running))
}

fn rule(cx: &Context<'_>) -> (View, View, View) {
    let line = || View::new(cx.app).border(BorderStyle::Single).border_sides(Sides::TOP).grow(1.0);
    let label = View::new(cx.app).row().gap(1).padding_edge(Edge::Left, 1).padding_edge(Edge::Right, 1);
    (line(), label, line())
}

fn usage(tokens: &TokenUsageInfo) -> Option<String> {
    let input = (tokens.input + tokens.cache.read + tokens.cache.write) as f64;
    let output = (tokens.output + tokens.reasoning) as f64;
    (input + output > 0.0).then(|| format!("{} in · {} out", number(input), number(output)))
}

pub fn number(value: f64) -> String {
    if value >= 999_950.0 {
        return format!("{}M", fixed1(value / 1_000_000.0));
    }
    if value >= 1000.0 {
        return format!("{}K", fixed1(value / 1000.0));
    }
    if value.fract() == 0.0 {
        return format!("{}", value as i64);
    }
    format!("{value}")
}

fn fixed1(value: f64) -> String {
    format!("{:.1}", (value * 10.0).round() / 10.0)
}

fn truthy(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(value) => *value,
        serde_json::Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        serde_json::Value::String(text) => !text.is_empty(),
        _ => true,
    }
}
