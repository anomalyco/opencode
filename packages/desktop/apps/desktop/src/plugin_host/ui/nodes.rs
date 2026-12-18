//! Desktop-specific contract `ui.*` host nodes (`shimmer`, `switch`, `field`, `pill`,
//! `settingsRow`, `settingsList`, `flyoutRow`, `dialogHeader`, `markdown`, `genUi`, `image`,
//! `video`). `App`-independent UI primitives live in `opencode_plugin_runtime::ui_nodes`.

pub(in crate::plugin_host) mod field;
mod markdown;

pub(crate) use self::field::{filter_candidates_impl, filter_open_review_impl, filter_set_highlight_impl};

use opencode_plugin_runtime::ui_nodes::{self, named_icon, text_style};
use opencode_ui::popup::MenuButton as _;
use rune::{El, TextStyle, Tx, el, row, text};
use rune_psychoscript::{Data, HostNode, NodeArgs};

use crate::App;
use crate::palette::{Pal, kit, pal};
use crate::plugin_host::{FlyoutEvent, cx, flyout, native, requests, services};

pub fn all() -> Vec<HostNode> {
    let mut all = ui_nodes::base_nodes::<App>(
        |id| cx::with_app(|app| crate::keymap::command_chord(app, id)).flatten(),
        |command| cx::with_app(|app| catalog_command_chord(app, command)).flatten(),
    );
    all.extend([
        ui_nodes::node_fn("image", services::images::node),
        ui_nodes::node_fn("video", services::video::video_node),
        ui_nodes::node_fn("surface", super::surface::node),
        ui_nodes::node_fn("canvas", super::canvas::node),
        ui_nodes::node_fn("shader", super::shader::node),
        ui_nodes::node_fn("chart", super::widgets::chart),
        ui_nodes::node_fn("shimmer", shimmer),
        ui_nodes::node_fn("switch", switch),
        ui_nodes::node_fn("select", select),
        ui_nodes::node_fn("field", field::field),
        ui_nodes::node_fn("pill", pill),
        ui_nodes::node_fn("settingsRow", settings_row),
        ui_nodes::node_fn("settingsList", settings_list),
        ui_nodes::node_fn("flyoutRow", flyout_row),
        ui_nodes::node_fn("dialogHeader", dialog_header),
        ui_nodes::node_fn("tooltip", super::tooltip::node),
        ui_nodes::node_fn("dragItem", super::dnd::drag_item),
        ui_nodes::node_fn("dropZone", super::dnd::drop_zone),
        ui_nodes::node_fn("splitPane", super::split_pane::node),
        ui_nodes::node_fn("code", super::code_node::node),
        ui_nodes::node_fn("markdown", markdown::markdown),
        ui_nodes::node_fn("genUi", gen_ui),
    ]);
    all.extend(native::nodes());
    #[cfg(feature = "office")]
    all.extend(super::office_nodes::all());
    all
}

/// Resolves the default non-keymap chord of the first entry with id `command` in `App::catalog()`
/// without building, interning, sorting, or evaluating flags for the full catalog; only the
/// matched keybind string (or a lower-`order` override of the same id) is parsed, which allocates
/// a short chord `Vec` inside Rune.
fn catalog_command_chord(app: &App, command: &str) -> Option<rune::Chord> {
    let mut best = app.kernel.commands.get(command).map(|entry| {
        let chord = if entry.bind_id.and_then(crate::keymap::Bind::by_id).is_some() {
            None
        } else {
            entry.chord()
        };
        (i64::from(entry.order), chord)
    });
    #[cfg(target_arch = "wasm32")]
    let mut seen_plugin = false;
    for (_, p) in app.plugins.listed() {
        for c in &p.half.contribs.borrow().commands {
            if c.key != command {
                continue;
            }
            #[cfg(target_arch = "wasm32")]
            {
                seen_plugin = true;
            }
            let order = c.spec.order.unwrap_or(i64::MAX);
            if best.is_none_or(|(best_order, _)| order < best_order) {
                let chord = c
                    .spec
                    .bind
                    .as_deref()
                    .and_then(|b| b.parse::<rune::Keybind>().ok())
                    .and_then(|k| k.chords().first().copied());
                best = Some((order, chord));
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    if !seen_plugin
        && let Some((order, chord)) = crate::plugin_host::runtime::psbc_web::loading_command_chord(app, command)
        && best.is_none_or(|(best_order, _)| order < best_order)
    {
        best = Some((order, chord));
    }
    best.and_then(|(_, chord)| chord)
}

/// `ui.genUi`: a ```` ```ui ```` outline as parts (`rune_parts`). In a reply's code block it is
/// the timeline's own view of that block, with Find's marks, selection and the reply's width;
/// anywhere else it parses `source` itself at the content width.
fn gen_ui(a: &mut NodeArgs) -> Result<El, String> {
    if let Some(native) = super::surfaces::take_native() {
        return Ok(native);
    }
    let width = a.number("w").map_or_else(session_view::style::content_w, |w| w as f32);
    Ok(session_view::genui::standalone::<App>(&p(a), a.string("source").unwrap_or_default(), width, a.flag("streaming")).unwrap_or_else(el))
}

fn p(a: &NodeArgs) -> Pal {
    *pal(a.dark())
}

fn shimmer(a: &mut NodeArgs) -> Result<El, String> {
    let words = a.content().unwrap_or_default().to_owned();
    let font = text_style(a, TextStyle::new(13.0, 440.0));
    let pal = p(a);
    cx::with_app(|app| session_view::working::shimmer(app, &pal, &words, font)).ok_or_else(|| "ui.shimmer draws only in a render".into())
}

/// Desktop's `Select` dropdown control (`packages/ui/src/forms/select/select.css:22-45`,
/// contract 1.12): renders `rune_kit::Select` and opens a `Menu::picker` anchored to its trigger.
fn select(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let key = a.string("key").unwrap_or("select").to_owned();
    let label = a.string("label").unwrap_or_default().to_owned();
    let current = a.string("value").unwrap_or_default().to_owned();
    let placeholder = a.string("placeholder").unwrap_or_default().to_owned();
    let disabled = a.flag("disabled");
    let options: Vec<(String, String)> = match a.data("options") {
        Some(Data::List(items)) => items
            .iter()
            .filter_map(|item| {
                let value = item.get("value").as_str()?.to_owned();
                let title = item.get("label").as_str().unwrap_or(&value).to_owned();
                Some((value, title))
            })
            .collect(),
        _ => Vec::new(),
    };
    let shown = options
        .iter()
        .find(|(v, _)| *v == current)
        .map(|(_, l)| l.clone())
        .unwrap_or_else(|| placeholder.clone());
    let anchor = format!("{key}-trigger");
    let open = cx::with_app(|app| app.popup.open_at(&anchor)).unwrap_or(false);
    let mut trigger = rune_kit::Select::new(key, &[shown.as_str()])
        .current((!shown.is_empty()).then_some(shown.as_str()))
        .label(label.clone())
        .open(open)
        .trigger(&kit(&pal));
    if disabled {
        return Ok(opencode_ui::widgets::not_allowed(trigger.disabled(true).layer_opacity(0.5), true));
    }
    let on_change = a.press_later("onChange");
    trigger = trigger.menu_button(anchor.clone(), move |s: &mut App, tx: &mut Tx| {
        let menu = crate::popup::Menu::picker(label.clone(), options.clone(), &current)
            .align(rune::Align::Start)
            .min_width(160.0)
            .gap(6.0);
        let on_change = on_change.clone();
        crate::popup::open(s, menu, anchor.clone(), tx, move |s: &mut App, picked, tx| {
            if let Some(id) = picked {
                tx.instant();
                if let Some(cb) = &on_change {
                    cb.run(s, tx, vec![("value", Data::String(id.to_owned()))]);
                }
            }
        });
    });
    Ok(trigger)
}

fn switch(a: &mut NodeArgs) -> Result<El, String> {
    let checked = a.flag("checked");
    let key = a.string("key").unwrap_or("switch").to_owned();
    let s = crate::settings::switch(&p(a), &key, checked);
    if a.flag("disabled") {
        return Ok(s.disabled(true).layer_opacity(0.5).hit().cursor(rune::Cursor::NotAllowed));
    }
    Ok(a.on_press_with(s, "onChange", vec![("checked", Data::Bool(!checked))]))
}


fn pill(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let words = a.string("text").unwrap_or_default().to_owned();
    let key = a.string("key").unwrap_or("pill").to_owned();
    let mut chip = cx::with_app(|app| crate::subagents::chip(app, &pal, &key, words.clone(), a.flag("pressed")))
        .ok_or("ui.pill draws only in a render")?
        .shrink()
        .min_w(0.0);
    if let Some(name) = a.string("icon") {
        let ink = match a.string("tone") {
            Some(t @ ("success" | "warning" | "danger")) => session_view::palette::token(pal.dark, &format!("state-fg-{t}")).unwrap_or(pal.icon_muted),
            Some("accent") => pal.v2.icon_accent,
            _ => pal.icon_muted,
        };
        let glyph = rune::icon(named_icon(name), 14.0).color(ink);
        chip = chip.pl(8.0).gap(6.0).child(el().size(16.0, 16.0).center().child(glyph));
    }
    chip = chip.child(text(words).font(crate::view::UI).color(pal.text).truncate().max_w(260.0).shrink().min_w(0.0));
    Ok(a.on_press(chip, "onPress"))
}

fn settings_row(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let id = a.string("id").unwrap_or_default().to_owned();
    let control = if a.children.is_empty() { el() } else { a.children.remove(0) };
    let title = a.string("title").unwrap_or_default();
    let description = a.string("description").unwrap_or_default();
    let tabular = id == "settings-check-updates"
        && cx::rendering().as_deref() == Some("updater")
        && cx::with_app(|app| crate::updater::progress_summary(app).is_some()).unwrap_or(false);
    let row = if tabular {
        crate::settings::setting_tabular(&pal, &id, title, description, control)
    } else {
        crate::settings::setting(&pal, &id, title, description, control)
    };
    let lit = cx::with_app(|app| crate::settings::reveal_of_app(app, &id)).flatten();
    Ok(crate::settings::pages::revealed(&pal, lit, 20.0, row))
}

fn settings_list(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let key = a.string("key").unwrap_or("plugin-settings").to_owned();
    let rows = std::mem::take(&mut a.children);
    // Desktop's `SettingsList`: the app's own card, its rows split by hairlines.
    let card = if a.flag("catalog") { crate::settings::pages::catalog(&pal, &key, rows) } else { crate::settings::list(&pal, &key, rows) };
    Ok(match a.string("title") {
        Some(title) => crate::settings::pages::section(&pal, &format!("plugin-section-{title}"), Some(title), card),
        None => card,
    })
}

/// Official `Menu.SubTrigger` right-pointing triangle (`menu.tsx:53-63`: `M6 4L10 8L6 12V4Z`).
static MENU_SUB_TRIANGLE: rune::Icon = rune::Icon {
    name: "oc-menu-sub-triangle",
    view: 16.0,
    body: r#"<path d="M6 4L10 8L6 12V4Z" fill="currentColor"/>"#,
};

/// A popover row that opens popover `popover` beside itself: either a Session details service row
/// (`icon` set -> `chevron-right`) or a `Menu.SubTrigger` row (`icon` omitted -> filled `▸`
/// triangle from `menu.tsx:53-63`). The pointer coming onto it, or a click, shows its list
/// ([`crate::plugin_host::Flyout`]).
fn flyout_row(a: &mut NodeArgs) -> Result<El, String> {
    let pal = p(a);
    let words = a.string("text").unwrap_or_default().to_owned();
    let key = a.string("key").unwrap_or("flyout").to_owned();
    let plugin = cx::rendering();
    let expanded = plugin.as_ref().is_some_and(|plugin| {
        cx::read(cx::Dep::Flyout(plugin.clone()));
        cx::with_app(|app| rune::Tracked::untracked(&app.plugins).overlay.flyout_row(plugin) == Some(key.as_str())).unwrap_or(false)
    });
    let lead_icon = a.string("icon").map(str::to_owned);
    let menu_style = lead_icon.is_none();
    let height = a.number("h").map_or(28.0, |n| n as f32);
    let pl = a.number("pl").map_or(12.0, |n| n as f32);
    let pr = a.number("pr").map_or(if menu_style { 6.0 } else { 8.0 }, |n| n as f32);
    let radius = a.number("radius").map_or(4.0, |n| n as f32);
    let mut r = row()
        .role("button")
        .label(words.clone())
        .w_full()
        .h(height)
        .pl(pl)
        .pr(pr)
        .gap(8.0)
        .center_y()
        .radius(radius)
        .hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT);
    // An open row's fill is the hover fill (`[data-expanded]`), which the pointer doesn't add to.
    r = if expanded { r.fill(pal.hover) } else { r.hover(pal.hover) };
    if let Some(name) = lead_icon.as_deref() {
        r = r.child(rune::icon(named_icon(name), 16.0).color(pal.icon_muted));
    }
    let font = if menu_style { crate::view::UI } else { TextStyle::new(13.0, 440.0).lh(16.0) };
    r = r.child(text(words).font(font).color(pal.text).truncate().grow(1.0).shrink().min_w(0.0));
    if a.flag("alert") {
        r = r.child(el().w(6.0).h(16.0).center().child(el().size(6.0, 6.0).radius(3.0).fill(crate::widgets::status_ink(&pal, "failed"))));
    }
    if let Some(detail) = a.string("detail").filter(|d| !d.is_empty()) {
        r = r.child(text(detail.to_owned()).font(TextStyle::new(12.0, 440.0).lh(16.0).features("\"tnum\"")).color(pal.faint).single_line());
    }
    r = if menu_style {
        r.child(rune::icon(&MENU_SUB_TRIANGLE, 16.0).color(pal.faint))
    } else {
        r.child(rune::icon(crate::plugin_host::icons::resolve("", "chevron-right"), 16.0).color(pal.icon_muted).ml(4.0))
    };
    let (Some(plugin), Some(popover)) = (plugin, a.string("popover").map(str::to_owned)) else { return Ok(r) };
    let side = match a.string("side") {
        Some("left") => rune::Side::Left,
        Some("top") => rune::Side::Top,
        Some("bottom") => rune::Side::Bottom,
        _ => rune::Side::Right,
    };
    let data = a.data("props").unwrap_or_default();
    let target = flyout::Row { id: popover, row: key.clone(), side, data };
    // Steps the popover's flyout (`flyout-machine.ts`) with the event `make` builds for this row.
    let ask = std::rc::Rc::new(move |app: &mut App, tx: &mut Tx, make: &dyn Fn(flyout::Row) -> FlyoutEvent| {
        cx::ask_in(app, &plugin, cx::Request::Flyout(make(target.clone())));
        requests::carry_out(app, tx);
    });
    let (hover, moved, press) = (ask.clone(), ask.clone(), ask);
    let (row_key, laid) = (key.clone(), key.clone());
    Ok(r.key(key)
        .expanded(expanded)
        .on_layout_tx(move |app: &mut App, rect, tx: &mut Tx| {
            app.plugins.aim.rows.borrow_mut().insert(laid.clone(), rect);
            tx.live_only();
        })
        // Coming onto a row opens a closed flyout (`row.entered`); leaving it for the gap
        // between rows, or the rows altogether, ends an aim (`row.moved` onto no row,
        // `aim.cancelled`).
        .on_hover_change(move |app: &mut App, inside: bool, tx: &mut Tx| {
            if inside {
                hover(app, tx, &FlyoutEvent::Entered);
            } else if app.plugins.overlay.flyout_due() {
                hover(app, tx, &|_: flyout::Row| FlyoutEvent::Settled);
            } else {
                tx.live_only();
            }
        })
        // Moving over a row switches an open flyout at once, unless the pointer heads for the
        // open list across it (`row.moved`).
        .on_pointer_move_local(move |app: &mut App, e: rune::PointerEvent, tx: &mut Tx| {
            let aim = &app.plugins.aim;
            let Some(point) = aim.point(&row_key, [e.x, e.y]) else { return tx.live_only() };
            aim.step(point);
            let Some(open) = app.plugins.overlay.flyout_list().map(|l| (l.row.clone(), l.side)) else { return tx.live_only() };
            if open.0 == row_key && !app.plugins.overlay.flyout_due() {
                return tx.live_only();
            }
            let aiming = open.0 != row_key && aim.heading(point, open.1);
            let now = *app.clock;
            moved(app, tx, &move |row: flyout::Row| FlyoutEvent::Moved { row, aiming, now });
        })
        .on_press(move |app: &mut App, tx: &mut Tx| press(app, tx, &FlyoutEvent::Activated)))
}

fn dialog_header(a: &mut NodeArgs) -> Result<El, String> {
    ui_nodes::dialog_header(a, |close| close.on_press(|s: &mut App, tx: &mut Tx| requests::dismiss_dialog(s, tx)))
}
