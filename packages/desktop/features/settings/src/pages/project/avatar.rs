//! Project avatars, color swatches, and custom icon selection.

use opencode_i18n::t;
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{Item, Menu};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Color, El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::{Value, json};

use crate::host::SettingsHost;
use crate::jobs::SettingsRequest;
use super::{Field, ProjectHost, active_project_id, patch, patch_request, project_by_id, project_name_op, save_failed};

const MAX_ICON_BYTES: usize = 8 << 20;

pub(super) fn icon_patch(color: &str, override_url: &str) -> Value {
    json!({ "icon": { "color": color, "override": override_url } })
}

/// Desktop's avatar colours, in its order (`PROJECT_AVATAR_VARIANTS`).
const COLORS: [&str; 9] = ["orange", "yellow", "cyan", "green", "red", "pink", "blue", "purple", "gray"];

fn color_name(name: &str) -> &'static str {
    match name {
        "orange" => t!("common.color.orange"),
        "yellow" => t!("common.color.yellow"),
        "cyan" => t!("common.color.cyan"),
        "green" => t!("common.color.green"),
        "red" => t!("common.color.red"),
        "pink" => t!("common.color.pink"),
        "blue" => t!("common.color.blue"),
        "purple" => t!("common.color.purple"),
        _ => t!("common.color.gray"),
    }
}

fn variant(color: &str) -> usize {
    let color = match color {
        "mint" => "cyan",
        "lime" => "green",
        c => c,
    };
    COLORS.iter().position(|c| *c == color).unwrap_or(8)
}

fn tile(p: &Pal, letter: &str, v: usize, size: f32, font: f32) -> El {
    let (bg, ring) = p.avatars[v];
    // `project-avatar.css:24-26`: top-to-bottom `alpha-light-16` sheen applies to all 9 colour
    // variants including `gray` (`v == 8`).
    let t = el()
        .size(size, size)
        .radius(6.0)
        .fill(bg)
        .gradient(Color::WHITE.alpha(0x29 as f32 / 255.0), Color::WHITE.alpha(0.0))
        .box_shadow(Pal::ring_in(ring))
        .center()
        .a11y_hidden();
    if letter.is_empty() {
        return t;
    }
    t.child(text(letter.to_uppercase()).font(TextStyle::new(font, 530.0).lh(font).tracking(0.05)).color(p.avatar_fg))
}

pub(super) fn view(s: &dyn SettingsHost, p: &Pal, x: &Project) -> El {
    if x.icon.source(&x.id).is_some() {
        return s.project_avatar_image(p, x, 32.0);
    }
    let name = project_name_op(x);
    tile(p, name.chars().next().map(String::from).as_deref().unwrap_or(""), variant(&x.icon.color), 32.0, 16.0)
}

fn drop_icon_files(s: &mut dyn SettingsHost, files: &[rune::FileHandle], _tx: &mut Tx) {
    let Some(handle) = files.first().cloned() else { return };
    let Some(id) = active_project_id(s) else { return };
    let server = s.active_server_key();
    let color = project_by_id(s, &id).map(|p| p.icon.color.clone()).unwrap_or_default();
    queue_icon(s, server, &id, &color, handle);
}

pub(super) fn icon_button<H: ProjectHost>(s: &dyn SettingsHost, p: &Pal, x: &Project) -> El {
    let custom = !x.icon.override_url.is_empty() && !has_symbol(x);
    let veil = el()
        .key("project-settings-icon-overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(6.0)
        .fill(p.contrast.alpha(0.8))
        .center()
        .group_opacity(0.0, 1.0)
        .child(icon(if custom { &ic::CLOSE } else { &ic::SHARE }, 16.0).color(p.icon_contrast));
    let failed = s.settings_pages().project.failed.contains(&Field::Icon);
    let id = x.id.clone();
    let press_id = id.clone();
    let menu_id = id;
    let inner = el()
        .w_full()
        .h_full()
        .clip_rounded(6.0)
        .child(view(s, p, x))
        .child(veil);
    let button = el()
        .key("settings-project-icon-button")
        .role("button")
        .label_static(t!("dialog.project.edit.icon.alt"))
        .size(32.0, 32.0)
        .radius(6.0)
        .focus_default(p)
        .hover_group_focus()
        .hover_motion(opencode_ui::style::HOVER_FADE, opencode_ui::style::HOVER_FADE)
        .on_press(move |s: &mut H, tx: &mut Tx| {
            <H as ProjectHost>::with_host_mut(s, |h| {
                tx.instant();
                let server = h.active_server_key();
                let color = project_by_id(h, &press_id).map(|p| p.icon.color.clone()).unwrap_or_default();
                if custom {
                    set_icon(h, server, &press_id, &color, None);
                } else {
                    pick_custom_icon::<H>(server, &press_id, color.into(), tx);
                }
            });
        })
        .on_secondary_press(move |s: &mut H, _: rune::PointerPress, tx: &mut Tx| {
            let (server, color) = match <H as ProjectHost>::as_host(s) {
                Some(h) => (h.active_server_key(), project_by_id(h, &menu_id).map(|p| p.icon.color.clone()).unwrap_or_default()),
                None => return,
            };
            choose_icon::<H>(s, server, &menu_id, &color, tx);
        })
        .on_drop_file_handles(|s: &mut H, files: &[rune::FileHandle], tx: &mut Tx| {
            <H as ProjectHost>::with_host_mut(s, |h| drop_icon_files(h, files, tx));
        })
        .child(inner);
    let button = if failed { button.box_shadow(Pal::ring_out(p.danger)) } else { button };
    col().items_end().gap(6.0).child(button).children(failed.then(|| save_failed::<H>(p, Field::Icon)))
}

fn pick_color(s: &mut dyn SettingsHost, id: &str, color_idx: usize, selected: bool, tx: &mut Tx) {
    tx.instant();
    let server = s.active_server_key();
    let Some(x) = project_by_id(s, id).cloned() else { return };
    let color = if selected { "" } else { COLORS[color_idx] };
    let url = symbols().into_iter()
        .find(|(_, glyph, _)| symbol_url(glyph, &x.icon.color) == x.icon.override_url.as_str())
        .map(|(_, glyph, _)| symbol_url(glyph, color))
        .unwrap_or_else(|| x.icon.override_url.as_str().to_owned());
    patch(s, server, &x.id, Field::Icon, icon_patch(color, &url));
}

pub(super) fn colors<H: ProjectHost>(p: &Pal, x: &Project) -> El {
    let chosen = if !x.icon.color.is_empty() { variant(&x.icon.color) } else { 8 };
    COLORS.iter().enumerate().fold(row().key("settings-project-color-list").gap(8.0).justify_end().wrap(), |r, (i, name)| {
        let selected = i == chosen;
        let id = x.id.clone();
        let ring = |c: Color| [rune::Shadow { spread: 2.0, color: p.layer1, ..Default::default() }, rune::Shadow { spread: 4.0, color: c, ..Default::default() }];
        let swatch = with_prefixed_key("settings-project-color-", name, |k| el().key(k))
            .role("button")
            .label(t!("dialog.project.edit.color.select", color = color_name(name)))
            .expanded(selected)
            .size(20.0, 20.0)
            .radius(6.0)
            .focus_default(p)
            .on_press(move |s: &mut H, tx: &mut Tx| <H as ProjectHost>::with_host_mut(s, |h| pick_color(h, &id, i, selected, tx)));
        // Selection is a neutral ring and focus the shared outline, so the two stay apart (`project.css`, opencode#64909);
        // unselected swatches fade in the `border-strong` double ring on hover over 120 ms (`project.css:341-346`).
        let swatch = if selected {
            ring(p.v2.border_inverse).into_iter().rev().fold(swatch, El::box_shadow)
        } else {
            let hover_ring = ring(p.q.border_strong).into_iter().rev().fold(
                el().key("hover-ring").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).radius(6.0).group_opacity(0.0, 1.0),
                El::box_shadow,
            );
            swatch.hover_group().hover_motion(opencode_ui::style::HOVER_FADE, opencode_ui::style::HOVER_FADE).child(hover_ring)
        };
        let swatch = swatch
            .child(tile(p, "", i, 20.0, 11.0))
            .children(selected.then(|| row().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().child(icon(&ic::CHECK, 16.0).color(p.icon_contrast))));
        r.child(swatch)
    })
}

fn pick_custom_icon<H: ProjectHost>(server: ServerKey, id: &str, color: String, tx: &mut Tx) {
    let id = id.to_owned();
    let options = rune::FileDialogOptions { title: t!("dialog.project.edit.icon.alt").into(), ..Default::default() }
        .filter(t!("rune.dialog.images"), &["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "ico"]);
    tx.pick_file(options, move |s: &mut H, result, _tx: &mut Tx| {
        <H as ProjectHost>::with_host_mut(s, |h| match result {
            Ok(Some(handle)) => queue_icon(h, server, &id, &color, handle),
            Ok(None) => {}
            Err(e) => {
                mark_icon_failed(h, &server, &id);
                h.toast_fail(t!("rune.status.filePickerFailed").into(), e.to_string());
            }
        });
    });
}

fn mark_icon_failed(s: &mut dyn SettingsHost, server: &ServerKey, id: &str) {
    let st = &s.settings_pages().project;
    if st.server.as_ref() == Some(server) && st.project_id == id && !st.failed.contains(&Field::Icon) {
        s.settings_pages_mut().project.failed.push(Field::Icon);
    }
}

fn icon_mime(handle: &rune::FileHandle) -> Option<&'static str> {
    if let Some(mime) = match handle.extension().map(str::to_ascii_lowercase).as_deref() {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        Some("svg") => Some("image/svg+xml"),
        Some("bmp") => Some("image/bmp"),
        Some("ico") => Some("image/x-icon"),
        _ => None,
    } {
        return Some(mime);
    }
    let raw = handle.mime()?.split(';').next()?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        "image/svg+xml" => Some("image/svg+xml"),
        "image/bmp" => Some("image/bmp"),
        "image/x-icon" | "image/vnd.microsoft.icon" => Some("image/x-icon"),
        _ => None,
    }
}

fn queue_icon(s: &mut dyn SettingsHost, server: ServerKey, id: &str, color: &str, handle: rune::FileHandle) {
    let Some(mime) = icon_mime(&handle) else { mark_icon_failed(s, &server, id); return };
    if handle.size().is_some_and(|n| n > MAX_ICON_BYTES as u64) {
        mark_icon_failed(s, &server, id);
        return;
    }
    let request = SettingsRequest::PatchProjectIcon {
        server: server.clone(),
        id: id.to_owned(),
        color: color.to_owned(),
        mime,
        handle,
    };
    patch_request(s, server, id, Field::Icon, request);
}

pub(super) async fn read_icon_patch_impl(color: &str, mime: &'static str, handle: &rune::FileHandle) -> Option<Value> {
    let bytes = handle.read_range(0, MAX_ICON_BYTES + 1).await.ok()?;
    if bytes.is_empty() || bytes.len() > MAX_ICON_BYTES {
        return None;
    }
    Some(icon_patch(color, &format!("data:{mime};base64,{}", encode_base64(&bytes))))
}

fn symbols() -> [(&'static str, &'static rune::Icon, &'static str); 15] {
    [
        ("folder", &ic::FOLDER, t!("rune.projectIcon.folder")),
        ("branch", &ic::BRANCH, t!("rune.projectIcon.branch")),
        ("worktree", &ic::OUTLINE_WORKTREE, t!("rune.projectIcon.worktree")),
        ("server", &ic::SERVER, t!("rune.projectIcon.server")),
        ("extensions", &ic::EXTENSIONS, t!("rune.projectIcon.extensions")),
        ("providers", &ic::PROVIDERS, t!("rune.projectIcon.providers")),
        ("models", &ic::MODELS, t!("rune.projectIcon.models")),
        ("brain", &ic::OUTLINE_BRAIN, t!("rune.projectIcon.brain")),
        ("flask", &ic::FLASK, t!("rune.projectIcon.flask")),
        ("keyboard", &ic::KEYBOARD, t!("rune.projectIcon.keyboard")),
        ("edit", &ic::EDIT, t!("rune.projectIcon.edit")),
        ("search", &ic::MAGNIFYING_GLASS, t!("rune.projectIcon.search")),
        ("settings", &ic::SETTINGS_GEAR, t!("rune.projectIcon.settings")),
        ("lock", &ic::LOCK, t!("rune.projectIcon.lock")),
        ("notifications", &ic::NOTIFICATIONS, t!("rune.projectIcon.notifications")),
    ]
}

fn symbol_url(glyph: &rune::Icon, color: &str) -> String {
    let ink = match color {
        "orange" => "#ea580c",
        "yellow" => "#ca8a04",
        "cyan" | "mint" => "#0891b2",
        "green" | "lime" => "#16a34a",
        "red" => "#dc2626",
        "pink" => "#db2777",
        "blue" => "#2563eb",
        "purple" => "#9333ea",
        _ => "#737373",
    };
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {0} {0}">{1}</svg>"#,
        glyph.view, glyph.body.replace("currentColor", ink),
    );
    format!("data:image/svg+xml;base64,{}", encode_base64(svg.as_bytes()))
}

pub(super) fn has_symbol(x: &Project) -> bool {
    symbols().into_iter().any(|(_, glyph, _)| symbol_url(glyph, &x.icon.color) == x.icon.override_url.as_str())
}

fn choose_icon<H: ProjectHost>(s: &mut H, server: ServerKey, id: &str, color: &str, tx: &mut Tx) {
    let current = <H as ProjectHost>::as_host(s)
        .and_then(|h| project_by_id(h, id))
        .map(|p| p.icon.override_url.as_str().to_owned())
        .unwrap_or_default();
    let menu = symbols().into_iter().fold(
        Menu::new(t!("dialog.project.edit.icon.alt"))
            .item(Item::new("default", t!("common.default")).radio(current.is_empty())),
        |menu, (key, glyph, label)| menu.item(Item::new(key, label).icon(glyph).radio(current == symbol_url(glyph, color))),
    );
    let (id, color) = (id.to_owned(), color.to_owned());
    <H as ProjectHost>::popup_pick(
        s,
        menu,
        "settings-project-icon-button".to_owned(),
        tx,
        Box::new(move |h, picked, tx| {
            let Some(picked) = picked else { return };
            tx.instant();
            if picked == "default" {
                set_icon(h, server.clone(), &id, &color, None);
            } else if let Some((_, glyph, _)) = symbols().into_iter().find(|(key, _, _)| *key == picked) {
                set_icon(h, server.clone(), &id, &color, Some(symbol_url(glyph, &color)));
            }
        }),
    );
}

fn set_icon(s: &mut dyn SettingsHost, server: ServerKey, id: &str, color: &str, url: Option<String>) {
    patch(s, server, id, Field::Icon, icon_patch(color, url.as_deref().unwrap_or("")));
}

/// Standard RFC 4648 base64 encoder with `=` padding.
fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3F) as usize] as char } else { '=' });
    }
    out
}
