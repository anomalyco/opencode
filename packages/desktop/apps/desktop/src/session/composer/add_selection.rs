//! Add selection to context (`context.addSelection`, ⇧⌘L; `use-session-commands.tsx:376-393,
//! 597-606`): the lines selected in the side panel's open file go to the composer as a file
//! card (`editor.tsx:802-830`), and out with the next prompt as `file://<path>?start=&end=`
//! without a mention (`request.ts:187-196`).

use std::fmt::Write as _;

use opencode_ui::virtual_key::{format_u64, with_stack_key_parts};
use rune::{El, Tx, el, icon};

use crate::App;
use crate::attachments::remove_button;
use crate::palette::Pal;

pub use opencode_runtime::ContextFile;

impl App {
    /// The side panel's open file, its tab's session, and the lines selected in it (`activeFile`,
    /// `file.selectedLines`). Rendered Markdown has no line selection.
    fn selected_lines(&self) -> Option<(String, Option<(u32, u32)>)> {
        let (session, path) = self.active_file_tab()?;
        let path = path?;
        let m = crate::files::split::ready_module(self)?;
        let lines = (m.selected_lines)(self, &session, &path)?;
        Some((path, lines))
    }

    /// Desktop's `canAddSelectionContext`: a file is open with lines selected, or an active
    /// rendered Markdown selection can be quoted into the composer.
    pub fn can_add_selection(&self) -> bool {
        self.selected_lines().is_some_and(|(_, lines)| lines.is_some())
            || crate::quote::can_quote_active_markdown(self)
    }

    pub fn add_selection(&mut self, tx: &mut Tx) {
        let selected = self.selected_lines();
        // Active source tab line selection takes precedence over a secondary rendered Markdown pane.
        if let Some((path, Some((start, end)))) = selected {
            let file = ContextFile { path, start, end };
            // One card per file and range (`contextItemKey`).
            if !self.composer_ext.attach.context.contains(&file) {
                tx.follow_edge();
                self.composer_ext.attach.context.push(file);
            }
            return;
        }
        if crate::quote::quote_active_markdown(self, tx) {
            return;
        }
        if selected.is_some() {
            crate::status_toast::say(self, opencode_i18n::t!("toast.context.noLineSelection.title"), opencode_i18n::t!("toast.context.noLineSelection.description"));
        }
    }
}

/// The context cards, after the quotes and before the attachments, each with its hover remove.
pub fn chips(s: &App, p: &Pal) -> Vec<El> {
    s.composer_ext.attach.context.iter().map(|f| chip(p, f)).collect()
}

pub(crate) fn chip(p: &Pal, f: &ContextFile) -> El {
    let name = opencode_kit::path::basename(&f.path);
    // One buffer: the type label, then the line range written straight onto it.
    let mut label = session_view::composer::attachments::type_label(name);
    if f.start == f.end {
        write!(label, ":{}", f.start).ok();
    } else {
        write!(label, ":{}-{}", f.start, f.end).ok();
    }
    let card = session_view::composer::attachments::context_card(p, name, icon(rune_theme_opencode::file_icons::file(&f.path), 12.0).color(p.text), label).help(f.path.clone());
    let gone = f.clone();
    let remove = remove_button(p, name, 160.0, move |s: &mut App| s.composer_ext.attach.context.retain(|c| *c != gone));
    let (mut start_buf, mut end_buf) = ([0u8; 20], [0u8; 20]);
    with_stack_key_parts(
        &[
            "context-",
            &f.path,
            ":",
            format_u64(u64::from(f.start), &mut start_buf),
            "-",
            format_u64(u64::from(f.end), &mut end_buf),
        ],
        |k| el().key(k),
    )
    .hover_group()
    .child(card)
    .child(remove)
}

/// The cards as the next prompt's files, leaving the composer without them.
pub fn take(s: &mut App) -> Vec<opencode_kit::client::FileInput> {
    let directory = s.composer_directory();
    std::mem::take(&mut s.composer_ext.attach.context).iter().map(|f| crate::mentions::context_input(&directory, &f.path, f.start, f.end)).collect()
}
