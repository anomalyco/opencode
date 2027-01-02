//! Assistant text and streaming Markdown.

use opencode_api::generated::{AbsolutePath, LocationRef, SessionMessageAssistant, SessionMessageAssistantText};
use opentui::widget::Markdown;

use super::super::find::FindPartId;
use super::super::find_view::FindMarkdown;
use super::images::Images;
use super::list::{Context, RowEvent};
use crate::features::session_links::{self, Links};
use crate::prelude::*;

/// Assistant text: Markdown in a box padded 3 from the left, streaming until the response ends or
/// the message completes.
pub struct TextPart {
    root: View,
    markdown: Markdown,
    _links: Rc<Links>,
    /// Hook-free until the text first may hold inline math or a session ID.
    find: FindMarkdown,
    streaming: Cell<bool>,
    /// The videos the text names, under it, while the transcript shows media.
    images: Images,
    /// The files whose existence this part asked about.
    asked: RefCell<std::collections::HashSet<String>>,
    /// Renders the part's row again once a check finds a file it names.
    found: Rc<dyn Fn(&Tui)>,
    key: Rc<Cell<Option<opencode_store::MessageKey>>>,
}

impl TextPart {
    pub fn new(cx: &Context<'_>) -> Self {
        let markdown =
            opencode_tui_ui::markdown::view_without_hook(cx.app, cx.theme, cx.syntax, cx.renderers, cx.conceal, true);
        let links = session_links::clicks(cx.tui, &markdown);
        let body = View::new(cx.app).padding_edge(Edge::Left, 3).shrink(0.0).child(&markdown);
        let images = Images::new(cx, 3);
        let root = View::new(cx.app).column().shrink(0.0).child(&body).child(images.root());
        let (key, events) = (Rc::new(Cell::new(None)), cx.events.clone());
        let row = key.clone();
        let found: Rc<dyn Fn(&Tui)> = Rc::new(move |_: &Tui| {
            if let Some(key) = row.get() {
                events.send(RowEvent::Switched(key));
            }
        });
        Self {
            root,
            markdown,
            _links: links,
            find: FindMarkdown::hook_free(),
            streaming: Cell::new(true),
            images,
            asked: RefCell::default(),
            found,
            key,
        }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn restyle(&self, cx: &Context<'_>) {
        let colors = opencode_tui_ui::markdown::view_colors(cx.theme, cx.syntax);
        let width = self.markdown.rect().width as u16;
        opencode_plugin::claim::with_fence_width(width, || {
            opencode_tui_ui::markdown::restyle(&self.markdown, cx.theme, colors, cx.syntax);
        });
    }

    pub fn update(
        &self,
        cx: &Context<'_>,
        message: &SessionMessageAssistant,
        ordinal: usize,
        part: &SessionMessageAssistantText,
    ) {
        // A fence a plugin claims gets the Markdown's width before the Markdown is laid out.
        let laid = self.markdown.rect().width as u16;
        let width = if laid > 0 { laid } else { cx.content.saturating_sub(3) };
        opencode_plugin::claim::with_fence_width(width, || self.show(cx, message, ordinal, part));
    }

    pub fn update_find(
        &self,
        cx: &Context<'_>,
        message: &SessionMessageAssistant,
        ordinal: usize,
        part: &SessionMessageAssistantText,
    ) {
        let text = part.text.trim();
        if text.is_empty() {
            return;
        }
        self.find.sync(cx, &self.markdown, &self._links, &message.id.0, FindPartId::Text(ordinal), text);
    }

    fn show(
        &self,
        cx: &Context<'_>,
        message: &SessionMessageAssistant,
        ordinal: usize,
        part: &SessionMessageAssistantText,
    ) {
        let text = part.text.trim();
        self.root.visible(!text.is_empty());
        if self.find.is_hook_free()
            && (opencode_tui_ui::markdown::may_hold_math(text, cx.renderers) || text.contains("ses_"))
        {
            self._links.hook(cx.tui, cx.renderers);
            self.find.hooked();
        }
        self.markdown.conceal(cx.conceal);
        // The text is final once the provider response ends, even while tools in the same step still run.
        let streaming = message.time.streamed.is_none() && message.time.completed.is_none();
        if cx.find.is_some() && !text.is_empty() && self.markdown.with_markdown(str::is_empty) {
            if self.streaming.replace(streaming) != streaming {
                self.markdown.streaming(streaming);
            }
            self.find.sync(cx, &self.markdown, &self._links, &message.id.0, FindPartId::Text(ordinal), text);
            return;
        }
        // Content goes in before streaming ends, so completion keeps the final tokens.
        self.find.feed(&self.markdown, text, cx.find.is_some());
        if self.streaming.replace(streaming) != streaming {
            self.markdown.streaming(streaming);
        }
        if !text.is_empty() {
            self.find.sync(cx, &self.markdown, &self._links, &message.id.0, FindPartId::Text(ordinal), text);
        }
        self.show_media(cx, message, ordinal);
    }

    /// The existing videos this text names and the images its Markdown shows, once the reply has finished (`SessionMedia` under `TextPart`).
    fn show_media(&self, cx: &Context<'_>, message: &SessionMessageAssistant, ordinal: usize) {
        self.key.set(cx.lookup.key(&message.id.0));
        let items = match cx.directory.filter(|_| cx.rich_media && message.time.completed.is_some()) {
            Some(directory) => {
                let location = LocationRef { directory: AbsolutePath(directory.to_owned()), workspace_id: None };
                let exists = |file: &str, location: &LocationRef| {
                    crate::media::checks::exists(cx.tui, file, location, &self.asked, &self.found)
                };
                let prefix = format!("{}:text:{ordinal}:", message.id.0);
                crate::media::model::reply_media(message, &location, &crate::media::mentioned(cx.tui, &exists))
                    .into_iter()
                    .filter(|item| item.id.starts_with(&prefix))
                    .collect()
            }
            None => Vec::new(),
        };
        if cx.rich_media {
            self.images.update_media(cx, items);
        } else {
            self.images.root().visible(false);
        }
    }
}
