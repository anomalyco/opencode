use opentui::native::ImageFit;
use opentui::widget::ImageView;

pub use opencode_tui_ui::prompt_input::attach::*;

use super::editor::Inner;

use crate::prelude::*;

const VISIBLE: usize = 3;

/// The draft's media tiles, with the items, width and height they show.
type DraftStrip = (crate::media::tile::Strip, Vec<crate::media::model::MediaItem>, u16, u16);

pub struct Previews {
    root: View,
    rendered: std::cell::RefCell<Option<Shown>>,
    paints: Paints,
    /// The draft's media tiles under the `rich_media` flag, and what they last showed.
    strip: RefCell<Option<DraftStrip>>,
}

/// Files, height, and option used by the preview cache.
type Shown = (Vec<(Option<String>, Option<String>, u64)>, u16, bool);

impl Previews {
    pub fn new(app: &App) -> Self {
        Self {
            root: View::new(app)
                .row()
                .shrink(0.0)
                .gap(1)
                .padding_edge(Edge::Bottom, 1)
                .justify(Justify::Start)
                .visible(false),
            rendered: std::cell::RefCell::default(),
            paints: Paints::default(),
            strip: RefCell::default(),
        }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn restyle(&self, theme: &Theme) {
        self.paints.restyle(theme);
        if let Some((strip, ..)) = &*self.strip.borrow() {
            strip.restyle(theme);
        }
    }

    pub fn update(&self, tui: &Tui, prompt: &Inner) {
        if tui.rich_media() {
            return self.update_media(tui, prompt);
        }
        if self.strip.borrow_mut().take().is_some() {
            self.root.clear();
            self.rendered.take();
        }
        let enabled = tui.settings.info().prompt.and_then(|prompt| prompt.image_preview).unwrap_or(false);
        let height = (tui.app.size().1 / 4).clamp(4, 8);
        let next = (fingerprint(&prompt.prompt.borrow()), height, enabled);
        if self.rendered.borrow().as_ref() == Some(&next) {
            return;
        }
        *self.rendered.borrow_mut() = Some(next);
        let images = if enabled { images(&prompt.prompt.borrow()) } else { Vec::new() };
        let uris: Vec<String> = images.iter().map(|(uri, _)| uri.clone()).collect();
        let app = &tui.app;
        let theme = tui.page();
        self.root.clear();
        self.paints.clear();
        self.root.visible(!uris.is_empty());
        self.root.height(height + 1);
        let open = |index: usize| {
            let weak = tui.weak();
            let images = images.clone();
            move |_: &mut Cx<'_>, event: &MouseEvent| {
                if event.kind != MouseEventKind::Up(MouseButton::Left) {
                    return;
                }
                if let Some(tui) = weak.upgrade() {
                    crate::dialogs::image_preview::show(&tui, images.clone(), index);
                }
            }
        };
        for (index, uri) in uris.iter().take(VISIBLE).enumerate() {
            let cell = View::new(app)
                .width(height * 2)
                .height(height)
                .basis(Length::Cells(f32::from(height * 2)))
                .shrink(1.0)
                .align_items(Align::Center)
                .justify(Justify::Center);
            let image =
                ImageView::new(app).fit(ImageFit::Cover).width(Length::Percent(100.0)).height(Length::Percent(100.0));
            match data_uri(uri).map(|bytes| image.load(&bytes)) {
                Some(Ok(image)) => {
                    cell.add(&image);
                }
                _ => {
                    let text = Text::new(app, "No preview");
                    cell.add(&text);
                    self.paints.add(&theme, move |theme| {
                        text.fg(theme.text.muted);
                    });
                }
            };
            cell.mouse_pointer(MousePointer::POINTER).on_mouse(open(index));
            self.root.add(&cell);
        }
        if uris.len() > VISIBLE {
            let label = Text::new(app, format!("+{} more", uris.len() - VISIBLE)).wrap(WrapMode::None).truncate(true);
            let more = View::new(app)
                .width(8)
                .height(height)
                .basis(Length::Cells(8.0))
                .shrink(1.0)
                .align_items(Align::Center)
                .justify(Justify::Center)
                .child(&label);
            self.paints.add(&theme, move |theme| {
                label.fg(theme.text.muted);
            });
            more.mouse_pointer(MousePointer::POINTER).on_mouse(open(VISIBLE));
            self.root.add(&more);
        }
    }
}

impl Previews {
    /// The draft's images and videos as media tiles, unless `prompt.image_preview` is off.
    fn update_media(&self, tui: &Tui, prompt: &Inner) {
        let enabled = tui.settings.info().prompt.and_then(|prompt| prompt.image_preview) != Some(false);
        let height = (tui.app.size().1 / 4).clamp(4, 8);
        let laid = self.root.element().rect().width as u16;
        let width = if laid > 0 { laid } else { tui.app.size().0.saturating_sub(6) };
        let mut slot = self.strip.borrow_mut();
        if slot.is_none() {
            self.root.clear();
            self.paints.clear();
            self.rendered.take();
            let strip = crate::media::tile::Strip::new(tui);
            self.root.add(strip.root());
            *slot = Some((strip, Vec::new(), 0, 0));
        }
        let Some((strip, shown, shown_width, shown_height)) = slot.as_mut() else { return };
        // Typing changes no file, so the tiles are only rebuilt and compared when one changed.
        let next = (fingerprint(&prompt.prompt.borrow()), height, enabled);
        if *shown_width == width && self.rendered.borrow().as_ref() == Some(&next) {
            return;
        }
        *self.rendered.borrow_mut() = Some(next);
        let items = if enabled { draft_media(&prompt.prompt.borrow(), tui.startup.args.local) } else { Vec::new() };
        if *shown == items && *shown_width == width && *shown_height == height {
            return;
        }
        self.root.visible(!items.is_empty());
        self.root.height(height + 1);
        let opened = items.clone();
        strip.update(
            &items,
            width,
            height,
            Rc::new(move |tui, index| {
                crate::media::viewer::open(tui, opened.clone(), index, Default::default());
            }),
        );
        (*shown, *shown_width, *shown_height) = (items, width, height);
    }
}

/// The draft's images and videos (`draftMedia`), each image pasted twice under one label once. A `file://` uri names
/// a file this terminal can read only when the server runs on this machine.
pub fn draft_media(prompt: &Value, local: bool) -> Vec<crate::media::model::MediaItem> {
    use crate::media::model::MediaItem;
    let files = prompt["files"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut seen = Vec::new();
    files
        .iter()
        .enumerate()
        .filter(|(_, file)| {
            let uri = file["uri"].as_str().unwrap_or_default();
            let mention = file["mention"]["text"].as_str().filter(|text| !text.is_empty());
            let Some(mention) = mention.filter(|_| files.len() >= 2 && uri.starts_with("data:image/")) else {
                return true;
            };
            let key = (&file["name"], &file["description"], mention, uri);
            if seen.contains(&key) {
                return false;
            }
            seen.push(key);
            true
        })
        .filter_map(|(index, file)| {
            let (kind, mime) = media(file, local)?;
            let id =
                format!("draft:{}", file["mention"]["text"].as_str().map_or_else(|| index.to_string(), str::to_owned));
            Some(MediaItem {
                id,
                kind,
                mime,
                uri: file["uri"].as_str()?.into(),
                name: file["name"].as_str().map(str::to_owned),
                path: file["path"].as_str().filter(|path| !path.is_empty()).map(str::to_owned),
                source: None,
                location: None,
            })
        })
        .collect()
}

/// The kind and type of a draft file [`draft_media`] shows, read without copying its uri.
fn media(file: &Value, local: bool) -> Option<(crate::media::model::MediaKind, String)> {
    use crate::media::model::{MediaKind, media_kind, media_mime};
    let uri = file["uri"].as_str()?;
    let path = file["path"].as_str().filter(|path| !path.is_empty());
    let typed = uri.strip_prefix("data:").map(|rest| rest[..rest.find([';', ',']).unwrap_or(rest.len())].to_owned());
    let named = || media_mime(path.unwrap_or(uri), opencode_util::path::Flavor::NATIVE).map(str::to_owned);
    let mime = typed.or_else(named).unwrap_or_default();
    let kind = media_kind(&mime, file["name"].as_str());
    let readable = uri.starts_with("data:") || path.is_some() || (uri.starts_with("file:") && local);
    (kind != MediaKind::Other && readable).then_some((kind, mime))
}

/// `prompt.images.view`: the preview dialog from the first image, or under rich media the viewer over the draft's
/// media.
pub fn view(tui: &Tui, prompt: &Inner) {
    if tui.rich_media() {
        let items = draft_media(&prompt.prompt.borrow(), tui.startup.args.local);
        if let Some(tui) = tui.weak().upgrade().filter(|_| !items.is_empty()) {
            tui.dialogs.clear();
            crate::media::viewer::open(&tui, items, 0, Default::default());
        }
        return;
    }
    let images = images(&prompt.prompt.borrow());
    if !images.is_empty() {
        crate::dialogs::image_preview::show(tui, images, 0);
    }
}

/// Whether `prompt.images.view` has something to show: the draft's media under rich media, else its images.
pub fn has_media(tui: &Tui, prompt: &Inner) -> bool {
    if tui.rich_media() {
        let local = tui.startup.args.local;
        return prompt.prompt.borrow()["files"]
            .as_array()
            .is_some_and(|files| files.iter().any(|file| media(file, local).is_some()));
    }
    has_images(prompt)
}

pub fn has_images(prompt: &Inner) -> bool {
    prompt.prompt.borrow()["files"].as_array().is_some_and(|files| {
        files.iter().any(|file| file["uri"].as_str().is_some_and(|uri| uri.starts_with("data:image/")))
    })
}

/// What the previews depend on, without copying the URIs, which hold whole images: each file's label, name, and a
/// hash of its path and its URI's length and ends. Kept files' URIs differ only in their content hash.
fn fingerprint(prompt: &Value) -> Vec<(Option<String>, Option<String>, u64)> {
    use std::hash::{Hash, Hasher};
    prompt["files"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|file| {
            (file["mention"]["text"].as_str().map(str::to_owned), file["name"].as_str().map(str::to_owned), {
                let uri = file["uri"].as_str().unwrap_or_default().as_bytes();
                let mut hasher = std::hash::DefaultHasher::new();
                let ends = (&uri[..uri.len().min(512)], &uri[uri.len().saturating_sub(512)..]);
                (file["path"].as_str(), uri.len(), ends).hash(&mut hasher);
                hasher.finish()
            })
        })
        .collect()
}

#[test]
fn kept_files_of_the_same_length_differ() {
    let kept = |hash| serde_json::json!({ "files": [{ "uri": format!("file:///s/prompt-media/{hash}.png") }] });
    assert_ne!(fingerprint(&kept("aa")), fingerprint(&kept("bb")));
}
