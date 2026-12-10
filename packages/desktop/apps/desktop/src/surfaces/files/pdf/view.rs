//! Inline PDF viewer stage for the Files pane: live Chromium PDF surface when the browser engine
//! is available, or clean download / progress / error / fallback cards with external open and
//! reveal actions.

use std::sync::Arc;

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use rune::{Align, El, Tx, col, el, icon, row, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

#[cfg(not(target_arch = "wasm32"))]
use browser_pane::{ENGINE_DOWNLOAD_MB, EngineStatus};
#[cfg(not(target_arch = "wasm32"))]
use rune::Spring;
#[cfg(not(target_arch = "wasm32"))]
use rune_kit::Loader;

#[cfg(not(target_arch = "wasm32"))]
use super::PDF_PREVIEWS;
use crate::App;
use crate::files::FilesHost;
use crate::view::{UI, UI_MED};
#[cfg(not(target_arch = "wasm32"))]
use crate::view::UI_SMALL;
#[cfg(not(target_arch = "wasm32"))]
use crate::odometer::odometer_end;
#[cfg(not(target_arch = "wasm32"))]
use crate::surfaces::browser::view::fault_text;

/// Renders the inline PDF viewer stage inside the Files pane.
pub fn view(
    app: &App,
    p: &Pal,
    sid: &str,
    path: &str,
    bytes: Option<&Arc<[u8]>>,
    size: usize,
) -> El {
    let inner = view_inner(app, p, sid, path, bytes, size);
    let sizer = app.files().stage_size.clone();
    col()
        .key(format!("files-pdf-wrap-{sid}-{path}"))
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .w_full()
        .fill(p.layer1)
        .on_layout_tx(move |s: &mut App, [_, _, w, h], tx| {
            let prev = sizer.get();
            if (prev[0] - w).abs() > 0.5 || (prev[1] - h).abs() > 0.5 {
                sizer.set([w, h]);
                s.touch_files();
                tx.instant();
            } else {
                tx.live_only();
            }
        })
        .child(inner)
}

#[cfg(target_arch = "wasm32")]
fn view_inner(
    app: &App,
    p: &Pal,
    _sid: &str,
    path: &str,
    _bytes: Option<&Arc<[u8]>>,
    size: usize,
) -> El {
    let kind = opencode_i18n::t!("model.details.input.pdf");
    let title = opencode_i18n::t!("ui.fileMedia.state.unavailable", kind = kind);
    let detail = opencode_i18n::t!("plugin.file.view.binary", size = opencode_i18n::bytes(size as u64));
    fallback_card(app, p, path, &ic::OUTLINE_HEXAGONAL_WARNING, title, detail, None)
}

#[cfg(not(target_arch = "wasm32"))]
fn view_inner(
    app: &App,
    p: &Pal,
    sid: &str,
    path: &str,
    bytes: Option<&Arc<[u8]>>,
    size: usize,
) -> El {
    let kind = opencode_i18n::t!("model.details.input.pdf");
    let unavailable = opencode_i18n::t!("ui.fileMedia.state.unavailable", kind = kind);
    let size_line = opencode_i18n::t!("plugin.file.view.binary", size = opencode_i18n::bytes(size as u64));
    if bytes.is_none() {
        return fallback_card(app, p, path, &ic::OUTLINE_HEXAGONAL_WARNING, unavailable, size_line, None);
    }
    let status = if app.use_mock_browser() {
        EngineStatus::Ready
    } else {
        app.workspace_panes.browser.host.status()
    };
    match status {
        EngineStatus::Unsupported => {
            let desc = opencode_i18n::t!("rune.browser.unsupported.description").to_owned();
            fallback_card(app, p, path, &ic::GLOBE, unavailable, desc, None)
        }
        EngineStatus::NotInstalled => {
            let dl_btn = crate::widgets::button(opencode_i18n::t!("plugin.file.view.download"), ButtonVariant::Contrast)
                .on_press(|s: &mut App| s.start_browser_install())
                .build(&kit(p))
                .key("files-pdf-download-engine-btn")
                .label_static(opencode_i18n::t!("rune.browser.engine.download"))
                .focus_default(p);
            let hint = opencode_i18n::t!("rune.browser.engine.needsDownload", size = ENGINE_DOWNLOAD_MB);
            fallback_card(app, p, path, &ic::GLOBE, hint, size_line, Some(dl_btn))
        }
        EngineStatus::Downloading { downloaded_bytes, total_bytes } => {
            let frac = total_bytes
                .filter(|&t| t > 0)
                .map_or(0.25, |t| (downloaded_bytes as f32 / t as f32).clamp(0.03, 1.0));
            progress_card(
                app,
                p,
                path,
                opencode_i18n::t!("rune.browser.engine.downloading"),
                Some((downloaded_bytes, total_bytes)),
                frac,
            )
        }
        EngineStatus::Verifying => {
            progress_card(app, p, path, opencode_i18n::t!("rune.browser.engine.verifying"), None, 1.0)
        }
        EngineStatus::Paused(reason) => progress_card(app, p, path, reason.describe(), None, 0.25),
        EngineStatus::Failed(failure) => {
            let retry_btn = failure.fault.retryable().then(|| {
                crate::widgets::button(opencode_i18n::t!("rune.home.noServer.retryShort"), ButtonVariant::Contrast)
                    .on_press(|s: &mut App| s.start_browser_install())
                    .build(&kit(p))
                    .key("files-pdf-retry-engine-btn")
                    .label_static(opencode_i18n::t!("rune.browser.engine.retryDownload"))
                    .focus_default(p)
            });
            fallback_card(app, p, path, &ic::WARNING, unavailable, fault_text(&failure.fault), retry_btn)
        }
        EngineStatus::Unchecked | EngineStatus::Installed | EngineStatus::Connecting | EngineStatus::Ready => {
            let entry = app
                .kernel
                .slots
                .get(&PDF_PREVIEWS)
                .entries
                .get(&(sid.to_owned(), path.to_owned()));
            if let Some(err) = entry.and_then(|e| e.error.as_deref()) {
                return fallback_card(app, p, path, &ic::WARNING, unavailable, err.to_owned(), None);
            }
            if let Some(tid) = entry.and_then(|e| e.tab_id)
                && app.workspace_panes.browser.host.tab(tid).is_some()
            {
                let panel_sc = app.plugins.panel_scale.get();
                let scale = if panel_sc > 1.001 { panel_sc } else { crate::windows::view_scale(app) };
                return app
                    .workspace_panes
                    .browser
                    .host
                    .surface_el(
                        format!("files-pdf-{sid}-{path}"),
                        tid,
                        scale / *app.zoom,
                        *app.zoom,
                        |s: &mut App| &mut s.workspace_panes.browser.host,
                        focus_pdf_tab,
                    )
                    .chain_on_focus_change(move |s: &mut App, focused: bool, _| {
                        let pdfs = s.kernel.slots.get_mut(&PDF_PREVIEWS);
                        if focused {
                            pdfs.focused_tab = Some(tid);
                        } else if pdfs.focused_tab == Some(tid) {
                            pdfs.focused_tab = None;
                        }
                    });
            }
            col()
                .key("files-pdf-loading")
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .center()
                .child(Loader::new().size(18.0).build(&kit(p)))
        }
    }
}

fn fallback_actions(app: &App, p: &Pal, path: &str, has_primary: bool) -> Vec<El> {
    let outside = crate::files::data::is_outside(path);
    let can_reveal = !crate::files::data::is_virtual(path)
        && if outside { app.can_reveal_outside() } else { app.can_open_in() };
    let mut actions = Vec::new();
    if !outside
        && app.can_open_in()
        && let Some(cur) = app.open_in_current()
    {
        let at = path.to_owned();
        let label = opencode_i18n::t!("plugin.file.open.ariaLabel", app = cur.label);
        actions.push(
            crate::widgets::button(label, ButtonVariant::Neutral)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    s.open_in_launch_current(&at, false, false);
                })
                .build(&kit(p))
                .key("files-pdf-open-in-btn")
                .focus_default(p),
        );
    }
    if can_reveal {
        let at = path.to_owned();
        let label = opencode_i18n::t!("plugin.file.view.reveal", app = app.open_in_finder_label());
        let variant = if !has_primary && actions.is_empty() { ButtonVariant::Neutral } else { ButtonVariant::Ghost };
        actions.push(
            crate::widgets::button(label, variant)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    if opencode_kit::path::is_absolute(&at) {
                        crate::files::links::reveal_outside_file(s, &at);
                    } else {
                        s.open_in_reveal(&at);
                    }
                })
                .build(&kit(p))
                .key("files-pdf-reveal-btn")
                .focus_default(p),
        );
    }
    actions
}

fn fallback_card(
    app: &App,
    p: &Pal,
    path: &str,
    glyph: &'static rune::Icon,
    heading: String,
    detail: String,
    primary_btn: Option<El>,
) -> El {
    let extra = fallback_actions(app, p, path, primary_btn.is_some());
    let has_actions = primary_btn.is_some() || !extra.is_empty();
    let mut card = col()
        .key("files-pdf-fallback")
        .max_w(360.0)
        .gap(8.0)
        .items_center()
        .child(icon(glyph, 20.0).color(p.icon_muted))
        .child(text(heading).font(UI_MED).color(p.text).align(Align::Center).wrap())
        .child(text(detail).font(UI).color(p.muted).align(Align::Center).wrap());
    if has_actions {
        let mut bar = row().mt(8.0).gap(8.0).center_y().children(primary_btn);
        for btn in extra {
            bar = bar.child(btn);
        }
        card = card.child(bar);
    }
    el().key("files-pdf-fallback-stage")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .padding(24.0)
        .center()
        .child(card)
}

#[cfg(not(target_arch = "wasm32"))]
fn progress_card(
    app: &App,
    p: &Pal,
    path: &str,
    label: &str,
    bytes: Option<(u64, Option<u64>)>,
    frac: f32,
) -> El {
    let bar_w = 240.0;
    let odometer = bytes.map(|(downloaded_bytes, total_bytes)| {
        let done_mb = (downloaded_bytes as f64 / 1_000_000.0).floor();
        let tot_mb = total_bytes.filter(|&t| t > 0).map(|t| (t as f64 / 1_000_000.0).round().max(1.0));
        let odo_label = match tot_mb {
            Some(tot) => format!("{done_mb:.0} / {tot:.0} MB"),
            None => format!("{done_mb:.0} MB"),
        };
        odometer_end("files-pdf-dl-mb", odo_label, done_mb, UI_MED, p.text)
    });
    let actions = fallback_actions(app, p, path, true);
    let mut card = col()
        .key("files-pdf-installing")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .center()
        .padding(28.0)
        .gap(10.0)
        .child(
            row()
                .w(bar_w)
                .center_y()
                .child(text(label.to_owned()).font(UI_SMALL).color(p.muted).grow(1.0).shrink().min_w(0.0).truncate_fade())
                .children(odometer),
        )
        .child(
            el().key("files-pdf-dl-track")
                .w(bar_w)
                .h(5.0)
                .radius(2.5)
                .clip_rounded(2.5)
                .fill(p.layer3)
                .child(el().key("files-pdf-dl-fill").w(bar_w * frac).h(5.0).radius(2.5).fill(p.icon).motion(Spring::new(0.25, 0.0))),
        );
    if !actions.is_empty() {
        let mut bar = row().mt(6.0).gap(8.0).center_y();
        for btn in actions {
            bar = bar.child(btn);
        }
        card = card.child(bar);
    }
    card
}

#[cfg(not(target_arch = "wasm32"))]
fn focus_pdf_tab(s: &mut App, tid: u64) {
    s.composer.focused = false;
    s.kernel.slots.get_mut(&crate::panels::SIDE).focus.focus();
    s.kernel.slots.get_mut(&PDF_PREVIEWS).focused_tab = Some(tid);
    s.workspace_panes.browser.host.focus_embed_tab(tid);
}