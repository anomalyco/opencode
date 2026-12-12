//! Transcript rows for running, queued, and completed compactions. A completed one's summary folds under its line, with
//! the state, the defaults and the pinned header of a group ([`grouping`]).

use opencode_api::generated::{SessionMessageCompaction, TokenUsageInfo};
use opencode_store::MessageKey;
use opencode_tui_ui::motion::Spinner;
use opentui::widget::Markdown;

use super::super::find::{FindPartId, FindPartKey};
use super::super::find_view::FindMarkdown;
use super::super::grouping::{self, GroupId, Kind};
use super::list::{Context, Events, RowEvent};
use crate::features::session_links::{self, Links};
use crate::prelude::*;

pub struct Compaction {
    root: View,
    left: View,
    right: View,
    fold: Rc<Fold>,
    markdown: Markdown,
    _links: Rc<Links>,
    find: FindMarkdown,
    rendered: RefCell<Option<Rendered>>,
    stale: Cell<bool>,
}

/// The line that opens and closes a completed compaction's summary. The whole line takes the click.
pub struct Fold {
    theme: Live,
    settings: Rc<grouping::Settings>,
    events: Events,
    line: View,
    label: View,
    body: View,
    /// The compaction and the name its state is kept under, while it has a summary to fold.
    group: RefCell<Option<(GroupId, String)>>,
    open: Cell<bool>,
    hover: Cell<bool>,
    texts: RefCell<Vec<Text>>,
}

impl Fold {
    pub fn group(&self) -> Option<GroupId> {
        self.group.borrow().as_ref().map(|(group, _)| *group)
    }

    /// Opens or closes the summary. With `hold` the line stays where it is on screen.
    pub fn toggle(&self, hold: bool) {
        let Some((group, name)) = self.group.borrow().clone() else { return };
        // The reader's choice wins over Find's until it comes to another match.
        self.settings.found.borrow_mut().take_if(|found| *found == name);
        self.settings.expanded.borrow_mut().insert(name, !self.open.get());
        let (line, body) = (self.line.rect(), self.body.rect());
        let closed =
            if self.open.get() { (body.screen_y - line.screen_y) as f32 + body.height - line.height } else { 0.0 };
        self.events.send(RowEvent::Toggled { held: hold.then_some(group), closed });
    }

    fn paint(&self) {
        if self.group.borrow().is_none() {
            return;
        }
        let text = self.theme.get().text;
        let color = if self.hover.get() { text.base } else { text.muted };
        self.texts.borrow().iter().for_each(|text| {
            text.fg(color);
        });
    }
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
}

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl Compaction {
    pub fn new(cx: &Context<'_>) -> Self {
        let (left, label, right) = rule(cx);
        let markdown = opencode_tui_ui::markdown::view(cx.app, cx.theme, cx.syntax, cx.renderers, cx.conceal, true);
        let links = session_links::attach(cx.tui, &markdown, cx.renderers);
        let body =
            View::new(cx.app).padding_edge(Edge::Top, 1).padding_edge(Edge::Left, 3).visible(false).child(&markdown);
        let line = View::new(cx.app).row().align_items(Align::Center).child(&left).child(&label).child(&right);
        let root = View::new(cx.app).column().shrink(0.0).child(&line).child(&body);
        let fold = Rc::new(Fold {
            theme: cx.tui.live_theme(),
            settings: cx.groups.clone(),
            events: cx.events.clone(),
            line,
            label,
            body,
            group: RefCell::default(),
            open: Cell::new(false),
            hover: Cell::new(false),
            texts: RefCell::default(),
        });
        fold.line.on_click(bind!(fold, |fold, cx, _| {
            if cx.app().selected_text().is_none_or(|text| text.is_empty()) {
                fold.toggle(true);
            }
        }));
        fold.line.on_hover(bind!(fold, |fold, _, hovered| {
            fold.hover.set(hovered);
            fold.paint();
        }));
        // Later than the line's, so both have this layout round's places.
        fold.body.on_resize(bind!(fold, |fold, _, _| fold.events.send(RowEvent::Placed)));
        Self {
            root,
            left,
            right,
            fold,
            markdown,
            _links: links,
            find: FindMarkdown::default(),
            rendered: RefCell::default(),
            stale: Cell::new(false),
        }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn fold(&self) -> &Rc<Fold> {
        &self.fold
    }

    /// The open summary's line and where it is, for the copy pinned to the first line.
    pub fn open(&self) -> Option<grouping::Open> {
        let fold = &self.fold;
        let group = fold.group().filter(|_| fold.open.get())?;
        let rendered = self.rendered.borrow();
        let rendered = rendered.as_ref()?;
        let usage = rendered.usage.as_ref().map(|usage| format!(" · {usage}")).unwrap_or_default();
        let header = grouping::Header {
            icon: "−",
            label: format!("{}{usage}", rendered.title),
            spinner: false,
            color: grouping::HeaderColor::Muted,
        };
        let body = fold.body.rect();
        Some(grouping::Open {
            group,
            header,
            top: fold.line.rect().screen_y,
            x: fold.label.rect().screen_x + 1.0,
            end: body.screen_y + f64::from(body.height),
            ruled: true,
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
        // A failure always shows its error.
        let group = (status == Status::Completed && !content.is_empty()).then(|| GroupId::compaction(key));
        let fold = &self.fold;
        if fold.group() != group {
            *fold.group.borrow_mut() = group.map(|group| (group, group.name(&cx.lookup)));
            fold.line.mouse_pointer(if group.is_some() { MousePointer::POINTER } else { MousePointer::DEFAULT });
        }
        let open = fold.group.borrow().as_ref().map(|(_, name)| fold.settings.expanded(name, Kind::Compaction));
        let folded = open == Some(false);
        fold.open.set(open == Some(true));
        let rendered = Rendered {
            status,
            title: if native { "Provider compaction" } else { "Compaction" },
            usage: (status != Status::Running).then(|| tokens.and_then(usage)).flatten(),
            content: content.to_owned(),
            open,
            matches: cx.find.filter(|_| folded).map_or(0, |find| find.matches(&FindPartKey::message(message_id))),
        };
        self.markdown.conceal(cx.conceal);
        // Streams only while it runs, so a finished summary's last line is final (#63989).
        self.markdown.streaming(status == Status::Running);
        // A folded summary is not built until it opens or Find looks through it. Find feeds an empty view itself.
        let empty = self.markdown.with_markdown(str::is_empty);
        if !content.is_empty() && !(folded && empty && cx.find.is_none()) {
            let changed = self.rendered.borrow().as_ref().is_none_or(|rendered| rendered.content != content);
            if (empty || changed) && !(empty && cx.find.is_some()) {
                self.find.feed(&self.markdown, content, cx.find.is_some());
            }
            self.find.sync(cx, &self.markdown, &self._links, message_id, FindPartId::Message, content);
        }
        if !self.stale.replace(false) && self.rendered.borrow().as_ref() == Some(&rendered) {
            return;
        }
        let theme = cx.theme;
        let color = if status == Status::Failed { theme.text.feedback.error.base } else { theme.text.muted };
        self.left.border_color(color);
        self.right.border_color(color);
        fold.label.clear();
        let mut texts: Vec<Text> = Vec::new();
        match (status, open) {
            (Status::Running, _) => {
                fold.label.add(&Spinner::new(cx.app).color(color));
            }
            (Status::Failed, _) => texts.push(Text::new(cx.app, "✗")),
            (_, Some(open)) => texts.push(Text::new(cx.app, if open { "−" } else { "+" })),
            _ => {}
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
        for text in &texts {
            fold.label.add(&text.fg(color));
        }
        *fold.texts.borrow_mut() = texts;
        fold.paint();
        fold.body.visible(!content.is_empty() && !folded);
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
    let input = tokens.input + tokens.cache.read + tokens.cache.write;
    let output = tokens.output + tokens.reasoning;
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
