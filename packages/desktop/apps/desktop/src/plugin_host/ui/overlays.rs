//! Plugin popovers, flyout menus, and modal dialogs drawn over the app shell.

use std::rc::Rc;

use opencode_ui::focus::FocusExt as _;
use rune::{El, Tx, col, el, text};
use rune_psychoscript::{Data, JsFn};
use session_view::palette::Elevate as _;

use super::surfaces::render;
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::services::map;
use crate::plugin_host::services::session::{UsageLookup, usage_lookup_for};
use crate::plugin_host::{Flyout, FlyoutEvent, LiveVm, Overlay, commands, requests, runtime::engine};

/// Evaluates a composer pill's `show(props)` inside the `psychoscript` split chunk, decoding
/// `ComposerPillView` and pinning each row's optional `run` callback when `capture_runs` is true.
pub(in crate::plugin_host) fn eval_composer_pill_impl(
    vm: &dyn LiveVm,
    show: &JsFn,
    session: &str,
    directory: &str,
    capture_runs: bool,
) -> Option<(opencode_plugin_spec::ComposerPillView, Vec<Option<JsFn>>)> {
    let script = engine::as_script(vm)?;
    script
        .eval_fn_with(
            show,
            |ctx| {
                let obj = ctx.new_object(2);
                let sid = ctx.new_str(session);
                let dir = ctx.new_str(directory);
                ctx.obj_set_str(obj, "sessionId", sid);
                ctx.obj_set_str(obj, "directory", dir);
                [obj]
            },
            |ctx, val| {
                if val.is_nullish() {
                    return None;
                }
                let data = Data::from_val(ctx, val);
                let view: opencode_plugin_spec::ComposerPillView =
                    opencode_plugin_runtime::js::decode_data(&data).ok()?;
                let mut runs = Vec::new();
                if capture_runs
                    && let Some(rows) = view.rows.as_ref().filter(|r| !r.is_empty())
                    && let Some(arr) = ctx.obj_get_str(val, "rows")
                    && let Some(len) = ctx.array_len(arr)
                {
                    let count = len.min(rows.len());
                    runs.reserve(count);
                    for idx in 0..count {
                        let run = ctx
                            .array_get(arr, idx)
                            .filter(|item| ctx.is_object(*item))
                            .and_then(|item| ctx.obj_get_str(item, "run"))
                            .filter(|v| !v.is_nullish())
                            .and_then(|v| JsFn::pin(ctx, v));
                        runs.push(run);
                    }
                }
                Some((view, runs))
            },
        )
        .ok()
        .flatten()
}

fn pill_rows_menu(
    p: &Pal,
    plugin: &Rc<str>,
    list_key: &str,
    rows: &[opencode_plugin_spec::ComposerPillRow],
    row_runs: &[Option<JsFn>],
) -> El {
    let look = crate::popover::Look { inset: 0.0, pad_l: 8.0, pad_r: 8.0, gap: 6.0, ..crate::popover::MENU }.for_pointer();
    let mut list = crate::popover::List::new("rows", look);
    for (idx, r) in rows.iter().enumerate() {
        let row_key = if r.id.is_empty() { format!("row-{idx}") } else { format!("row-{idx}-{}", r.id) };
        let run = row_runs.get(idx).and_then(Option::as_ref).cloned();
        let mut opt = crate::popover::Opt::new(row_key, r.label.clone()).role("menuitem");
        if let Some(icon_name) = &r.icon {
            let ink = super::slots::pill_tone_ink(p, r.tone);
            let glyph = rune::icon(crate::plugin_host::icons::resolve(plugin, icon_name), 14.0).color(ink);
            opt = opt.lead(el().size(16.0, 16.0).center().child(glyph));
        }
        if let Some(detail) = r.detail.as_deref().filter(|d| !d.is_empty()) {
            opt = opt.trailing(
                text(detail.to_owned())
                    .key("detail")
                    .font(crate::view::UI)
                    .color(p.muted)
                    .max_w(120.0)
                    .shrink()
                    .truncate(),
            );
        }
        let item = match run {
            Some(run) => {
                let pl_id = plugin.clone();
                crate::popover::option_tx::<App>(
                    p,
                    look,
                    opt,
                    |_, tx| tx.live_only(),
                    move |s: &mut App, tx: &mut Tx| {
                        requests::close_popover(s, tx);
                        let pi = s.plugins.running().find(|(_, pl)| pl.half.id == pl_id).map(|(pi, _)| pi);
                        if let Some(pi) = pi {
                            commands::spawn(s, pi, &run, &[], tx);
                        }
                    },
                )
                .hover(p.row_active)
                .hover_motion(crate::view::INSTANT, crate::view::INSTANT)
                .focus_default(p)
            }
            None => crate::popover::option_tx::<App>(p, look, opt.disabled(true), |_, tx| tx.live_only(), |_, _| {}),
        };
        list.row(item);
    }
    list.build(list_key, 270.0)
}

/// The open plugin popover and the scrim under it that closes it.
pub fn popover_view(app: &App, p: &Pal) -> Vec<El> {
    crate::plugin_host::runtime::engine::ready(app).map_or_else(Vec::new, |e| (e.popover_view)(app, p))
}

pub(in crate::plugin_host) fn popover_view_impl(app: &App, p: &Pal) -> Vec<El> {
    let (plugin, id, data) = match &app.plugins.overlay {
        Overlay::Closed => return Vec::new(),
        Overlay::Popover { plugin, id, data, .. } | Overlay::PillMenu { plugin, id, data, .. } => (plugin, id, data),
    };
    let Some((i, _)) = app.plugins.running().find(|(_, pl)| pl.half.id == *plugin) else {
        if matches!(&app.plugins.overlay, Overlay::PillMenu { .. }) {
            super::slots::request_pill_menu_reconcile(app);
        }
        return Vec::new();
    };
    let half = &app.plugins.list[i].half;
    let scrim = crate::popover::scrim::<App>("plugin-popover-scrim", requests::close_popover)
        .press_focuses_below()
        .on_secondary_press(|s: &mut App, _: rune::PointerPress, tx: &mut Tx| requests::close_popover(s, tx));
    let scrim = if crate::popup::PRESS_ON_DOWN { scrim.press_on_down() } else { scrim };
    if let Overlay::PillMenu { anchor, scope, .. } = &app.plugins.overlay {
        if !super::slots::pills::composer_scope_matches(app, scope) {
            return Vec::new();
        }
        let pill = half.contribs.borrow().composer_pills.iter().find(|c| c.spec.id == *id).map(|c| (c.key, c.f("renderMenu").cloned(), c.f("show").cloned()));
        let Some((key, menu, show)) = pill else {
            super::slots::request_pill_menu_reconcile(app);
            return Vec::new();
        };
        let pl = &app.plugins.list[i];
        let sid = scope.as_str();
        let dir = app.composer_pill_directory(sid);
        let cached = pl.adopted_script().and_then(|s| super::slots::cached_composer_pill(app, pl, s, key, sid, dir, menu.is_none(), || show)).map(|(_, v)| v);
        let Some(cached) = cached else {
            super::slots::request_pill_menu_reconcile(app);
            return Vec::new();
        };
        let name = cached.view.title.unwrap_or(cached.view.label);
        let (role, content) = match menu {
            Some(menu) => {
                let mut menu_data = data.clone();
                if let Data::Map(m) = &mut menu_data {
                    m.insert("directory".into(), Data::String(dir.to_owned()));
                }
                ("dialog", render(app, p, i, &["pill:", id.as_str()].concat(), &menu, menu_data))
            }
            None => {
                let Some(rows) = cached.view.rows.as_deref().filter(|r| !r.is_empty()) else {
                    super::slots::request_pill_menu_reconcile(app);
                    return Vec::new();
                };
                let list_key = if sid.is_empty() { ["plugin-pill-rows-", key].concat() } else { ["plugin-pill-rows-", sid, "-", key].concat() };
                ("menu", pill_rows_menu(p, plugin, &list_key, rows, &cached.row_runs))
            }
        };
        // For `renderMenu`, the host keeps only the frame; for `rows`, it renders a standard
        // popover menu. In both cases the view's title (else its label) names it (`plugin-pills.tsx`).
        let mut card = col()
            .key(if sid.is_empty() { ["plugin-pill-popover-", key].concat() } else { ["plugin-pill-popover-", sid, "-", key].concat() })
            .role(role)
            .label(name)
            .focusable(true)
            .tab_index(-1)
            .no_focus_ring()
            .focus_return(anchor.clone())
            .w(320.0)
            // `w-80 p-1` inside a 0.5 transparent border (`[data-composer-pill-panel]`).
            .padding(4.5)
            .radius(10.0)
            .fill(p.layer1)
            .elevate(p.floating)
            .on_press(|_: &mut App| {})
            .child(content);
        // Scoped to the bundled `goal` pill so third-party `renderMenu` popovers stay unaffected without expanding the plugin spec.
        if role == "dialog" && key == "goal.goal" {
            card = card.described_by("pill-summary");
        }
        return wrap_popover_modal(app, vec![scrim, crate::popover::place(&app.diag.knobs, card, anchor, rune::Side::Top, rune::Align::Start, 8.0)]);
    }
    let Overlay::Popover { anchor, point, offset, side, align, gap, flyout, .. } = &app.plugins.overlay else { return Vec::new() };
    let found = half.contribs.borrow().popovers.iter().find(|c| c.spec.id == *id).map(|c| (c.key, c.f("render").cloned()));
    let Some((key, Some(f))) = found else { return Vec::new() };
    // Match the wide header (`shell/view/header/plugins/context.rs`): only mark usage unmeasured
    // after a completed compaction with no newer measured step, without expanding the plugin spec.
    let data = if key == "context.usage" {
        let unmeasured = app
            .active_session_id()
            .and_then(|sid| app.session_untracked(sid))
            .filter(|info| !info.id.is_empty())
            .is_some_and(|info| {
                let t = rune::Tracked::untracked(&app.transcripts).get(info.id.as_str());
                matches!(usage_lookup_for(app, info, t), UsageLookup::Compacted)
            });
        map([("unmeasured", Data::Bool(unmeasured))])
    } else {
        data.clone()
    };
    let content = render(app, p, i, &["popover:", id.as_str()].concat(), &f, map([("data", data)]));
    let mut content = col().key(["plugin-popover-", key].concat()).on_background_press(|_: &mut App| {}).child(content);
    if key == "browser.site" {
        content = content.motion(rune::Spring::NONE).instant_changes();
    }
    let (dx, dy) = match side {
        rune::Side::Top | rune::Side::Bottom => (*offset, 0.0),
        rune::Side::Left | rune::Side::Right => (0.0, *offset),
    };
    let placed = if let Some([x, y]) = point {
        content
            .transition(crate::popover::motion::transition(&app.diag.knobs, *side, *align))
            .anchored_rect_fit([x + dx, y + dy, 0.0, 0.0], *side, *align, *gap)
            .anchored_round()
    } else if *offset != 0.0 {
        let shifted = col().ml(dx).mt(dy).child(content);
        crate::popover::place(&app.diag.knobs, col().key(["plugin-popover-wrap-", key].concat()).child(shifted), anchor, *side, *align, *gap)
    } else {
        crate::popover::place(&app.diag.knobs, content, anchor, *side, *align, *gap)
    };
    let mut out = vec![scrim, placed];
    out.extend(flyout_view(app, p, i, flyout));
    wrap_popover_modal(app, out)
}

/// Portals an imperative plugin popover into `POPOVERS` under a raised modal scope when another
/// Rune modal sits beneath `PLUGIN_TOP` and no `CHROME_POPUP` menu is open above the dialog,
/// preserving paint order, active-modal hit filtering, and `EscapeBand::POPOVER` dismissal order.
fn wrap_popover_modal(app: &App, out: Vec<El>) -> Vec<El> {
    if !crate::popup::modal_open_below_popup(app) || app.popup.is_open() {
        return out;
    }
    let modal = el().key("plugin-popover-modal").role("none")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .transition(rune::Transition::none())
        .escape_band(rune::EscapeBand::POPOVER)
        .modal_tx(false, requests::close_popover)
        .children(out)
        .raise();
    vec![el().key("plugin-popover-portal").role("none").absolute(0.0, 0.0).portal(crate::overlays::target::POPOVERS, modal)]
}

/// Popover submenu flyout (`session-service-flyout`, `translateY(row - 2)`), anchored 6 pt past
/// the row (2 pt card inset + 4 pt air gap) so adjacent `p.floating` outer rings never collide.
fn flyout_view(app: &App, p: &Pal, i: usize, flyout: &Flyout) -> Option<El> {
    let list = flyout.list()?;
    let half = &app.plugins.list[i].half;
    let (key, f) = half.contribs.borrow().popovers.iter().find(|c| c.spec.id == list.id).map(|c| (c.key, c.f("render").cloned()))?;
    let content = render(app, p, i, &["flyout:", &*list.id].concat(), &f?, map([("data", list.data.clone())]));
    // An anchored element keeps its anchor's top whatever its margin, so the list moves up inside it.
    let body = col()
        .mt(-2.0)
        // Where the list is, for the rows' safe triangle; drawing doesn't depend on it.
        .on_layout_tx(|s: &mut App, rect, tx: &mut Tx| {
            s.plugins.aim.list.set(Some(rect));
            tx.live_only();
        })
        // The pointer reached the list: the aim ends (`aim.cancelled`).
        .on_hover_change(|s: &mut App, inside: bool, tx: &mut Tx| {
            let aiming = matches!(&s.plugins.overlay, Overlay::Popover { flyout, .. } if matches!(**flyout, Flyout::Aiming { .. }));
            if !(inside && aiming) {
                return tx.live_only();
            }
            requests::step_flyout(s, None, FlyoutEvent::Settled, tx);
        })
        .child(content);
    Some(col().key(["plugin-flyout-", key].concat()).anchored(list.row.clone(), list.side, rune::Align::Start, 6.0).on_background_press(|_: &mut App| {}).child(body))
}

/// The open plugin dialog's card sized for `win`, without its modal scrim or focus trap (for
/// standalone story stages as well as [`dialog_view`]).
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub fn dialog_card(app: &App, p: &Pal, win: [f32; 2]) -> Option<(&'static str, El)> {
    dialog_card_at(app, p, win).map(|(key, card, _)| (key, card))
}

/// [`dialog_card`], and the top edge the card keeps when it's one that only grows downward (a
/// tall one: `dialog.css:163-170`).
fn dialog_card_at(app: &App, p: &Pal, win: [f32; 2]) -> Option<(&'static str, El, Option<f32>)> {
    use crate::widgets::{DialogSize, Fit};
    let open = app.plugins.dialog.as_ref()?;
    let (i, _) = app.plugins.running().find(|(_, pl)| pl.half.id == open.plugin)?;
    let found = app.plugins.list[i].half.contribs.borrow().dialogs.iter().find(|c| c.spec.id == open.id).map(|c| (c.key, c.spec.clone(), c.f("render").cloned()));
    let (key, spec, Some(f)) = found? else { return None };
    let size = match spec.size {
        Some(opencode_plugin_spec::DialogSize::Tall) => DialogSize::Tall,
        Some(opencode_plugin_spec::DialogSize::Large) => DialogSize::Large,
        Some(opencode_plugin_spec::DialogSize::XLarge) => DialogSize::XLarge,
        Some(opencode_plugin_spec::DialogSize::Fullscreen) => DialogSize::Fullscreen,
        _ => DialogSize::Normal,
    };
    // A tall one is `<Dialog size="tall" fit>` (`site-chooser.tsx:356`): as tall as its content up
    // to its size's height, on bg-base like the larger ones (`dialog.css:172-176`).
    let (fit, default_radius, fill) = match size {
        DialogSize::Normal => (Fit::Content, 6.0, p.layer1),
        DialogSize::Tall => (Fit::Content, 12.0, p.bg_base),
        DialogSize::Large | DialogSize::XLarge | DialogSize::Fullscreen => (Fit::Fixed, 12.0, p.bg_base),
    };
    let radius = spec.radius.map_or(default_radius, |r| r as f32);
    let content = render(app, p, i, &["dialog:", open.id.as_str()].concat(), &f, map([("data", open.data.clone())]));
    // The clip goes on a child: on the card it would clip the card's own shadow too.
    // A normal one's content scrolls past its height, as `DialogBody`'s `overflow-y-auto` box does
    // in `runtime/plugin/ui.tsx`; a large one's fills it.
    let inner = col().w_full().clip_rounded(radius);
    let inner = if fit == Fit::Fixed {
        inner.h_full().child(content)
    } else if size == DialogSize::Tall {
        // Its body doesn't scroll as a whole: at the size's height, what in it may shrink (its
        // list) gives way and scrolls by itself (`site-chooser.tsx:375-378`, `min-h-0`).
        inner.shrink().min_h(0.0).child(content)
    } else if spec.hide_scrollbar == Some(true) {
        inner.shrink().min_h(0.0).child(session_view::scroller::scroller(["plugin-dialog-scroll-", key].concat()).hidden(col().w_full().shrink().min_h(0.0), content))
    } else {
        inner.shrink().min_h(0.0).child(session_view::scroller::scroller(["plugin-dialog-scroll-", key].concat()).build::<App>(p, col().w_full().shrink().min_h(0.0), content))
    };
    let card = col()
        .key(["plugin-dialog-", key].concat())
        .role("dialog")
        .label(spec.title.clone().unwrap_or_default())
        .radius(radius)
        .fill(fill)
        .elevate(p.overlay)
        .transition(rune::Transition::none())
        .child(inner);
    let card = crate::widgets::sized(card, size, fit, win);
    Some((key, card, (size == DialogSize::Tall).then(|| size.top(win[1]))))
}

/// Which modal overlay layer the currently open plugin dialog belongs to (defaulting to
/// `DialogLayer::Elevated` when omitted on `DialogSpec`).
fn dialog_layer(app: &App) -> Option<opencode_plugin_spec::DialogLayer> {
    let open = app.plugins.dialog.as_ref()?;
    let (i, _) = app.plugins.running().find(|(_, pl)| pl.half.id == open.plugin)?;
    let layer = app.plugins.list[i]
        .half
        .contribs
        .borrow()
        .dialogs
        .iter()
        .find(|c| c.spec.id == open.id)?
        .spec
        .layer
        .unwrap_or(opencode_plugin_spec::DialogLayer::Elevated);
    Some(layer)
}

/// The open plugin dialog over a scrim, as the app's own dialogs sit: in Desktop's dialog frame
/// at the plugin's size preset (`runtime/plugin/ui.tsx` `Dialog`): a normal one as tall as its
/// content (`<Dialog fit>`), a tall one as tall as its content up to its size's height with its top
/// edge kept, a large or x-large one its size's height, each of those on bg-base with 12 pt corners.
/// Esc or a press outside closes it and runs its `onDismiss`.
fn dialog_view(app: &App, p: &Pal, cx: &rune::Cx<App>) -> Vec<El> {
    let Some((key, card, top)) = dialog_card_at(app, p, crate::widgets::dialog_window(cx, app.effective_zoom())) else { return Vec::new() };
    let card = card.modal_tx(true, requests::dismiss_dialog);
    crate::widgets::modal(&["plugin-dialog-modal-", key].concat(), p, card, top)
}

/// Renders the open plugin dialog only when its declared [`opencode_plugin_spec::DialogLayer`]
/// matches `target`.
pub fn dialog_view_in(app: &App, p: &Pal, cx: &rune::Cx<App>, target: opencode_plugin_spec::DialogLayer) -> Vec<El> {
    crate::plugin_host::runtime::engine::ready(app).map_or_else(Vec::new, |e| (e.dialog_view_in)(app, p, cx, target))
}

pub(in crate::plugin_host) fn dialog_view_in_impl(app: &App, p: &Pal, cx: &rune::Cx<App>, target: opencode_plugin_spec::DialogLayer) -> Vec<El> {
    if dialog_layer(app) != Some(target) {
        return Vec::new();
    }
    dialog_view(app, p, cx)
}

// `--scene plugin-dialog`: the updater's beta notes dialog with 30 notes, as its `Dialog:Open`
// leaves it; past the normal height its content scrolls.
#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("plugin-dialog", |s| {
        let note = |i: usize| serde_json::json!({ "sha": format!("{i:07}"), "type": "feat", "summary": format!("Change number {i} to the app, described in a sentence long enough to wrap") });
        let notes = serde_json::json!({ "notes": { "added": (1..=20).map(note).collect::<Vec<_>>(), "fixed": (21..=30).map(note).collect::<Vec<_>>(), "total": 30, "more": false }, "previous": "1.0.0" });
        s.plugins.dialog = Some(crate::plugin_host::OpenDialog { plugin: "updater".into(), id: "beta".into(), data: crate::plugin_host::services::json_to_data(&notes) });
    }),
]);
