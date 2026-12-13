//! Transcript rows for running, queued, and completed compactions.

use opencode_api::generated::{SessionMessageCompaction, TokenUsageInfo};
use opencode_tui_ui::motion::Spinner;
use opentui::widget::Markdown;

use super::super::find::FindPartId;
use super::super::find_view::FindMarkdown;
use super::list::Context;
use crate::features::session_links::{self, Links};
use crate::prelude::*;

pub struct Compaction {
    root: View,
    left: View,
    label: View,
    right: View,
    body: View,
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
        Self {
            root,
            left,
            label,
            right,
            body,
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

    pub fn restyle(&self, cx: &Context<'_>) {
        let colors = opencode_tui_ui::markdown::view_colors(cx.theme, cx.syntax);
        opencode_tui_ui::markdown::restyle(&self.markdown, cx.theme, colors, cx.syntax);
        self.stale.set(true);
    }

    pub fn update(&self, cx: &Context<'_>, message_id: &str, message: &SessionMessageCompaction) {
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
        let rendered = Rendered {
            status,
            title: if native { "Provider compaction" } else { "Compaction" },
            usage: (status != Status::Running).then(|| tokens.and_then(usage)).flatten(),
            content: text.trim().to_owned(),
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
        match status {
            Status::Running => {
                self.label.add(&Spinner::new(cx.app).color(color));
            }
            Status::Failed => {
                self.label.add(&Text::new(cx.app, "✗").fg(color));
            }
            _ => {}
        }
        self.label.add(&Text::new(cx.app, rendered.title).fg(color));
        if status == Status::Cancelled {
            self.label.add(&Text::new(cx.app, "· cancelled").fg(color));
        }
        if let Some(usage) = &rendered.usage {
            self.label.add(&Text::new(cx.app, format!("· {usage}")).fg(color));
        }
        // Streams only while it runs, so a finished summary's last line is final (#63989).
        self.markdown.streaming(status == Status::Running);
        let previous = self.rendered.borrow().as_ref().map(|r| r.content.clone());
        let defer_feed =
            cx.find.is_some() && !rendered.content.is_empty() && self.markdown.with_markdown(str::is_empty);
        if !defer_feed && previous.as_deref() != Some(rendered.content.as_str()) {
            self.find.feed(&self.markdown, rendered.content.as_str(), cx.find.is_some());
        }
        self.body.visible(!rendered.content.is_empty());
        if !rendered.content.is_empty() {
            self.find.sync(cx, &self.markdown, &self._links, message_id, FindPartId::Message, &rendered.content);
        }
        *self.rendered.borrow_mut() = Some(rendered);
    }

    pub fn update_find(&self, cx: &Context<'_>, message_id: &str) {
        let content = self.rendered.borrow().as_ref().map(|r| r.content.clone()).unwrap_or_default();
        if !content.is_empty() {
            self.find.sync(cx, &self.markdown, &self._links, message_id, FindPartId::Message, &content);
        }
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
