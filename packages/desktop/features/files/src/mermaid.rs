//! The .mmd and .mermaid stage. Index the immutable drawing's actual text rather than node
//! syntax, comments, accessibility descriptions or temporary hover duplicates.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use opencode_code_view::CodeDocState;
use opencode_search::{SlabFind, SlabMatch};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::markdown_style;
use rune::{El, TextHighlight, Tx, col};
use rune_kit::MarkdownStyle;
use rune_kit::mermaid::DrawingModel;

use crate::FilesHost;
use super::markdown;

pub(crate) fn kind(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("mmd") || ext.eq_ignore_ascii_case("mermaid"))
}

pub(crate) struct Diagram {
    model: DrawingModel,
    source: Rc<str>,
    style: Rc<MarkdownStyle>,
    keys: Vec<String>,
    ids: HashMap<String, usize>,
    slab: SlabFind,
}

impl Diagram {
    fn new(model: DrawingModel, source: Rc<str>, style: Rc<MarkdownStyle>) -> Self {
        let mut slab = SlabFind::default();
        let mut keys = Vec::new();
        let mut ids = HashMap::new();
        for (id, value) in model.labels() {
            slab.push(value);
            ids.insert(id.to_owned(), keys.len());
            keys.push(id.to_owned());
        }
        Self { model, source, style, keys, ids, slab }
    }

    pub(crate) fn matches(&self, query: &str) -> Vec<SlabMatch> {
        let mut hits = Vec::new();
        self.slab.find(query, |hit| hits.push(hit));
        hits
    }

    pub(crate) fn label_count(&self) -> usize {
        self.keys.len()
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        let keys_b = self
            .keys
            .capacity()
            .saturating_mul(std::mem::size_of::<String>())
            .saturating_add(self.keys.iter().fold(0usize, |a, k| a.saturating_add(k.capacity())));
        let ids_b = self
            .ids
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, usize)>() + 1)
            .saturating_add(self.ids.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())));
        std::mem::size_of::<Self>()
            .saturating_add(self.source.len())
            .saturating_add(std::mem::size_of::<MarkdownStyle>())
            .saturating_add(keys_b)
            .saturating_add(ids_b)
            .saturating_add(self.slab.estimated_bytes())
    }

    pub(crate) fn reveal(&self, sid: &str, path: &str, hit: &SlabMatch, tx: &mut Tx) {
        if let Some(key) = self.keys.get(hit.row) {
            tx.scroll_center_in_instant(scroll_key(sid, path), key);
        }
    }

    pub(crate) fn view<H: FilesHost + 'static>(
        &self,
        s: &H,
        sid: &str,
        path: &str,
        p: &Pal,
        paint: impl Fn(usize) -> Vec<TextHighlight>,
    ) -> El {
        let d = self
            .model
            .draw(|key| self.ids.get(key).map_or_else(Vec::new, |id| paint(*id)));
        let hidden = s.open_diagram_source().as_deref() == Some(self.source.as_ref());
        let bounds = Rc::new(Cell::new([0.0f32; 4]));
        let bounds_layout = Rc::clone(&bounds);
        let bounds_tap = Rc::clone(&bounds);
        let source = Rc::clone(&self.source);
        let source_tap = Rc::clone(&self.source);
        let style = Rc::clone(&self.style);
        let style_tap = Rc::clone(&self.style);
        let figure = d
            .el
            .opacity(if hidden { 0.0 } else { 1.0 })
            .radius(6.0)
            .role("button")
            .label(path.to_owned())
            .focusable(true)
            .focus_default(p)
            .cursor(rune::Cursor::ZoomIn)
            .on_layout_any(move |rect, tx| {
                bounds_layout.set(rect);
                tx.live_only();
            })
            .on_gesture_arena(
                |arena| {
                    arena.add(rune::TapRecognizer::new());
                },
                move |s: &mut H, out, tx| {
                    if matches!(out.output, rune::RecognizerOutput::Tap { .. }) {
                        s.open_diagram(Rc::clone(&source_tap), bounds_tap.get(), Rc::clone(&style_tap), tx);
                    }
                },
            )
            .on_press(move |s: &mut H, tx: &mut Tx| {
                if tx.press_point().is_none() {
                    s.open_diagram(Rc::clone(&source), bounds.get(), Rc::clone(&style), tx);
                }
            });
        opencode_ui::scroller::scroller(scroll_key(sid, path)).build::<H>(
            p,
            col().w_full().grow(1.0).min_h(0.0).fill(p.bg_base),
            col()
                .w_full()
                .min_h(d.size[1])
                .center()
                .child(figure),
        )
    }
}

impl super::label_find::LabelDoc for Diagram {
    type Key = usize;
    fn scan(&self, query: &str) -> Vec<SlabMatch> {
        self.matches(query)
    }
    fn index(&self, key: usize) -> Option<usize> {
        (key < self.label_count()).then_some(key)
    }
    fn reveal_hit(&self, sid: &str, path: &str, hit: &SlabMatch, tx: &mut Tx) {
        self.reveal(sid, path, hit, tx);
    }
}

fn scroll_key(sid: &str, path: &str) -> String {
    format!("file-diagram-{sid}-{path}-scroll")
}

/// One prepared diagram per session, only for the pane last drawn. Do not retain an index for
/// every source tab or parse a known unsupported drawing again on every frame.
#[derive(Default)]
pub(crate) struct Stage(RefCell<Option<Layout>>);

struct Layout {
    rev: u64,
    width: u32,
    theme: (usize, u64, bool, bool),
    mermaid_gen: u64,
    diagram: Option<Rc<Diagram>>,
}

impl Stage {
    pub(crate) fn has_any(&self) -> bool {
        self.0.borrow().is_some()
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        let Ok(guard) = self.0.try_borrow() else {
            return 0;
        };
        guard
            .as_ref()
            .and_then(|l| l.diagram.as_ref())
            .map_or(0, |d| d.estimated_bytes())
    }

    pub(crate) fn clear_all(&mut self) {
        *self.0.get_mut() = None;
    }

    pub(crate) fn matches_doc(&self, doc: &CodeDocState) -> bool {
        self.0.borrow().as_ref().is_some_and(|c| c.rev == doc.keys_rev)
    }

    pub(crate) fn clear(&mut self, doc: &CodeDocState) {
        if self.0.get_mut().as_ref().is_some_and(|c| c.rev == doc.keys_rev) {
            *self.0.get_mut() = None;
        }
    }

    pub(crate) fn current(&self, doc: &CodeDocState) -> Option<Rc<Diagram>> {
        self.0
            .borrow()
            .as_ref()
            .filter(|c| c.rev == doc.keys_rev)?
            .diagram
            .clone()
    }

    pub(crate) fn prepare(&self, sid: &str, path: &str, doc: &CodeDocState, p: &Pal) {
        let opencode_code_view::Content::Text { size } = *doc.content() else { return };
        if !kind(path) || size > markdown::RENDER_LIMIT {
            return;
        }
        const STEP: f32 = 16.0;
        let width = rune::memo::layout_with(&scroll_key(sid, path), |r| {
            let w = r[2].clamp(40.0, 896.0);
            let snapped = if w >= 896.0 { 896.0 } else { ((w / STEP).floor() * STEP).max(40.0) };
            snapped.to_bits()
        })
        .map_or(720.0, f32::from_bits);
        let theme = (p.theme, p.generation, p.dark, p.forced);
        let mermaid_gen = rune_kit::mermaid::web_ready_generation();
        if self
            .0
            .borrow()
            .as_ref()
            .is_some_and(|s| s.rev == doc.keys_rev && s.width == width.to_bits() && s.theme == theme && s.mermaid_gen == mermaid_gen)
        {
            return;
        }
        let style = Rc::new(markdown_style(p, p.text, width));
        let source = Rc::<str>::from(doc.text());
        let diagram = rune_kit::mermaid::prepare(&source, &style, width)
            .map(|m| Rc::new(Diagram::new(m, Rc::clone(&source), Rc::clone(&style))));
        self.0.replace(Some(Layout {
            rev: doc.keys_rev,
            width: width.to_bits(),
            theme,
            mermaid_gen,
            diagram,
        }));
    }
}
