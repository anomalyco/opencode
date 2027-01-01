//! What `ui.browserSurface` draws: a page's frames, and until the engine runs, the engine's
//! state in their place (its first-use download, the download's progress, why it failed, or
//! that this build has none).

use browser_pane::{Distrust, ENGINE_DOWNLOAD_MB, EngineStatus, Fault, Net};
use std::sync::OnceLock;

use opencode_ui::focus::FocusExt;
use opencode_ui::odometer::odometer_end;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popover::MENU;
use opencode_ui::style::{UI_MED, UI_SMALL};
use rune::{El, Spring, Tx, col, el, icon, row, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use super::host::{BrowserPaneTarget, BrowserSurfaceHost};

type CurrentSurfaceFn = fn(&mut dyn FnMut(&str));

static CURRENT_SURFACE: OnceLock<CurrentSurfaceFn> = OnceLock::new();

/// Registers the host shell's active plugin-surface lookup once at startup.
pub fn configure_current_surface(f: CurrentSurfaceFn) {
    let _ = CURRENT_SURFACE.set(f);
}

fn with_current_surface(mut f: impl FnMut(&str)) {
    if let Some(cb) = CURRENT_SURFACE.get() {
        cb(&mut f);
    } else {
        f("");
    }
}

/// Neutral button opening `tab_id`'s requested web URL in the OS default browser when one exists
/// and passes `external_url_allowed_for_tab`.
fn open_external_btn<H: BrowserSurfaceHost + 'static>(s: &H, p: &Pal, tab_id: u64) -> Option<El> {
    s.browser_tab_external_url(tab_id)?;
    let label = opencode_i18n::t!("plugin.browser.external.open");
    Some(
        opencode_ui::widgets::button(label, ButtonVariant::Neutral)
            .on_press(move |s: &mut H, tx: &mut Tx| s.open_browser_tab_externally(tab_id, tx))
            .build(&kit(p))
            .key("browser-open-external-btn")
            .focus_default(p),
    )
}

/// The address "Open in system browser" opens, in text: the views without an engine hide the
/// address bar, and the button must not open something the person can't see.
fn requested_url(s: &dyn BrowserSurfaceHost, p: &Pal, tab_id: u64) -> Option<El> {
    let url = s.browser_tab_external_url(tab_id)?;
    Some(text(url).key("browser-requested-url").font(UI_SMALL).color(p.text).wrap().align(rune::Align::Center).max_w(360.0))
}

const BROWSER_PROGRESS_KEYS: ProgressKeys = ProgressKeys {
    card: "browser-installing",
    mb: "browser-dl-mb",
    track: "browser-dl-track",
    fill: "browser-dl-fill",
};

thread_local! {
    static SURFACE_RENDER_SEQ: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    static PANEL_RENDER_SLOT: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

/// Restores the outer unkeyed browser/embed surface counter when a plugin surface render finishes.
pub struct SurfaceRenderGuard(Option<u32>);

impl Drop for SurfaceRenderGuard {
    fn drop(&mut self) {
        SURFACE_RENDER_SEQ.set(self.0);
    }
}

/// Scopes deterministic per-render ordinals for unkeyed surfaces without a per-item identity.
pub fn begin_surface_render() -> SurfaceRenderGuard {
    SurfaceRenderGuard(SURFACE_RENDER_SEQ.replace(Some(0)))
}

/// Restores the outer mounted panel slot when `plugin_host::ui::panels::render` finishes.
pub struct PanelRenderGuard(Option<u8>);

impl Drop for PanelRenderGuard {
    fn drop(&mut self) {
        PANEL_RENDER_SLOT.set(self.0);
    }
}

/// Scopes the mounted physical pane slot (`Side`, `Split`, `Bottom`, or narrow `mobile`) so
/// switching instance tabs inside one pane keeps one `surface_id` while split panes stay distinct.
pub fn begin_panel_render(pane: BrowserPaneTarget, mobile: bool) -> PanelRenderGuard {
    let slot = if mobile {
        3
    } else {
        match pane {
            BrowserPaneTarget::Side => 0,
            BrowserPaneTarget::Split => 1,
            BrowserPaneTarget::Bottom => 2,
        }
    };
    PanelRenderGuard(PANEL_RENDER_SLOT.replace(Some(slot)))
}

/// Stable per-instance hover-cursor identity separating simultaneous browser, embed, and PDF
/// surfaces that may share an `El::key` (such as `"browser-surface"` across split panes) while
/// staying invariant when a single slot swaps its displayed `tab_id` or panel tab in place.
pub fn surface_instance_id(kind: u8, plugin: &str, item: &str, node_key: Option<&str>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    kind.hash(&mut h);
    plugin.hash(&mut h);
    // Panel surface keys embed the active tab instance (`panel:<spec>:<sid>:<instance>`), so hash
    // the mounted pane slot instead of the raw `panel:*` key (retaining nested/non-panel keys).
    with_current_surface(|surface| match PANEL_RENDER_SLOT.get() {
        Some(slot) if surface.starts_with("panel:") => {
            1u8.hash(&mut h);
            slot.hash(&mut h);
        }
        Some(slot) => {
            2u8.hash(&mut h);
            slot.hash(&mut h);
            surface.hash(&mut h);
        }
        None => {
            0u8.hash(&mut h);
            surface.hash(&mut h);
        }
    });
    item.hash(&mut h);
    match node_key {
        Some(k) => {
            1u8.hash(&mut h);
            k.hash(&mut h);
        }
        None if !item.is_empty() => {
            // Non-empty `item` (e.g. `embed_id`) already matches the node's own `El::key`; skip
            // the shared render ordinal so an earlier sibling transitioning loading -> live cannot
            // shift a mounted surface's identity mid-drag (or mid-hover).
            0u8.hash(&mut h);
        }
        None => {
            let seq = match SURFACE_RENDER_SEQ.get() {
                Some(cur) => {
                    SURFACE_RENDER_SEQ.set(Some(cur.wrapping_add(1)));
                    cur
                }
                None => 0,
            };
            2u8.hash(&mut h);
            seq.hash(&mut h);
        }
    }
    h.finish()
}

fn on_ext_popup_backdrop_press(app: &mut dyn BrowserSurfaceHost, tab_id: u64, tx: &mut Tx) {
    if app.active_browser_tab_id() == Some(tab_id) {
        app.browser_mut().host.close_extension_popup_without_engine_focus();
        tx.focus("browser-surface", false);
        app.focus_browser_page(tab_id);
        app.browser_mut().host.focus_tab(tab_id);
    } else {
        super::extensions::dismiss_popup_preserving_focus(app, tx.focused());
    }
}

fn on_page_stack_layout(app: &mut dyn BrowserSurfaceHost, w: f32, h: f32, tx: &mut Tx) {
    set_browser_pane_size(app, w, h);
    let browser = app.browser_untracked();
    if matches!(browser.overlay.state, super::comment::Overlay::Idle)
        && browser.host.popup_tab_id().is_none()
    {
        tx.live_only();
    }
}

mod ops {
    use opencode_ui::palette::{Pal, kit};
    use opencode_ui::popover::{MENU, surface as popover_surface};
    use rune::{El, MagnifyEvent, Tx};
    use rune_kit::ButtonVariant;

    use super::{
        BrowserSurfaceHost, on_ext_popup_backdrop_press, on_page_stack_layout, open_external_btn,
        with_browser_viewport_sync,
    };

    pub(super) trait SurfaceOps: 'static {
        fn open_external_btn(&self, p: &Pal, tab_id: u64) -> Option<El>;
        fn install_btn(&self, p: &Pal, label: &str, variant: ButtonVariant) -> El;
        fn view_bars(&self, p: &Pal, tab_id: u64) -> Vec<El>;
        fn view_modal(&self, p: &Pal, tab_id: u64) -> Option<El>;
        fn comment_overlay(&self, p: &Pal, tab_id: u64) -> Option<El>;
        fn popup_surface(&self, surface_id: u64, scale: f32, zoom: f32) -> Option<El>;
        fn ext_popup_card(&self, p: &Pal, label: &str) -> El;
        fn wire_ext_popup_backdrop(&self, backdrop: El, tab_id: u64) -> El;
        fn page_surface(&self, surface_id: u64, tab_id: u64, scale: f32, zoom: f32) -> El;
        fn wire_page_stack_layout(&self, stack: El) -> El;
        fn wire_magnify(&self, viewport: El, tab_id: u64) -> El;
    }

    const _: Option<&dyn SurfaceOps> = None;

    impl<H: BrowserSurfaceHost + 'static> SurfaceOps for H {
        fn open_external_btn(&self, p: &Pal, tab_id: u64) -> Option<El> {
            open_external_btn(self, p, tab_id)
        }
        fn install_btn(&self, p: &Pal, label: &str, variant: ButtonVariant) -> El {
            opencode_ui::widgets::button(label, variant)
                .on_press(|s: &mut H| s.start_browser_install())
                .build(&kit(p))
        }
        fn view_bars(&self, p: &Pal, tab_id: u64) -> Vec<El> {
            super::super::prompts::view_bars(self, p, tab_id)
        }
        fn view_modal(&self, p: &Pal, tab_id: u64) -> Option<El> {
            super::super::prompts::view_modal(self, p, tab_id)
        }
        fn comment_overlay(&self, p: &Pal, tab_id: u64) -> Option<El> {
            super::super::comment::view(self, p, tab_id)
        }
        fn popup_surface(&self, surface_id: u64, scale: f32, zoom: f32) -> Option<El> {
            self.browser().host.popup_surface_el(
                "browser-ext-popup",
                surface_id,
                scale / zoom,
                zoom,
                |app: &mut H| &mut app.browser_mut().host,
            )
        }
        fn ext_popup_card(&self, p: &Pal, label: &str) -> El {
            popover_surface::<H>(p, MENU, "browser-ext-popup-card", label)
        }
        fn wire_ext_popup_backdrop(&self, backdrop: El, tab_id: u64) -> El {
            backdrop.on_press(move |app: &mut H, tx: &mut Tx| on_ext_popup_backdrop_press(app, tab_id, tx))
        }
        fn page_surface(&self, surface_id: u64, tab_id: u64, scale: f32, zoom: f32) -> El {
            let page = self.browser().host.surface_el_with_read_and_layout(
                "browser-surface",
                surface_id,
                tab_id,
                scale / zoom,
                zoom,
                |app: &H| &app.browser_untracked().host,
                |app: &mut H| &mut app.browser_mut().host,
                with_browser_viewport_sync::<H>,
                |app: &mut H, id| app.focus_browser_page(id),
            );
            // Uncovered from its leading edge, the page's last frame from before the resize keeps
            // to the trailing edge that shows, rather than leaving it blank until the next arrives.
            if self.side_reveals_from_end() { page.surface_anchor(rune::Align::End, rune::Align::Start) } else { page }
        }
        fn wire_page_stack_layout(&self, stack: El) -> El {
            stack.on_layout_tx(|app: &mut H, [_, _, w, h], tx| on_page_stack_layout(app, w, h, tx))
        }
        fn wire_magnify(&self, viewport: El, tab_id: u64) -> El {
            viewport.on_magnify(move |app: &mut H, _: MagnifyEvent, tx: &mut Tx| {
                app.browser_untracked().host.reset_zoom_wheel(tab_id);
                tx.live_only();
                true
            })
        }
    }
}

/// Page `tab_id`'s surface for instance `surface_id`, `scale` device pixels a point, or the
/// engine's state while it can't show pages; `None` when the engine is ready and the page isn't open.
#[inline]
pub fn surface<H: BrowserSurfaceHost + 'static>(s: &H, p: &Pal, surface_id: u64, tab_id: u64, scale: f32) -> Option<El> {
    surface_inner(s, s, p, surface_id, tab_id, scale)
}

#[inline(never)]
fn surface_inner(
    s: &dyn BrowserSurfaceHost,
    ops: &dyn ops::SurfaceOps,
    p: &Pal,
    surface_id: u64,
    tab_id: u64,
    scale: f32,
) -> Option<El> {
    let status = s.browser().host.status();
    // The background download, when the pane opens on it, shows here and goes on.
    if let Some(card) = engine_progress_card(p, &status, BROWSER_PROGRESS_KEYS, || {
        ops.open_external_btn(p, tab_id).map(|b| b.mt(4.0))
    }) {
        return Some(card);
    }
    Some(match status {
        EngineStatus::Unsupported => unsupported(p, requested_url(s, p, tab_id), ops.open_external_btn(p, tab_id)),
        EngineStatus::Downloading { .. } | EngineStatus::Verifying | EngineStatus::Paused(_) => unreachable!(),
        EngineStatus::NotInstalled => {
            let dl_btn = ops.install_btn(p, opencode_i18n::t!("plugin.file.view.download"), ButtonVariant::Contrast)
                .key("browser-download-btn")
                .label_static(opencode_i18n::t!("rune.browser.engine.download"))
                .focus_default(p);
            col()
                .key("browser-download-prompt")
                .grow(1.0)
                .w_full()
                .center()
                .padding(28.0)
                .gap(14.0)
                .child(icon(&ic::GLOBE, 20.0).color(p.icon_muted))
                .child(text(opencode_i18n::t!("rune.browser.engine.needsDownload", size = ENGINE_DOWNLOAD_MB)).font(UI_MED).color(p.text).truncate_fade())
                .child(row().gap(8.0).center_y().child(dl_btn).children(ops.open_external_btn(p, tab_id)))
        }
        EngineStatus::Failed(failure) => {
            let ext_btn = ops.open_external_btn(p, tab_id);
            let retry_btn = failure.fault.retryable().then(|| {
                ops.install_btn(p, opencode_i18n::t!("rune.home.noServer.retryShort"), ButtonVariant::Neutral)
                    .key("browser-retry-btn")
                    .label_static(opencode_i18n::t!("rune.browser.engine.retryDownload"))
                    .focus_default(p)
            });
            let actions = (retry_btn.is_some() || ext_btn.is_some())
                .then(|| row().gap(8.0).center_y().children(retry_btn).children(ext_btn));
            let url = (failure.fault == Fault::NotPublished).then(|| requested_url(s, p, tab_id)).flatten();
            col()
                .key("browser-download-failed")
                .grow(1.0)
                .w_full()
                .center()
                .padding(28.0)
                .gap(14.0)
                .child(icon(&ic::WARNING, 20.0).color(p.icon_muted))
                .child(text(fault_text(&failure.fault)).font(UI_SMALL).color(p.muted).wrap().align(rune::Align::Center).max_w(320.0))
                .children(url)
                .children(actions)
        }
        EngineStatus::Unchecked | EngineStatus::Installed | EngineStatus::Connecting | EngineStatus::Ready => {
            let tab = s.browser().host.tab(tab_id)?;
            super::poll::note_surface_drawn(tab.id);
            let bars = ops.view_bars(p, tab.id);
            let modal = ops.view_modal(p, tab.id);
            let zoom = s.zoom();
            let ext_popup = ops.popup_surface(surface_id, scale, zoom).map(|surface| {
                // Canonical concentric `popover::MENU` floating surface (`inset 2 + row 4 = 6 pt`);
                // the clip goes on the inner column so the outer floating shadow is never clipped.
                let popup_ime = s.browser().host.popup_focused().then(|| {
                    let (x, y, w, h) = s.browser().host.popup_ime_rect(zoom);
                    el().key("browser-ext-popup-ime")
                        .absolute(x, y)
                        .size(w, h)
                        .a11y_hidden()
                        .ime_cursor()
                });
                let card = ops.ext_popup_card(p, opencode_i18n::t!("settings.tab.extensions"))
                    .pin(Some(4.0), Some(8.0), None, None)
                    .padding(MENU.inset)
                    .child(col().clip_rounded(MENU.row_radius).child(surface).children(popup_ime));
                ops.wire_ext_popup_backdrop(
                    el().key("browser-ext-popup-backdrop").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)),
                    tab_id,
                )
                .child(card)
            });
            let comment_overlay = ops.comment_overlay(p, tab.id);
            // `embeds.View`: the page on the pane's base background, with top prompt/popup bars
            // above the page and any comment/note overlay, page modal, or extension popup overlaid.
            let page_stack = ops
                .wire_page_stack_layout(
                    col()
                        .key("browser-page-stack")
                        .grow(1.0)
                        .min_h(0.0)
                        .w_full(),
                )
                .child(
                    ops.page_surface(surface_id, tab.id, scale, zoom)
                        .description_static(opencode_i18n::t!("rune.a11y.browser.leave")),
                )
                .children(ext_popup)
                .children(comment_overlay)
                .children(modal);
            ops.wire_magnify(
                col()
                    .key("browser-viewport")
                    .grow(1.0)
                    .min_h(0.0)
                    .w_full()
                    .fill(p.bg_base)
                    .children(bars)
                    .child(page_stack),
                tab_id,
            )
        }
    })
}

fn with_browser_viewport_sync<H: BrowserSurfaceHost>(
    app: &mut H,
    sync: &mut dyn FnMut(&mut browser_pane::BrowserHost),
) {
    let pre_ver = app.browser_cell().1;
    sync(&mut app.browser_mut().host);
    let post_ver = app.browser_cell().1;
    super::poll_fast::absorb_viewport_bump(&*app, pre_ver, post_ver);
}

/// Updates `overlay` and `host` pane sizes via `browser_untracked` (`Cell`), taking
/// `browser_mut()` only when a changed finite positive size may re-clamp an open extension popup.
fn set_browser_pane_size(app: &mut dyn BrowserSurfaceHost, w: f32, h: f32) {
    let needs_bump = {
        let b = app.browser_untracked();
        b.overlay.set_pane_size(w, h);
        b.host.set_pane_size(w, h) && b.host.popup_tab_id().is_some()
    };
    if needs_bump {
        let _ = app.browser_mut();
    }
}

/// What failed, why, and what to do, in the app's language.
pub fn fault_text(fault: &Fault) -> String {
    use opencode_i18n::t;
    let mb = |b: &u64| b.div_ceil(1_000_000);
    match fault {
        Fault::NotPublished => t!("rune.browser.engine.fault.notPublished").to_owned(),
        Fault::Incompatible { expected, served } => t!("rune.browser.engine.fault.incompatible", expected = expected, served = served),
        Fault::Unreachable { host, why: Net::NotFound } => t!("rune.browser.engine.fault.offline", host = host),
        Fault::Unreachable { host, why: Net::Secure } => t!("rune.browser.engine.fault.secure", host = host),
        Fault::Unreachable { host, why: Net::Proxy } => t!("rune.browser.engine.fault.proxy", host = host),
        Fault::Unreachable { host, why: Net::Refused | Net::TimedOut | Net::Other } => t!("rune.browser.engine.fault.connect", host = host),
        Fault::Blocked { host, status } => t!("rune.browser.engine.fault.blocked", host = host, status = status),
        Fault::Server { host, status } => t!("rune.browser.engine.fault.server", host = host, status = status),
        Fault::Unexpected { host } => t!("rune.browser.engine.fault.unexpected", host = host),
        Fault::Interrupted { have, total } => t!("rune.browser.engine.fault.interrupted", have = mb(have), total = mb(total)),
        Fault::Corrupt => t!("rune.browser.engine.fault.corrupt").to_owned(),
        Fault::Untrusted(Distrust::Signer { file, signer }) => t!("rune.browser.engine.fault.signer", file = file, signer = signer),
        Fault::Untrusted(Distrust::Unsigned { file }) => t!("rune.browser.engine.fault.unsigned", file = file),
        Fault::Untrusted(Distrust::Rule) => t!("rune.browser.engine.fault.untrusted").to_owned(),
        Fault::NoSpace { need, free } => t!("rune.browser.engine.fault.noSpace", need = mb(need), free = mb(free)),
        Fault::DiskFull => t!("rune.browser.engine.fault.diskFull").to_owned(),
        Fault::NoMemory => t!("rune.browser.engine.fault.noMemory").to_owned(),
        Fault::Write(error) => t!("rune.browser.engine.fault.write", error = error),
        Fault::Dirs(error) => t!("rune.browser.engine.fault.dirs", error = error),
        Fault::Busy => t!("rune.browser.engine.fault.busy").to_owned(),
        Fault::Launch(error) => t!("rune.browser.engine.fault.launch", error = error),
        Fault::Prevented(error) => t!("rune.browser.engine.fault.prevented", error = error),
        Fault::Damaged(code) => t!("rune.browser.engine.fault.damaged", code = format!("{code:#x}")),
        Fault::Exited(Some(code)) => t!("rune.browser.engine.fault.exited", code = format!("{code:#x}")),
        Fault::Exited(None) | Fault::Stopped { .. } => t!("rune.browser.engine.fault.stopped").to_owned(),
        Fault::Hung => t!("rune.browser.engine.fault.hung").to_owned(),
        Fault::OutOfMemory => t!("rune.browser.engine.fault.outOfMemory").to_owned(),
    }
}

/// Element keys for the shared engine download/verify/pause progress card.
pub struct ProgressKeys {
    pub card: &'static str,
    pub mb: &'static str,
    pub track: &'static str,
    pub fill: &'static str,
}

/// Renders the shared engine download/verify/pause progress card when `status` is in progress.
pub fn engine_progress_card(
    p: &Pal,
    status: &EngineStatus,
    keys: ProgressKeys,
    footer: impl FnOnce() -> Option<El>,
) -> Option<El> {
    let (label, bytes, frac) = match status {
        EngineStatus::Downloading { downloaded_bytes, total_bytes } => {
            let frac = total_bytes
                .filter(|&t| t > 0)
                .map_or(0.25, |t| (*downloaded_bytes as f32 / t as f32).clamp(0.03, 1.0));
            (opencode_i18n::t!("rune.browser.engine.downloading"), Some((*downloaded_bytes, *total_bytes)), frac)
        }
        EngineStatus::Verifying => (opencode_i18n::t!("rune.browser.engine.verifying"), None, 1.0),
        EngineStatus::Paused(reason) => (reason.describe(), None, 0.25),
        _ => return None,
    };
    let bar_w = 240.0;
    let odometer = bytes.map(|(downloaded_bytes, total_bytes)| {
        let done_mb = (downloaded_bytes as f64 / 1_000_000.0).floor();
        let tot_mb = total_bytes.filter(|&t| t > 0).map(|t| (t as f64 / 1_000_000.0).round().max(1.0));
        let odo_label = match tot_mb {
            Some(tot) => format!("{done_mb:.0} / {tot:.0} MB"),
            None => format!("{done_mb:.0} MB"),
        };
        odometer_end(keys.mb, odo_label, done_mb, UI_MED, p.text)
    });
    Some(
        col()
            .key(keys.card)
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .center()
            .padding(28.0)
            .gap(10.0)
            .child(row().w(bar_w).center_y().child(text(label.to_owned()).font(UI_SMALL).color(p.muted).grow(1.0).shrink().min_w(0.0).truncate_fade()).children(odometer))
            .child(
                el().key(keys.track)
                    .w(bar_w)
                    .h(5.0)
                    .radius(2.5)
                    .clip_rounded(2.5)
                    .fill(p.layer3)
                    .child(el().key(keys.fill).w(bar_w * frac).h(5.0).radius(2.5).fill(p.icon).motion(Spring::new(0.25, 0.0))),
            )
            .children(footer()),
    )
}

/// This build has no browser engine for its platform: no address bar, nothing to download.
fn unsupported(p: &Pal, url: Option<El>, ext_btn: Option<El>) -> El {
    col()
        .key("browser-unsupported")
        .grow(1.0)
        .w_full()
        .center()
        .padding(28.0)
        .gap(8.0)
        .child(icon(&ic::GLOBE, 20.0).color(p.icon_muted))
        .child(text(opencode_i18n::t!("rune.browser.unsupported.title")).font(UI_MED).color(p.text).truncate_fade())
        .child(text(opencode_i18n::t!("rune.browser.unsupported.description")).font(UI_SMALL).color(p.muted).wrap().align(rune::Align::Center).max_w(320.0))
        .children(url.map(|u| u.mt(6.0)))
        .children(ext_btn.map(|b| b.mt(6.0)))
}
