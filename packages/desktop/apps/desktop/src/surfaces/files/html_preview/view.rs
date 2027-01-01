//! Inline HTML viewer stage for the Files pane on native desktop: live isolated `oc-preview://`
//! Chromium surface when the browser engine is ready, or explicit download / progress / loading /
//! error cards with a `View source` action (never silently falling back to stripped plain text).

use browser_pane::{ENGINE_DOWNLOAD_MB, EngineStatus};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use rune::{Align, El, Tx, col, el, icon, row, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use super::{HTML_PREVIEWS, HtmlPreviewPhase, surface_key};
use crate::App;
use crate::surfaces::browser::view::{
    ProgressKeys, engine_progress_card, fault_text, surface_instance_id,
};
use crate::view::{UI, UI_MED};

const HTML_PROGRESS_KEYS: ProgressKeys = ProgressKeys {
    card: "files-html-installing",
    mb: "files-html-dl-mb",
    track: "files-html-dl-track",
    fill: "files-html-dl-fill",
};

/// Renders the inline HTML browser preview (or its engine status / error card) inside the Files
/// viewer. Returns `None` only for mock-browser fixtures and virtual files (`skill://`, paired
/// machines), which keep the static HTML reader or source view.
pub(super) fn view(app: &App, p: &Pal, sid: &str, path: &str) -> Option<El> {
    if !super::handles_path(app, path) {
        return None;
    }
    let unavailable = opencode_i18n::t!("ui.fileMedia.state.unavailable", kind = "HTML");
    let status = app.workspace_panes.browser.host.status();
    if let Some(card) = engine_progress_card(p, &status, HTML_PROGRESS_KEYS, || {
        Some(
            row()
                .mt(6.0)
                .gap(8.0)
                .center_y()
                .child(view_source_button(p, sid, path, ButtonVariant::Ghost)),
        )
    }) {
        return Some(card);
    }
    let inner = match status {
        EngineStatus::Unsupported => {
            let desc = opencode_i18n::t!("rune.browser.unsupported.description").to_owned();
            fallback_card(p, sid, path, &ic::GLOBE, unavailable, Some(desc), None)
        }
        EngineStatus::NotInstalled => {
            let dl_btn = crate::widgets::button(
                opencode_i18n::t!("plugin.file.view.download"),
                ButtonVariant::Contrast,
            )
            .on_press(|s: &mut App| s.start_browser_install())
            .build(&kit(p))
            .key("files-html-download-engine-btn")
            .label_static(opencode_i18n::t!("rune.browser.engine.download"))
            .focus_default(p);
            let hint =
                opencode_i18n::t!("rune.browser.engine.needsDownload", size = ENGINE_DOWNLOAD_MB);
            fallback_card(p, sid, path, &ic::GLOBE, hint, None, Some(dl_btn))
        }
        EngineStatus::Downloading { .. } | EngineStatus::Verifying | EngineStatus::Paused(_) => {
            unreachable!()
        }
        EngineStatus::Failed(failure) => {
            let retry_btn = failure.fault.retryable().then(|| {
                crate::widgets::button(
                    opencode_i18n::t!("rune.home.noServer.retryShort"),
                    ButtonVariant::Contrast,
                )
                .on_press(|s: &mut App| s.start_browser_install())
                .build(&kit(p))
                .key("files-html-retry-engine-btn")
                .label_static(opencode_i18n::t!("rune.browser.engine.retryDownload"))
                .focus_default(p)
            });
            fallback_card(
                p,
                sid,
                path,
                &ic::WARNING,
                unavailable,
                Some(fault_text(&failure.fault)),
                retry_btn,
            )
        }
        EngineStatus::Unchecked
        | EngineStatus::Installed
        | EngineStatus::Connecting
        | EngineStatus::Ready => {
            if !app.browser_preview_supported() {
                let detail = opencode_i18n::t!("plugin.file.view.loadFailed").to_owned();
                return Some(fallback_card(
                    p,
                    sid,
                    path,
                    &ic::WARNING,
                    unavailable,
                    Some(detail),
                    None,
                ));
            }
            let entry = app
                .kernel
                .slots
                .try_untracked(&HTML_PREVIEWS)
                .and_then(|previews| previews.entries.get(&(sid.to_owned(), path.to_owned())));
            match entry.map(|e| &e.phase) {
                Some(HtmlPreviewPhase::Refused(code)) => {
                    let detail = format!("{} ({code})", opencode_i18n::t!("plugin.file.view.loadFailed"));
                    fallback_card(p, sid, path, &ic::WARNING, unavailable, Some(detail), None)
                }
                Some(HtmlPreviewPhase::Attached { tab_id, .. }) => {
                    let tid = *tab_id;
                    let tab = app.workspace_panes.browser.host.tab(tid);
                    // `browser.preview.restricted` is raised when a single subresource (such as
                    // `/favicon.ico` or a parent-folder asset) is denied; keep the rendered page
                    // visible and only replace it for tab-level refusals or main-frame errors.
                    if let Some(code) = tab
                        .and_then(|t| t.refusal.as_deref())
                        .filter(|&c| c != "browser.preview.restricted")
                    {
                        let detail =
                            format!("{} ({code})", opencode_i18n::t!("plugin.file.view.loadFailed"));
                        fallback_card(p, sid, path, &ic::WARNING, unavailable, Some(detail), None)
                    } else if let Some(err) = tab.and_then(|t| t.load_error.as_deref()) {
                        fallback_card(
                            p,
                            sid,
                            path,
                            &ic::WARNING,
                            unavailable,
                            Some(err.to_owned()),
                            None,
                        )
                    } else if status == EngineStatus::Ready && tab.is_some() {
                        live_surface(app, p, sid, path, tid)
                    } else {
                        loading_stage(p)
                    }
                }
                Some(HtmlPreviewPhase::Spawning) | None => loading_stage(p),
            }
        }
    };
    Some(inner)
}

fn live_surface(app: &App, p: &Pal, sid: &str, path: &str, tid: u64) -> El {
    let panel_sc = rune::Tracked::untracked(&app.plugins).panel_scale.get();
    let scale = if panel_sc > 1.001 { panel_sc } else { crate::windows::view_scale(app) };
    let zoom = app.effective_zoom();
    let surface_id = surface_instance_id(3, "file", sid, Some(path));
    let key = surface_key(sid, path);
    let surface = app
        .workspace_panes
        .browser
        .host
        .surface_el(
            key,
            surface_id,
            tid,
            scale / zoom,
            zoom,
            |s: &mut App| &mut s.workspace_panes.browser.host,
            focus_html_tab,
        )
        .chain_on_focus_change(move |s: &mut App, focused: bool, _| {
            let previews = s.kernel.slots.get_mut(&HTML_PREVIEWS);
            if focused {
                previews.focused_tab = Some(tid);
            } else if previews.focused_tab == Some(tid) {
                previews.focused_tab = None;
            }
        });
    let bars = crate::surfaces::browser::prompts::view_bars(app, p, tid);
    let modal = crate::surfaces::browser::prompts::view_modal(app, p, tid);
    col()
        .key(["files-html-browser-wrap-", sid, "-", path].concat())
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .w_full()
        .fill(p.bg_base)
        .children(bars)
        .child(
            col()
                .key(["files-html-browser-page-", sid, "-", path].concat())
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .child(surface)
                .children(modal),
        )
}

fn loading_stage(p: &Pal) -> El {
    col()
        .key("files-html-loading")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .center()
        .child(opencode_ui::widgets::loader().size(18.0).build(&kit(p)))
}

fn view_source_button(p: &Pal, sid: &str, path: &str, variant: ButtonVariant) -> El {
    let sid = sid.to_owned();
    let path = path.to_owned();
    crate::widgets::button(opencode_i18n::t!("plugin.file.view.viewSource"), variant)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            crate::files::split::show_html_source(s, &sid, &path);
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels);
        })
        .build(&kit(p))
        .key("files-html-view-source-btn")
        .focus_default(p)
}

fn fallback_card(
    p: &Pal,
    sid: &str,
    path: &str,
    glyph: &'static rune::Icon,
    heading: String,
    detail: Option<String>,
    primary_btn: Option<El>,
) -> El {
    let source_variant =
        if primary_btn.is_some() { ButtonVariant::Ghost } else { ButtonVariant::Neutral };
    let mut card = col()
        .key("files-html-fallback")
        .max_w(360.0)
        .gap(8.0)
        .items_center()
        .child(icon(glyph, 20.0).color(p.icon_muted))
        .child(text(heading).font(UI_MED).color(p.text).align(Align::Center).wrap());
    if let Some(detail) = detail {
        card = card.child(text(detail).font(UI).color(p.muted).align(Align::Center).wrap());
    }
    let bar = row()
        .mt(8.0)
        .gap(8.0)
        .center_y()
        .children(primary_btn)
        .child(view_source_button(p, sid, path, source_variant));
    el().key("files-html-fallback-stage")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .padding(24.0)
        .center()
        .child(card.child(bar))
}

fn focus_html_tab(s: &mut App, tid: u64) {
    s.composer.focused = false;
    s.kernel.slots.get_mut(&crate::panels::SIDE).focus.focus();
    s.kernel.slots.get_mut(&HTML_PREVIEWS).focused_tab = Some(tid);
    s.workspace_panes.browser.host.focus_embed_tab(tid);
}
