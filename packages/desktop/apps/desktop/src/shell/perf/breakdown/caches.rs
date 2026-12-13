//! Export-time heap byte attribution for plugin custom diffs, code-field gutter caches,
//! annotations (`LINE_COMMENTS`, `QUOTE` + `QUOTE_MORE`), inline PDF previews, file-tree scroll
//! TLS maps, code-view `BAND_KEYS`, and prompt history.
//!
//! Runs strictly on demand inside [`super::collect`] without touching `Tracked` cells, keeping all
//! rows disjoint from off-allocator rows (`native.storage.sqlite`, `app.office.shared_surfaces`)
//! and `memory.residency`.

use crate::App;

/// Appends disjoint, non-zero byte rows for remaining plugin, annotation, Files TLS, and
/// code-view static caches.
pub(super) fn collect(app: &App, push: &mut impl FnMut(&'static str, usize)) {
    let slots = &app.kernel.slots;
    push(
        "app.plugins.custom_diffs",
        slots
            .try_untracked(&crate::plugin_host::native::custom_diff::CUSTOM_DIFFS)
            .map_or(0, |s| s.estimated_bytes()),
    );
    push(
        "app.plugins.code_field_gutter",
        crate::plugin_host::ui::code_field::estimated_bytes(),
    );
    push(
        "app.annotations.line_comments",
        slots
            .try_untracked(&crate::line_comments::LINE_COMMENTS)
            .map_or(0, |lc| lc.estimated_bytes()),
    );
    let quote_bytes = slots
        .try_untracked(&crate::quote::QUOTE)
        .map_or(0, |q| q.estimated_bytes())
        .saturating_add(
            slots
                .try_untracked(&crate::quote::QUOTE_MORE)
                .map_or(0, |m| m.estimated_bytes()),
        );
    push("app.annotations.quotes", quote_bytes);
    push(
        "app.files.pdf_previews",
        slots
            .try_untracked(&crate::files::pdf::PDF_PREVIEWS)
            .map_or(0, |p| p.estimated_bytes()),
    );
    push("app.files.tree_tls", crate::files::tree_scroll_tls_bytes());
    push("app.code_view.band_keys", opencode_code_view::band_keys_bytes());
    push(
        "app.prompts.history",
        slots
            .try_untracked(&crate::prompt_history::PROMPTS)
            .map_or(0, prompt_history_bytes),
    );
}

fn prompt_history_bytes(prompts: &crate::prompt_history::PromptHistory) -> usize {
    let mut total = 0usize;
    for shell in [false, true] {
        let entries = prompts.entries(shell);
        total = total.saturating_add(
            entries
                .len()
                .saturating_mul(std::mem::size_of::<crate::prompt_history::Entry>()),
        );
        for e in entries {
            total = total
                .saturating_add(e.text.capacity())
                .saturating_add(
                    e.pills
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(std::ops::Range<usize>, String)>()),
                )
                .saturating_add(
                    e.pills
                        .iter()
                        .fold(0usize, |a, (_, id)| a.saturating_add(id.capacity())),
                );
        }
    }
    total
}
