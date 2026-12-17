//! Renders to the available width and reports the diagram's measured height.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use opencode_plugin_abi::{Color, Fenced, Plugin, Rgba, Setup, Span};

use crate::flowchart::drawing::{bold, italic};
use crate::render::layout_width;
use crate::{Diagram, Kind, Palette, Rendered, draws, render};

pub const ID: &str = "opencode.merman";

pub fn plugin() -> Plugin {
    Plugin { id: ID, setup }
}

/// What each block shows, by fence key.
type Shown = Rc<RefCell<HashMap<u64, Drew>>>;

/// The kind of a block's diagram and what drew it: the text, the layout width and the palette.
#[derive(Debug)]
struct Drew {
    kind: Kind,
    code: String,
    width: i32,
    palette: Palette,
}

/// The `mermaid` fence render. It remembers what each block shows, so a fence whose newest text does not parse keeps
/// its last diagram of the same kind while it streams, and forgets it once the block goes. The text that drew the
/// diagram draws it again, at the width the block has now.
fn setup(setup: &mut Setup) -> Result<(), String> {
    register(setup, Rc::default());
    Ok(())
}

fn register(setup: &mut Setup, shown: Shown) {
    let forget = shown.clone();
    setup.on_fence_gone(move |key| {
        forget.borrow_mut().remove(&key);
    });
    setup.code_block_draws("mermaid", draws);
    setup.code_block("mermaid", move |read, fence| {
        let mut shown = shown.borrow_mut();
        let (width, palette) = (layout_width(fence.width), Palette::read(read));
        // A resize that leaves the layout width as it was, as any past 120 columns does, draws the same rows.
        let same = |last: &Drew| last.code == fence.code && last.width == width && last.palette == palette;
        if shown.get(&fence.key).is_some_and(same) {
            return Fenced::Keep;
        }
        let previous = shown.remove(&fence.key);
        let diagram = match render(&fence.code, fence.width, &palette) {
            Rendered::Diagram(diagram) => diagram,
            Rendered::Code => return Fenced::Code,
            Rendered::Syntax { kind, prefix } => {
                if let Some(previous) = previous.filter(|last| last.kind == kind && last.code != fence.code) {
                    shown.insert(fence.key, previous);
                    return Fenced::Keep;
                }
                let Some(prefix) = prefix else { return Fenced::Code };
                prefix
            }
        };
        shown.insert(fence.key, Drew { kind: diagram.kind, code: fence.code.clone(), width, palette });
        fenced(&diagram)
    });
}

/// A diagram's rows as the host draws them. TS sets one row of top margin, which Core's Markdown uses as the gap
/// before the block; the Rust Markdown puts that gap between blocks itself.
pub fn fenced(diagram: &Diagram) -> Fenced {
    let lines = diagram
        .lines
        .iter()
        .map(|line| {
            line.iter()
                .map(|run| Span {
                    fg: run.fg.map(Color::Rgba),
                    bg: run.bg.map(Color::Rgba),
                    italic: run.attributes & italic() != 0,
                    bold: run.attributes & bold() != 0,
                    ..Span::new(run.text.clone())
                })
                .collect()
        })
        .collect();
    // TS `TextRenderable`'s default fg, which unstyled cells (blank interiors, run gaps) keep.
    Fenced::Lines { lines, fg: Some(Color::Rgba(Rgba::new(255, 255, 255, 255))), drag: true }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencode_plugin::node::{Fences, Reader};
    use opencode_tui_ui::markdown::CodeBlockRenderers;
    use opencode_tui_ui::theme::{Catalog, ThemeMode};
    use opentui::prelude::*;
    use opentui::testing::TestApp;

    /// A header before a syntax error draws no rows, so the fence shows its source.
    #[test]
    fn bare_header_does_not_draw() {
        assert!(!draws("gitGraph\n\nnotACommand", 80));
        assert!(draws("gitGraph\n  commit\n\nnotACommand", 80));
    }

    #[test]
    fn removed_diagrams_leave_no_kinds() {
        let app = TestApp::new(80, 200);
        let theme = Catalog::default().load("opencode", ThemeMode::Dark).unwrap().theme;
        let shown = Shown::default();
        let mut registered = opencode_plugin_abi::Registered::new(ID, None);
        register(&mut registered.setup(), shown.clone());
        let registered = Rc::new(registered);
        let gone = registered.clone();
        let fences = Fences::new(Some(Rc::new(move |key| gone.fence_gone().iter().for_each(|run| run(key)))));
        let (render, reader_theme) = (registered.fences()[0].1.clone(), theme.clone());
        let mut renderers = CodeBlockRenderers::default();
        renderers.register(
            "mermaid",
            Rc::new(move |block| {
                let (render, theme) = (render.clone(), reader_theme.clone());
                fences.render(block, &reader_theme, move |fence| render(&Reader::new(&theme, ThemeMode::Dark), fence))
            }),
        );
        let syntax = opencode_tui_ui::code::syntax_theme(&theme);
        let view = opencode_tui_ui::markdown::view(&app, &theme, &syntax, &renderers, true, false);
        app.root().add(&view);
        let diagrams =
            (0..5).map(|at| format!("```mermaid\nflowchart LR\n  A{at} --> B{at}\n```\n")).collect::<String>();
        view.set_markdown(&diagrams);
        app.render();
        assert_eq!(shown.borrow().len(), 5);
        app.root().clear();
        drop(view);
        app.render();
        assert!(shown.borrow().is_empty(), "{:?}", shown.borrow());
    }
}
