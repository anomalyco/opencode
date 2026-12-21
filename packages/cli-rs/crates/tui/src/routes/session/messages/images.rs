//! Image previews for user messages and tool results. Inline data decodes locally; media references fetch by hash.

use opencode_api::generated::{
    ExperimentalMediaGetInput, MediaHash, PromptFileAttachment, PromptFileSource, SessionMessageAssistantTool,
    SessionMessageAssistantToolState, ToolContent,
};
use opencode_store::Data;
use opencode_tui_ui::prompt_input::attach::data_uri;
use opentui::native::ImageFit;
use opentui::widget::ImageView;

use super::list::Context;

use crate::prelude::*;

const VISIBLE: usize = 3;

/// Images by URI, for the viewer (which takes each with an optional caption).
type Gallery = Rc<[(String, Option<String>)]>;

pub struct Images {
    /// The media tiles that replace the images under the `rich_media` flag (`SessionMedia`).
    strip: Box<crate::media::tile::Strip>,
    /// Whether the root holds the strip rather than images.
    tiles: Cell<bool>,
    padding_left: u16,
    app: App,
    data: Data,
    tui: std::rc::Weak<crate::app::Tui>,
    root: View,
    /// The images shown, and the height of their cells.
    rendered: RefCell<Option<(Gallery, u16)>>,
    /// Bytes read for `media:` refs, by URI, shared by the row's images.
    media: Rc<RefCell<HashMap<String, Vec<u8>>>>,
    texts: Rc<RefCell<Vec<Text>>>,
}

impl Images {
    pub fn new(cx: &Context<'_>, padding_left: u16) -> Self {
        let root = View::new(cx.app)
            .row()
            .shrink(0.0)
            .gap(1)
            .padding_edge(Edge::Top, 1)
            .padding_edge(Edge::Left, padding_left)
            .padding_edge(Edge::Right, 2)
            .padding_edge(Edge::Bottom, 1)
            .visible(false);
        Self {
            strip: Box::new(crate::media::tile::Strip::new(cx.tui)),
            tiles: Cell::new(false),
            padding_left,
            app: cx.app.clone(),
            data: cx.tui.data.clone(),
            tui: cx.tui.weak(),
            root,
            rendered: RefCell::default(),
            media: Rc::default(),
            texts: Rc::default(),
        }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn restyle(&self, theme: &Theme) {
        self.strip.restyle(theme);
        for text in self.texts.borrow().iter() {
            text.fg(theme.text.base);
        }
    }

    /// `SessionMedia`: the session's media `items` in tiles. A tile opens the viewer over the whole session's gallery
    /// at that item, while the transcript shows media.
    pub fn update_media(&self, cx: &Context<'_>, items: Vec<crate::media::model::MediaItem>) {
        if !self.tiles.replace(true) {
            self.root.clear();
            self.texts.borrow_mut().clear();
            self.rendered.take();
            self.root.add(self.strip.root());
        }
        let items = if cx.image_preview { items } else { Vec::new() };
        self.root.visible(!items.is_empty());
        let (_, rows) = cx.app.size();
        let height = (rows / 4).clamp(4, 8);
        // The left border of a user message takes one more cell.
        let width = cx.content.saturating_sub(self.padding_left + 3);
        let (session, shown) = (cx.session.clone(), items.clone());
        self.strip.update(
            &items,
            width,
            height,
            Rc::new(move |tui, index| crate::media::open_gallery(tui, &session, shown.get(index))),
        );
    }

    pub fn update(&self, cx: &Context<'_>, uris: Vec<String>) {
        if self.tiles.replace(false) {
            self.root.clear();
        }
        let uris = if cx.image_preview { uris } else { Vec::new() };
        let (_, rows) = cx.app.size();
        let height = (rows / 4).clamp(4, 8);
        let same = |(shown, at): &(Gallery, u16)| *at == height && shown.iter().map(|(uri, _)| uri).eq(&uris);
        if self.rendered.borrow().as_ref().is_some_and(same) {
            return;
        }
        self.root.clear();
        self.texts.borrow_mut().clear();
        self.root.visible(!uris.is_empty());
        // The row's one copy of its images, which every cell's click shares; the viewer copies it when one opens it.
        let images: Gallery = uris.into_iter().map(|uri| (uri, None)).collect();
        for (index, (uri, _)) in images.iter().take(VISIBLE).enumerate() {
            let cell = View::new(&self.app)
                .width(height * 2)
                .height(height)
                .basis(Length::Cells(f32::from(height * 2)))
                .shrink(1.0)
                .align_items(Align::Center)
                .justify(Justify::Center);
            self.show(&cell, uri);
            let (tui, images) = (self.tui.clone(), images.clone());
            cell.mouse_pointer(MousePointer::POINTER).on_mouse(move |cx, event| {
                if event.kind != MouseEventKind::Up(MouseButton::Left) {
                    return;
                }
                cx.stop_propagation();
                if let Some(tui) = tui.upgrade() {
                    crate::dialogs::image_preview::show(&tui, images.to_vec(), index);
                }
            });
            self.root.add(&cell);
        }
        if images.len() > VISIBLE {
            let more = Text::new(&self.app, format!("+{} more", images.len() - VISIBLE)).wrap(WrapMode::None);
            self.root.add(
                &View::new(&self.app)
                    .width(8)
                    .height(height)
                    .shrink(1.0)
                    .align_items(Align::Center)
                    .justify(Justify::Center)
                    .child(&more),
            );
            self.texts.borrow_mut().push(more);
        }
        *self.rendered.borrow_mut() = Some((images, height));
    }

    /// Puts the image, or `No preview` when it cannot load, into `cell`.
    fn show(&self, cell: &View, uri: &str) {
        if let Some(hash) = media_hash(uri) {
            if let Some(bytes) = self.media.borrow().get(uri) {
                place(&self.app, cell, Some(bytes), &self.texts);
                return;
            }
            let client = self.data.client().clone();
            let input = ExperimentalMediaGetInput { hash: MediaHash(hash.to_owned()) };
            let (cell, media, uri, app) = (cell.clone(), self.media.clone(), uri.to_owned(), self.app.clone());
            let texts = self.texts.clone();
            self.app.spawn(async move { client.experimental_media_get(&input).await }, move |_, result| {
                let bytes = result.ok().map(|bytes| bytes.to_vec());
                place(&app, &cell, bytes.as_deref(), &texts);
                if let Some(bytes) = bytes {
                    media.borrow_mut().insert(uri, bytes);
                }
            });
            return;
        }
        place(&self.app, cell, data_uri(uri).as_deref(), &self.texts);
    }
}

fn place(app: &App, cell: &View, bytes: Option<&[u8]>, texts: &RefCell<Vec<Text>>) {
    cell.clear();
    let image = ImageView::new(app).fit(ImageFit::Cover).width(Length::Percent(100.0)).height(Length::Percent(100.0));
    match bytes.map(|bytes| image.load(bytes)) {
        Some(Ok(image)) => {
            cell.add(&image);
        }
        _ => {
            let text = Text::new(app, "No preview");
            cell.add(&text);
            texts.borrow_mut().push(text);
        }
    };
}

/// The images of a user message's attachments, each once (`deduplicateVisibleImages`).
pub fn user_images(files: &[PromptFileAttachment]) -> Vec<String> {
    let mut seen = Vec::new();
    files
        .iter()
        .filter(|file| file.mime.starts_with("image/"))
        .filter(|file| {
            let mention = file.mention.as_ref().map(|mention| mention.text.as_str());
            let inline = matches!(file.source, PromptFileSource::Inline(_));
            let Some(mention) = mention.filter(|_| inline) else { return true };
            let key = (
                file.mime.clone(),
                file.name.clone(),
                file.description.clone(),
                mention.to_owned(),
                file.data.0.clone(),
            );
            if seen.contains(&key) {
                return false;
            }
            seen.push(key);
            true
        })
        .map(attachment_uri)
        .collect()
}

/// Where an attachment's bytes are: its `media:` ref, as a read with refs leaves a stored file, else its inline bytes
/// as a `data:` URI.
pub(crate) fn attachment_uri(file: &PromptFileAttachment) -> String {
    match media_hash(&file.data.0) {
        Some(_) => file.data.0.clone(),
        None => format!("data:{};base64,{}", file.mime, file.data.0),
    }
}

pub fn tool_images(tool: &SessionMessageAssistantTool) -> Vec<String> {
    let content = match &tool.state {
        SessionMessageAssistantToolState::Completed(done) => done.content.as_slice(),
        SessionMessageAssistantToolState::Error(failed) => failed.content.as_deref().unwrap_or_default(),
        _ => &[],
    };
    content
        .iter()
        .filter_map(|item| match item {
            ToolContent::File(file)
                if file.mime.starts_with("image/")
                    // An empty data URI marks a payload discarded while previews are off.
                    && ((file.uri.starts_with("data:image/") && !file.uri.ends_with(','))
                        || media_hash(&file.uri).is_some()) =>
            {
                Some(file.uri.clone())
            }
            _ => None,
        })
        .collect()
}

pub(crate) fn media_hash(uri: &str) -> Option<&str> {
    let hash = uri.strip_prefix("media:")?;
    (hash.len() == 64 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))).then_some(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_uris_name_their_hash() {
        let hash = "a".repeat(64);
        assert_eq!(media_hash(&format!("media:{hash}")), Some(hash.as_str()));
        assert_eq!(media_hash("media:abc"), None);
    }
}
