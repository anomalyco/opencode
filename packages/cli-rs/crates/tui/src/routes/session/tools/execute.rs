//! Expandable nested calls and code-mode execution results.

use opencode_api::generated::{SessionID, SessionMessageAssistantContentItem, SessionMessageInfo};
use opencode_tui_ui::tool_info::{
    ExecuteCall, ExecuteStatus, ToolKind, execute_calls, fit_execute_call_summary, model_tool_summary,
};

use super::dispatch::{BlockTool, ICON_WIDTH, Inline, InlineTool, Props, Status, content_width};
use super::patch;
use crate::dialogs::execute::{self, Live};
use crate::prelude::*;
use crate::routes::session::messages::list::{Context, Switch};
use crate::routes::session::messages::shell::collapse_tool_output;
use opentui::input::strip_ansi_sequences;

pub struct Execute(Rc<Inner>);

struct Inner {
    app: App,
    theme: opencode_tui_ui::theme::Live,
    root: View,
    inline: InlineTool,
    calls: View,
    rows: RefCell<Vec<Call>>,
    output: View,
    shown_output: RefCell<Option<String>>,
    /// The files the script changed, one block per change, in order.
    files: View,
    file_blocks: RefCell<Vec<BlockTool>>,
    shown_files: RefCell<Option<ShownFiles>>,
    paints: Paints,
    /// The call's session, message and ID, which the dialog opens with as the store has it.
    call: RefCell<Option<(SessionID, String, String)>>,
    /// The open dialog, which follows the call while it runs.
    dialog: RefCell<Weak<Live>>,
}

impl Execute {
    pub fn new(cx: &Context<'_>) -> Self {
        let inline = InlineTool::new(cx);
        let calls = View::new(cx.app).column();
        let output = View::new(cx.app).column().padding_edge(Edge::Left, 3).visible(false);
        let files = View::new(cx.app).column().gap(1).margin_edge(Edge::Top, 1).visible(false);
        let root =
            View::new(cx.app).column().shrink(0.0).child(inline.root()).child(&calls).child(&output).child(&files);
        let inner = Rc::new(Inner {
            app: cx.app.clone(),
            theme: cx.tui.live_theme(),
            root,
            inline,
            calls,
            rows: RefCell::default(),
            output,
            shown_output: RefCell::default(),
            files,
            file_blocks: RefCell::default(),
            shown_files: RefCell::default(),
            paints: Paints::default(),
            call: RefCell::default(),
            dialog: RefCell::default(),
        });
        let (weak, tui): (Weak<Inner>, Weak<Tui>) = (Rc::downgrade(&inner), cx.tui.weak());
        inner.inline.on_click(move || {
            let (Some(inner), Some(tui)) = (weak.upgrade(), tui.upgrade()) else { return };
            let Some((session, message, id)) = inner.call.borrow().clone() else { return };
            let part = tui.data.read(|state| match state.message(&session, &message)? {
                SessionMessageInfo::Assistant(message) => message.content.iter().find_map(|item| match item {
                    SessionMessageAssistantContentItem::Tool(tool) if tool.id == id => Some(tool.clone()),
                    _ => None,
                }),
                _ => None,
            });
            let Some(part) = part else { return };
            let weak = Rc::downgrade(&inner);
            let tui_weak = tui.weak();
            tui.app.defer(move |_| {
                let (Some(inner), Some(tui)) = (weak.upgrade(), tui_weak.upgrade()) else { return };
                *inner.dialog.borrow_mut() = execute::show(&tui, part);
            });
        });
        Self(inner)
    }

    pub fn root(&self) -> &View {
        &self.0.root
    }

    pub fn restyle(&self, cx: &Context<'_>) {
        let inner = &self.0;
        inner.inline.restyle();
        for block in inner.file_blocks.borrow().iter() {
            block.restyle();
        }
        inner.paints.restyle(cx.theme);
        for row in inner.rows.borrow().iter() {
            row.0.paint_border();
            row.0.paint();
        }
        inner.shown_output.take();
    }

    pub fn update(&self, cx: &Context<'_>, props: &Props<'_>) {
        let inner = &self.0;
        let status = props.status();
        let failed = props.metadata.get("error") == Some(&Value::Bool(true)) || status == Status::Error;
        inner.inline.set(Inline {
            color: failed.then_some(cx.theme.text.feedback.error.base),
            spinner: matches!(status, Status::Streaming | Status::Running),
            text: "execute".to_owned(),
            clickable: true,
            error_click: true,
            ..Inline::new(
                props,
                if failed {
                    "✗"
                } else if status == Status::Completed {
                    "✓"
                } else {
                    "│"
                },
                "execute",
                true,
            )
        });

        let calls = execute_calls(props.metadata.get("toolCalls").unwrap_or(&Value::Null));
        // A call's summary, after the scrollbar, the row's left padding and its icon (`ExecuteCallSummaryRow` measures
        // the same).
        let width = cx.rows_width().saturating_sub(usize::from(CALL_PADDING + ICON_WIDTH));
        let mut rows = inner.rows.borrow_mut();
        // `Index` drops rows from the end; the column is rebuilt when it shrinks.
        if calls.len() < rows.len() {
            rows.truncate(calls.len());
            inner.calls.clear();
            for row in rows.iter() {
                inner.calls.add(row.root());
            }
        }
        for (index, call) in calls.into_iter().enumerate() {
            let raw_model = call.input.as_ref().and_then(|m| m.get("model")).and_then(Value::as_str);
            let find = |provider: &str, model: &str| cx.tui.local.find_model(cx.models, provider, model);
            let model = super::subagent::model_label(raw_model, find);
            match rows.get(index) {
                Some(row) => row.set(call, model, width),
                None => {
                    let expanded = cx.toggles.switch();
                    expanded.key(format!("execute {} {index}", props.part.id));
                    let row = Call::new(&inner.app, &inner.theme, call, model, expanded, width);
                    inner.calls.add(row.root());
                    rows.push(row);
                }
            }
        }
        drop(rows);

        let output = props.output().filter(|_| failed).map(|output| strip_ansi_sequences(output.trim()));
        let preview = output.filter(|output| !output.is_empty()).map(|output| {
            let width = (content_width(cx) - 6).max(20) as usize;
            collapse_tool_output(&output, 4, 4 * width).0
        });
        if *inner.shown_output.borrow() != preview {
            inner.output.clear();
            inner.output.visible(preview.is_some());
            for (index, line) in preview.iter().flat_map(|text| text.split('\n')).enumerate() {
                // The reference renderer ignores text padding here; pad only its container.
                inner.output.add(
                    &Text::new(&inner.app, format!("{}{line}", if index == 0 { "↳ " } else { "  " })).fg(inner
                        .theme
                        .get()
                        .text
                        .feedback
                        .error
                        .base),
                );
            }
            *inner.shown_output.borrow_mut() = preview;
        }

        // One block per change a script made, in order, also while it runs. A change past the size cap or to a binary
        // file has no patch. Its error and permission request stay on its own row, so its changes take no part.
        let files = patch::parse_script_changes(props.metadata.get("files"));
        let (view, wrap) = patch::diff_layout(cx, content_width(cx));
        let shown = ShownFiles { files: patch::files_fingerprint(&files), view, wrap, width: content_width(cx) };
        if inner.shown_files.borrow().as_ref() != Some(&shown) {
            inner.files.clear();
            inner.paints.clear();
            let blocks = patch::file_blocks(cx, &files, view, wrap, false, shown.width, &inner.paints);
            for block in &blocks {
                inner.files.add(block.root());
            }
            inner.files.visible(!blocks.is_empty());
            *inner.file_blocks.borrow_mut() = blocks;
            *inner.shown_files.borrow_mut() = Some(shown);
        }

        if inner.call.borrow().as_ref().is_none_or(|(_, _, id)| *id != props.part.id) {
            *inner.call.borrow_mut() = Some((cx.session.clone(), props.message.to_owned(), props.part.id.clone()));
        }
        if let Some(dialog) = inner.dialog.borrow().upgrade() {
            dialog.set(props.part.clone());
        }
    }
}

#[derive(PartialEq)]
struct ShownFiles {
    /// The changes by [`patch::files_fingerprint`].
    files: u64,
    view: opentui::widget::DiffView,
    wrap: WrapMode,
    width: i64,
}

struct Call(Rc<CallInner>);

struct CallInner {
    app: App,
    theme: opencode_tui_ui::theme::Live,
    root: View,
    icon: Text,
    text: Text,
    details: View,
    call: RefCell<ExecuteCall>,
    model: RefCell<Option<String>>,
    expanded: Switch,
    hover: Cell<bool>,
    /// The summary's width, which a URL argument's summary fits in to keep its host.
    width: Cell<usize>,
}

/// The left padding of a call row.
const CALL_PADDING: u16 = 3;

impl Call {
    fn new(
        app: &App,
        theme: &opencode_tui_ui::theme::Live,
        call: ExecuteCall,
        model: Option<String>,
        expanded: Switch,
        width: usize,
    ) -> Self {
        let icon = Text::new(app, "").width(ICON_WIDTH).shrink(0.0);
        let text = Text::new(app, "").grow(1.0).wrap(WrapMode::None).truncate(true);
        let details = View::new(app)
            .column()
            .padding_edge(Edge::Left, 1)
            .border(BorderStyle::Heavy)
            .border_sides(Sides::LEFT)
            .visible(false);
        let root = View::new(app)
            .column()
            .padding_edge(Edge::Left, CALL_PADDING)
            .child(&View::new(app).row().child(&icon).child(&text))
            .child(&details);
        let inner = Rc::new(CallInner {
            app: app.clone(),
            theme: theme.clone(),
            root,
            icon,
            text,
            details,
            call: RefCell::new(call),
            model: RefCell::new(model),
            expanded,
            hover: Cell::new(false),
            width: Cell::new(width),
        });
        inner.root.on_hover(bind!(inner, |inner, _, hovered| {
            inner.root.mouse_pointer(opencode_tui_ui::click_pointer(inner.expandable()));
            inner.hover.set(hovered && inner.expandable());
            inner.paint();
        }));
        inner.root.on_click(bind!(inner, |inner, cx, _| {
            if !inner.expandable() || cx.app().selected_text().is_some_and(|text| !text.is_empty()) {
                return;
            }
            inner.expanded.flip();
            inner.paint();
        }));
        inner.paint_border();
        inner.paint();
        Self(inner)
    }

    fn root(&self) -> &View {
        &self.0.root
    }

    fn set(&self, call: ExecuteCall, model: Option<String>, width: usize) {
        if *self.0.call.borrow() == call && *self.0.model.borrow() == model && self.0.width.get() == width {
            return;
        }
        *self.0.call.borrow_mut() = call;
        *self.0.model.borrow_mut() = model;
        self.0.width.set(width);
        self.0.paint();
    }
}

impl CallInner {
    fn paint_border(&self) {
        let theme = self.theme.get();
        self.details.border_color(theme.decrease(&theme.text.muted, 1));
    }

    fn expandable(&self) -> bool {
        self.call.borrow().input.as_ref().is_some_and(|input| !input.is_empty())
    }

    fn paint(&self) {
        let call = self.call.borrow();
        let theme = &self.theme.get();
        let expanded = self.expanded.get();
        let expanded_color = theme.decrease(&theme.text.muted, 1);
        let color = if call.status == ExecuteStatus::Error {
            theme.text.feedback.error.base
        } else if self.hover.get() {
            theme.text.base
        } else if expanded || call.status == ExecuteStatus::Interrupted {
            expanded_color
        } else {
            theme.text.muted
        };
        self.icon.fg(color);
        self.icon.set_text(if call.status == ExecuteStatus::Error { "✗" } else { "›" });
        self.text.fg(color);
        let summary = model_tool_summary(
            ToolKind::of(&call.tool),
            |k| call.input.as_ref().and_then(|m| m.get(k)),
            call.status == ExecuteStatus::Running,
            self.model.borrow().as_deref(),
        );
        self.text.set_text(if expanded {
            summary.unwrap_or_else(|| call.tool.clone())
        } else {
            summary.unwrap_or_else(|| fit_execute_call_summary(&call, self.width.get()))
        });
        self.details.clear();
        self.details.visible(expanded);
        if !expanded {
            return;
        }
        for (key, value) in call.input.iter().flatten() {
            let value = match value {
                Value::String(text) => text.clone(),
                value => serde_json::to_string_pretty(value).unwrap_or_default(),
            };
            self.details.add(
                &View::new(&self.app)
                    .row()
                    .child(&Text::new(&self.app, format!("{key}: ")).shrink(0.0).fg(theme.text.muted))
                    .child(&Text::new(&self.app, value).grow(1.0).wrap(WrapMode::Word).fg(theme.text.base)),
            );
        }
    }
}
