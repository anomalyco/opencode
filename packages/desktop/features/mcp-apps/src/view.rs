//! Rune UI elements for inline and side-panel MCP App views (parity with
//! `packages/session-ui/src/tools/mcp-app-view.tsx` and `message-part.css:785-855`).

use std::rc::Rc;

use browser_pane::{BrowserHost, ENGINE_DOWNLOAD_MB, EngineStatus};
use opencode_i18n::t;
use opencode_kit::model::ToolStatus;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{UI, UI_MED};
use opencode_ui::widgets::button;
use rune::{Align, El, Icon, Tx, col, icon, row, text};
#[allow(deprecated)]
use rune_kit::ButtonSize;
use rune_kit::{Button, ButtonVariant, Loader};
use rune_theme_opencode::icons as ic;

use super::host::{EngineProgressKeys, McpAppsHost};
use super::machine::{Placement, ReadyView, ViewPhase};
use super::panel;
use super::protocol::{MCP_APP_INITIAL_HEIGHT, MCP_APP_MAX_HEIGHT, extract_views, tab_id};
use super::state::{
    INLINE_SURFACE_PREFIX, McpAppEntry, PANEL_SURFACE_PREFIX, PendingEnsure, ViewKey, retry_view,
};

/// The side panel button under an inline view, and the space above it: a reply's copy button's size.
const ACTION_SIZE: f32 = 24.0;
const ACTION_GLYPH: f32 = 16.0;
const ACTION_GAP: f32 = 4.0;
/// Space under the button, so it reads as part of the view above it and not the next one.
const ACTION_PAD: f32 = 10.0;
/// Space between the card's edge and a view that wants a border.
const FRAME_PAD: f32 = 8.0;

const PROGRESS_KEYS: EngineProgressKeys = EngineProgressKeys {
    card: "mcp-app-engine-installing",
    mb: "mcp-app-engine-dl-mb",
    track: "mcp-app-engine-dl-track",
    fill: "mcp-app-engine-dl-fill",
};

fn read_browser_host<H: McpAppsHost>(host: &H) -> &BrowserHost {
    host.browser_host_untracked()
}

fn mut_browser_host<H: McpAppsHost>(host: &mut H) -> &mut BrowserHost {
    host.browser_host_mut()
}

fn focus_mcp_tab<H: McpAppsHost>(host: &mut H, tid: u64) {
    // `pressed` runs on `on_drag(Phase::Down)`, including middle-click and touch-down where Rune
    // does not move keyboard focus, so only `on_surface_focus(..., true)` latches `focused_tab`
    // and blurs unconditionally.
    if host.mcp_apps_untracked().focused_tab == Some(tid) {
        host.blur_composer_and_plugin_fields();
    }
    host.browser_host_mut().focus_embed_tab(tid);
}

#[allow(deprecated)]
fn small_ghost(
    p: &Pal,
    key: String,
    label: &str,
    glyph: Option<&'static Icon>,
) -> rune_kit::Button {
    let mut btn = button(label, ButtonVariant::Ghost).size(ButtonSize::Small);
    if let Some(g) = glyph {
        btn = btn.leading_with(move |ink| icon(g, 14.0).color(ink));
    }
    let _ = (p, key);
    btn
}

type KeyAction = fn(&mut dyn McpAppsHost, &ViewKey, &mut Tx);

struct SurfaceSpec {
    key: String,
    surface_id: u64,
    tid: u64,
    scale: f32,
    zoom: f32,
    capture_wheel: bool,
}

trait ViewOps {
    fn wire_inline_lifecycle(&self, wrap: El, key: &ViewKey, mount_gen: u64) -> El;
    fn wire_key_action(&self, btn: Button, key: ViewKey, action: KeyAction) -> Button;
    fn wire_el_action(&self, el: El, key: ViewKey, action: KeyAction) -> El;
    fn wire_install(&self, btn: Button) -> Button;
    fn surface(&self, browser: &BrowserHost, spec: SurfaceSpec) -> El;
}

const _: Option<&dyn ViewOps> = None;

#[inline(never)]
fn on_inline_layout(s: &mut dyn McpAppsHost, key: &ViewKey, mount_gen: u64, size: [f32; 2], tx: &mut Tx) {
    let visible = size[0] > 0.5 && size[1] > 0.5;
    let changed = if let Some(st) = s.try_mcp_apps_untracked() {
        let mut set = st.mounted_inline.borrow_mut();
        if visible {
            set.insert(key.clone(), mount_gen) != Some(mount_gen)
        } else {
            set.remove(key).is_some()
        }
    } else {
        false
    };
    if changed {
        s.sync_visible_browser_tabs();
        if visible {
            tx.instant();
            return;
        }
    }
    tx.live_only();
}

#[inline(never)]
fn on_inline_unmount(s: &mut dyn McpAppsHost, key: &ViewKey, mount_gen: u64, tx: &mut Tx) {
    let removed = s.try_mcp_apps_untracked().is_some_and(|st| {
        let mut set = st.mounted_inline.borrow_mut();
        if set.get(key) == Some(&mount_gen) {
            set.remove(key);
            true
        } else {
            false
        }
    });
    if removed {
        s.sync_visible_browser_tabs();
    }
    tx.live_only();
}

#[inline(never)]
fn on_surface_focus(s: &mut dyn McpAppsHost, tid: u64, focused: bool) {
    if focused {
        s.blur_composer_and_plugin_fields();
        s.mcp_apps_mut().focused_tab = Some(tid);
    } else if s.mcp_apps_untracked().focused_tab == Some(tid) {
        s.mcp_apps_mut().focused_tab = None;
    }
}

impl<H: McpAppsHost + 'static> ViewOps for H {
    fn wire_inline_lifecycle(&self, wrap: El, key: &ViewKey, mount_gen: u64) -> El {
        let mount_key = key.clone();
        let unmount_key = key.clone();
        wrap.on_layout_tx(move |s: &mut H, [_, _, w, h], tx| {
            on_inline_layout(s, &mount_key, mount_gen, [w, h], tx);
        })
        .on_unmount(move |s: &mut H, tx| {
            on_inline_unmount(s, &unmount_key, mount_gen, tx);
        })
    }

    fn wire_key_action(&self, btn: Button, key: ViewKey, action: KeyAction) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| action(s, &key, tx))
    }

    fn wire_el_action(&self, el: El, key: ViewKey, action: KeyAction) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| action(s, &key, tx))
    }

    fn wire_install(&self, btn: Button) -> Button {
        btn.on_press(|s: &mut H| s.start_browser_install())
    }

    fn surface(&self, browser: &BrowserHost, spec: SurfaceSpec) -> El {
        let tid = spec.tid;
        browser
            .surface_el_with_read_and_wheel(
                spec.key,
                spec.surface_id,
                tid,
                spec.scale,
                spec.zoom,
                read_browser_host::<H>,
                mut_browser_host::<H>,
                focus_mcp_tab::<H>,
                spec.capture_wheel,
            )
            .chain_on_focus_change(move |s: &mut H, focused: bool, _| {
                on_surface_focus(s, tid, focused);
            })
    }
}

/// Renders all MCP App views attached to `call` under its timeline row or group.
pub fn render_inline<H: McpAppsHost + 'static>(
    host: &H,
    p: &Pal,
    session: &str,
    call: &session_view::tools::Call<'_>,
) -> Option<El> {
    render_inline_inner(host, host, p, session, call)
}

#[inline(never)]
fn render_inline_inner(
    host: &dyn McpAppsHost,
    ops: &dyn ViewOps,
    p: &Pal,
    session: &str,
    call: &session_view::tools::Call<'_>,
) -> Option<El> {
    if !call.summary().has_mcp_app()
        || (call.name != "execute" && *call.status != ToolStatus::Completed)
    {
        return None;
    }
    let slot = host.try_mcp_apps_untracked()?;
    let views = slot.cached_views(call);
    if views.is_empty() {
        return None;
    }
    let active = host.active_server();
    let mut items = Vec::with_capacity(views.len());
    for extracted in views.iter() {
        let tid = tab_id(call.id, extracted.index);
        let key = ViewKey::new(active.clone(), session.to_owned(), tid);
        if let Some(entry) = slot.entries.get(&key) {
            if entry.placement == Placement::SidePanel {
                items.push(render_moved(ops, p, &key, &entry.call.server));
            } else {
                items.push(render_card_inner(host, ops, p, &key, entry, false));
            }
        } else {
            slot.queue_ensure(PendingEnsure {
                key: key.clone(),
                call: Rc::clone(&extracted.call),
                input: Rc::clone(&extracted.input),
            });
            items.push(
                col()
                    .key(["mcp-app-", key.tab_id.as_str()].concat())
                    .w_full()
                    .pt(8.0)
                    .child(render_loading(host, p, &key.tab_id)),
            );
        }
    }
    Some(
        col()
            .key(["mcp-apps-", call.id].concat())
            .w_full()
            .children(items),
    )
}

/// Renders one MCP App card either inline in the timeline (`fill = false`) or filling a side-panel
/// tab (`fill = true`).
pub fn render_card<H: McpAppsHost + 'static>(
    host: &H,
    p: &Pal,
    key: &ViewKey,
    entry: &McpAppEntry,
    fill: bool,
) -> El {
    render_card_inner(host, host, p, key, entry, fill)
}

#[inline(never)]
fn render_card_inner(
    host: &dyn McpAppsHost,
    ops: &dyn ViewOps,
    p: &Pal,
    key: &ViewKey,
    entry: &McpAppEntry,
    fill: bool,
) -> El {
    let mut wrap = col()
        .key(
            [
                "mcp-app-",
                if fill { "panel-" } else { "" },
                key.tab_id.as_str(),
            ]
            .concat(),
        )
        .w_full()
        .min_w(0.0);
    if fill {
        wrap = wrap.grow(1.0).min_h(0.0);
    } else {
        wrap = ops.wire_inline_lifecycle(wrap.pt(8.0), key, entry.mount_gen);
    }

    match &entry.phase {
        ViewPhase::Loading { .. } => wrap.child(render_loading(host, p, &key.tab_id)),
        ViewPhase::Failed { message, .. } => {
            wrap.child(render_failed(ops, p, key, &entry.call.server, message))
        }
        ViewPhase::Ready(ready) => {
            let frame = render_frame(host, ops, p, key, ready, fill);
            if fill {
                wrap.child(frame)
            } else {
                let label = t!("rune.mcpApp.move");
                let move_btn = row()
                    .key(["mcp-app-move-", key.tab_id.as_str()].concat())
                    .role("button")
                    .label(label)
                    .help(label)
                    .help_above()
                    .size(ACTION_SIZE, ACTION_SIZE)
                    .radius(4.0)
                    .center()
                    .hover(p.hover)
                    .press(p.pressed)
                    .focus_default(p)
                    .child(icon(&ic::LAYOUT_RIGHT, ACTION_GLYPH).color(p.icon_muted));
                let card = if ready.document.border {
                    col()
                        .key(["mcp-app-card-", key.tab_id.as_str()].concat())
                        .w_full()
                        .min_w(0.0)
                        .padding(FRAME_PAD)
                        .radius(12.0)
                        .fill(p.bg_base)
                        .border(0.5, p.border)
                        .child(frame)
                } else {
                    frame
                };
                wrap.child(card).child(
                    row()
                        .key(["mcp-app-bar-", key.tab_id.as_str()].concat())
                        .w_full()
                        .mt(ACTION_GAP)
                        .pb(ACTION_PAD)
                        // The glyph, not its hover box, lines up with the text around it.
                        .ml((ACTION_GLYPH - ACTION_SIZE) / 2.0)
                        .child(ops.wire_el_action(move_btn, key.clone(), panel::move_to_panel)),
                )
            }
        }
    }
}

#[inline(never)]
fn render_frame(
    host: &dyn McpAppsHost,
    ops: &dyn ViewOps,
    p: &Pal,
    key: &ViewKey,
    ready: &ReadyView,
    fill: bool,
) -> El {
    let status = if host.use_mock_browser() {
        EngineStatus::Ready
    } else {
        host.browser_host_untracked().status()
    };
    let mut box_el = col()
        .key(
            [
                "mcp-app-frame-",
                if fill { "panel-" } else { "" },
                key.tab_id.as_str(),
            ]
            .concat(),
        )
        .w_full()
        .min_w(0.0)
        .radius(6.0)
        .clip_rounded(6.0)
        .fill(p.bg_base);
    if fill {
        box_el = box_el.grow(1.0).min_h(0.0);
    } else {
        // The page's viewport is in window points (browser pages ignore the app's zoom), so the
        // CSS px height the view reports covers `height / zoom` layout points.
        box_el = box_el.h(ready.height / host.zoom());
    }
    // Inline, the card around the view draws the border.
    if fill && ready.document.border {
        box_el = box_el.border(0.5, p.border);
    }

    if let Some(card) = host.engine_progress_card(p, &status, PROGRESS_KEYS) {
        return box_el.child(card);
    }
    match status {
        EngineStatus::Unsupported => box_el.child(engine_card(
            p,
            &key.tab_id,
            &ic::GLOBE,
            t!("rune.browser.unsupported.description"),
            None,
        )),
        EngineStatus::NotInstalled => {
            let dl_key = ["mcp-app-dl-", key.tab_id.as_str()].concat();
            let dl_btn = ops
                .wire_install(button(
                    t!("rune.browser.engine.download"),
                    ButtonVariant::Contrast,
                ))
                .build(&kit(p))
                .key(dl_key)
                .focus_default(p);
            let hint = t!(
                "rune.browser.engine.needsDownload",
                size = ENGINE_DOWNLOAD_MB
            );
            box_el.child(engine_card(p, &key.tab_id, &ic::GLOBE, &hint, Some(dl_btn)))
        }
        EngineStatus::Downloading { .. } | EngineStatus::Verifying | EngineStatus::Paused(_) => {
            unreachable!()
        }
        EngineStatus::Failed(failure) => {
            let retry_btn = failure.fault.retryable().then(|| {
                let rk = ["mcp-app-retry-eng-", key.tab_id.as_str()].concat();
                ops.wire_install(button(
                    t!("rune.browser.engine.retryDownload"),
                    ButtonVariant::Contrast,
                ))
                .build(&kit(p))
                .key(rk)
                .focus_default(p)
            });
            let detail = host.engine_fault_text(&failure.fault);
            box_el.child(engine_card(
                p,
                &key.tab_id,
                &ic::WARNING,
                &detail,
                retry_btn,
            ))
        }
        EngineStatus::Unchecked
        | EngineStatus::Installed
        | EngineStatus::Connecting
        | EngineStatus::Ready => {
            let browser = host.browser_host_untracked();
            if let Some(tid) = ready.tab.tab_id()
                && browser.tab(tid).is_some()
            {
                let panel_sc = host.panel_scale_untracked();
                let scale = if fill && panel_sc > 1.001 {
                    panel_sc
                } else {
                    host.view_scale()
                };
                let zoom = host.zoom();
                let kind = if fill { 4 } else { 3 };
                let surface_id =
                    host.surface_instance_id(kind, panel::PLUGIN, &key.session, Some(&key.tab_id));
                let capture_wheel = fill || ready.height >= MCP_APP_MAX_HEIGHT;
                let prefix = if fill { PANEL_SURFACE_PREFIX } else { INLINE_SURFACE_PREFIX };
                let surf_key = [prefix, key.tab_id.as_str()].concat();
                let surf = ops.surface(
                    browser,
                    SurfaceSpec {
                        key: surf_key,
                        surface_id,
                        tid,
                        scale: scale / zoom,
                        zoom,
                        capture_wheel,
                    },
                );
                return box_el.child(surf);
            }
            box_el
                .center()
                .child(Loader::new().size(18.0).build(&kit(p)))
        }
    }
}

fn engine_card(p: &Pal, id: &str, glyph: &'static Icon, message: &str, action: Option<El>) -> El {
    col()
        .key(["mcp-app-eng-", id].concat())
        .grow(1.0)
        .w_full()
        .min_h(MCP_APP_INITIAL_HEIGHT.min(120.0))
        .padding(16.0)
        .gap(8.0)
        .center()
        .child(icon(glyph, 20.0).color(p.muted))
        .child(
            text(message.to_owned())
                .font(UI_MED)
                .color(p.muted)
                .align(Align::Center)
                .wrap(),
        )
        .children(action)
}

fn render_loading(host: &dyn McpAppsHost, p: &Pal, id: &str) -> El {
    row()
        .key(["mcp-app-loading-", id].concat())
        .min_h(24.0)
        .center_y()
        .child(host.loading_shimmer(p, t!("rune.mcpApp.loading"), UI))
}

#[inline(never)]
fn render_failed(
    ops: &dyn ViewOps,
    p: &Pal,
    key: &ViewKey,
    server: &str,
    message: &str,
) -> El {
    let btn_key = ["mcp-app-retry-", key.tab_id.as_str()].concat();
    let retry_btn = ops
        .wire_key_action(
            small_ghost(p, btn_key.clone(), t!("rune.mcpApp.retry"), None),
            key.clone(),
            retry_view,
        )
        .build(&kit(p))
        .key(btn_key)
        .focus_default(p);
    // The reason goes on its own line below: beside the title and Retry it was squeezed into a narrow column.
    col()
        .key(["mcp-app-failed-", key.tab_id.as_str()].concat())
        .w_full()
        .min_w(0.0)
        .role("status")
        .child(
            row()
                .w_full()
                .min_h(24.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(t!("rune.mcpApp.failed", server = server))
                        .font(UI)
                        .color(p.muted)
                        .wrap()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(retry_btn),
        )
        .children((!message.is_empty()).then(|| {
            text(message.to_owned())
                .font(UI)
                .color(p.faint)
                .wrap()
                .w_full()
        }))
}

#[inline(never)]
fn render_moved(ops: &dyn ViewOps, p: &Pal, key: &ViewKey, server: &str) -> El {
    let show_btn_key = ["mcp-app-show-", key.tab_id.as_str()].concat();
    let ret_btn_key = ["mcp-app-return-", key.tab_id.as_str()].concat();
    let show_btn = ops
        .wire_key_action(
            small_ghost(p, show_btn_key.clone(), t!("rune.mcpApp.show"), None),
            key.clone(),
            panel::show_in_panel,
        )
        .build(&kit(p))
        .key(show_btn_key)
        .focus_default(p);
    let ret_btn = ops
        .wire_key_action(
            small_ghost(
                p,
                ret_btn_key.clone(),
                t!("rune.mcpApp.return"),
                Some(&ic::OUTLINE_UNDO),
            ),
            key.clone(),
            panel::return_to_timeline,
        )
        .build(&kit(p))
        .key(ret_btn_key)
        .focus_default(p);
    row()
        .key(["mcp-app-moved-", key.tab_id.as_str()].concat())
        .w_full()
        .mt(8.0)
        .py(6.0)
        .pl(10.0)
        .pr(6.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .border(0.5, p.border)
        .child(icon(&ic::LAYOUT_RIGHT, 14.0).color(p.muted))
        .child(
            text(t!("rune.mcpApp.moved", server = server))
                .font(UI)
                .color(p.muted)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(show_btn)
        .child(ret_btn)
}

/// Estimated vertical height of the inline MCP App views attached to `call` for virtualized row
/// height estimation.
pub fn estimate_height(
    host: &dyn McpAppsHost,
    session: &str,
    call: &session_view::tools::Call<'_>,
) -> f32 {
    if !call.summary().has_mcp_app()
        || (call.name != "execute" && *call.status != ToolStatus::Completed)
    {
        return 0.0;
    }
    let slot = host.try_mcp_apps_untracked();
    let views = match slot {
        Some(s) => s.cached_views(call),
        None => Rc::from(extract_views(call.name, call.status, call.payload)),
    };
    if views.is_empty() {
        return 0.0;
    }
    let active = host.active_server();
    let mut total = 0.0;
    for extracted in views.iter() {
        let tid = tab_id(call.id, extracted.index);
        let key = ViewKey::new(active.clone(), session.to_owned(), tid);
        let h = match slot.and_then(|s| s.entries.get(&key)) {
            Some(entry) if entry.placement == Placement::SidePanel => 44.0,
            Some(entry) => match &entry.phase {
                ViewPhase::Ready(r) => {
                    let pad = if r.document.border { 2.0 * FRAME_PAD } else { 0.0 };
                    8.0 + r.height / host.zoom() + pad + ACTION_GAP + ACTION_SIZE + ACTION_PAD
                }
                // The failure's reason takes a line of its own below the title.
                ViewPhase::Failed { message, .. } if !message.is_empty() => 32.0 + 16.0,
                ViewPhase::Loading { .. } | ViewPhase::Failed { .. } => 32.0,
            },
            None => 32.0,
        };
        total += h;
    }
    total
}
