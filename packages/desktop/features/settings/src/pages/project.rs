//! A project's own settings (`settings/shell.tsx`'s `ProjectSettings`, `workspaces/project.tsx`):
//! the rail's Back to projects over General, Worktrees and Extensions. General reads the
//! project's avatar and name over its menu, then Project name (saved when the field loses
//! focus), Icon (an image chosen or dropped, or the custom one taken off), Color (while no image
//! is set), Auto-accept permissions (the default, On or Off for this project) and the Worktree
//! startup script; a save that fails says so under its field with Retry.

mod avatar;
mod menu;

use opencode_i18n::t;
use opencode_kit::model::{Project, project_meta};
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt;
use opencode_ui::popup::PopupHost;
use rune::{Color, Cursor, Drag, El, Icon, Phase, Span, TextEdit, TextStyle, Tx, col, el, icon, rich, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::{Value, json};
use opencode_ui::palette::{Elevate as _, Pal, kit};

use super::{Page, header, page, select};
use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};
use crate::{input_lift, list, setting};

pub(crate) use avatar::read_icon_patch;
pub use menu::{options, options_with};

/// A project page's tab (`SettingsProjectTab`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tab {
    #[default]
    General,
    Worktrees,
    Extensions,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::General, Tab::Worktrees, Tab::Extensions];

    pub fn id(self) -> &'static str {
        match self { Tab::General => "project-general", Tab::Worktrees => "project-workspaces", Tab::Extensions => "project-extensions" }
    }
    pub fn label(self) -> &'static str {
        match self {
            Tab::General => t!("settings.general.section.general"),
            Tab::Worktrees => t!("settings.tab.workspaces"),
            Tab::Extensions => t!("settings.tab.extensions"),
        }
    }
    pub fn icon(self) -> &'static Icon {
        match self { Tab::General => &ic::FOLDER, Tab::Worktrees => &ic::OUTLINE_WORKTREE, Tab::Extensions => &ic::EXTENSIONS }
    }
}

/// A field whose last save failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Name,
    Icon,
    Startup,
}

/// What the page holds for the project it shows.
#[derive(Default)]
pub struct State {
    /// The server whose project `dir` the fields were filled for.
    pub server: Option<ServerKey>,
    /// The project the fields were filled for.
    pub dir: String,
    /// The project ID matching `(server, dir)`, retained so dirty edits flush after switching away.
    pub project_id: String,
    /// The default folder basename for `(server, dir)`, used to clear an unchanged display name on flush.
    pub folder_name: String,
    pub name: TextEdit,
    pub startup: TextEdit,
    /// The script field's text height once its resize grip was dragged (`resize: vertical`).
    pub startup_h: Option<f32>,
    pub failed: Vec<Field>,
    /// The name and script as last saved or read: leaving a field that differs saves it.
    pub sent: (String, String),
    /// A Projects row being renamed in place, by folder, and its field.
    pub renaming: Option<String>,
    pub rename: TextEdit,
    /// Whether the server reported `LocationNotFoundError` for the loaded project's folder
    /// (`workspaces/location.tsx:63-77`, works on both local and remote servers).
    pub missing: bool,
    pub extensions: super::project_extensions::State,
}

/// The project `dir` names.
pub fn project<'a>(s: &'a dyn SettingsHost, dir: &str) -> Option<&'a Project> { s.project_at(dir) }

fn project_by_id<'a>(s: &'a dyn SettingsHost, id: &str) -> Option<&'a Project> {
    s.projects().iter().find(|p| p.id == id)
}

fn active_project_id(s: &dyn SettingsHost) -> Option<String> {
    let dir = s.settings_pages().project.dir.as_str();
    project(s, dir).map(|x| x.id.clone())
}

/// Fills the fields for `dir`'s project on the active server, as it opens.
pub fn load(s: &mut dyn SettingsHost, dir: &str, tab: Tab) {
    let server = s.active_server_key();
    let changed = {
        let st = &s.settings_pages().project;
        st.server.as_ref() != Some(&server) || st.dir != dir
    };
    if changed {
        flush_dirty(s, true);
        let found = project(s, dir);
        let project_id = found.map(|p| p.id.clone()).unwrap_or_default();
        let folder_name = super::projects::folder_name(found.map_or(dir, |p| p.directory.as_str()));
        let meta = found.map(|p| project_meta(&p.id)).unwrap_or_default();
        let shown = if meta.name.is_empty() { folder_name.clone() } else { meta.name.clone() };
        let st = &mut s.settings_pages_mut().project;
        st.server = Some(server.clone());
        st.dir = dir.to_owned();
        st.project_id = project_id;
        st.folder_name = folder_name;
        st.name = TextEdit::new(&shown);
        st.startup = TextEdit::new(&meta.start);
        st.startup_h = None;
        st.sent = (shown, meta.start.clone());
        st.failed.clear();
        st.missing = false;
    } else {
        resolve_project_id(s);
    }
    if !dir.is_empty() {
        s.spawn_job(SettingsJob::ForServer {
            server: server.clone(),
            request: SettingsRequest::CheckProjectLocation { server, dir: dir.to_owned() },
        });
    }
    match tab {
        Tab::Worktrees => {
            if let Some(id) = project(s, dir).map(|p| p.id.clone()) {
                s.list_worktrees(&id);
            }
        }
        Tab::Extensions => super::project_extensions::load(s, dir),
        Tab::General => {}
    }
}

/// The project's tab `tab`.
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, dir: &str, tab: Tab) -> El {
    let Some(x) = project(s, dir).cloned() else {
        return page(p, "settings-project-page", header(p, t!("rune.settings.project.menu"), ""), el());
    };
    match tab {
        Tab::General => general(s, p, &x),
        Tab::Worktrees => super::worktrees::view_for(s, p, Some(&x.id)),
        Tab::Extensions => super::project_extensions::view(s, p, &x),
    }
}

const STARTUP: TextStyle = TextStyle::new(13.0, 440.0).lh(17.55).tracking(-0.04).mono();
const COPY: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);
const TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);
const FAILED: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);
const HINT_CODE: TextStyle = TextStyle::new(12.0, 440.0).lh(20.0).mono();
/// Narrow no-break spaces flanking an inline `<code>` span, matching `rune_kit::markdown`
/// (`inline_code_pad = 4.0` for `project.css:382` `padding-inline: 4px`).
const INLINE_CODE_PAD: &str = "\u{202f}\u{202f}";

fn inline_code_pad_size(font: TextStyle, pad: f32) -> f32 {
    thread_local! {
        static CACHE: std::cell::Cell<(u64, f32)> = const { std::cell::Cell::new((u64::MAX, 0.0)) };
    }
    let epoch = rune::text::font_epoch();
    let cached = CACHE.get();
    if cached.0 == epoch {
        return cached.1;
    }
    let probe = INLINE_CODE_PAD.repeat(64);
    let wide = |size: f32| (rune::text::measure(&probe, &[], TextStyle { size, ..font }, None).0 / 64.0).max(0.1);
    let first = font.size * pad / wide(font.size);
    let size = first * pad / wide(first);
    CACHE.set((epoch, size));
    size
}

/// `ProjectFolderMissing` (`project-folder-missing.tsx`, `project.css:105-140`): shown at the
/// top of Project › General and Project › Extensions when the project's folder is gone on disk.
pub fn folder_missing(p: &Pal, dir: &str) -> El {
    let copy = col()
        .grow(1.0).shrink().min_w(0.0).gap(2.0)
        .child(text(t!("project.settings.folderMissing.title")).font(TITLE).color(p.text).wrap())
        .child(text(dir.to_owned()).font(HINT_CODE).color(p.muted).wrap_anywhere())
        .child(text(t!("project.settings.folderMissing.description")).font(COPY).color(p.muted).wrap());
    row()
        .key("project-settings-folder-missing").role("status")
        .w_full().px(16.0).py(12.0).gap(8.0).items_start().radius(8.0)
        .fill(p.layer1).box_shadow(Pal::ring_in(p.border_muted))
        .child(icon(&ic::WARNING, 16.0).color(p.warning))
        .child(copy)
}

#[inline(never)]
fn server_link_face(p: &Pal, server_name: String) -> El {
    col().key("project-settings-server-link").role("button").label(server_name.clone()).self_start().radius(4.0).focus_default(p).hover_group_focus()
        .child(text(server_name).font(super::NAME_REGULAR).color(p.muted).group_color(p.text).truncate())
        .child(el().pin(Some(0.0), None, Some(0.0), Some(0.0)).h(1.0).fill(p.text).group_opacity(0.0, 1.0))
}

struct ProjectPageSlots {
    avatar: El,
    server_link: Option<El>,
    options: El,
    name_field: El,
    icon_btn: El,
    color_picker: Option<El>,
    auto_accept: El,
    startup: El,
}

#[inline(never)]
fn build_project_page(s: &dyn SettingsHost, p: &Pal, x: &Project, slots: ProjectPageSlots) -> El {
    let title_block = col().grow(1.0).shrink().min_w(0.0).gap(4.0)
        .child(text(super::projects::name(x)).font(super::TITLE).color(p.text).truncate())
        .children(slots.server_link);
    let head = row().key("settings-tab-header").w_full().min_h(32.0).gap(16.0).center_y()
        .child(row().grow(1.0).shrink().min_w(0.0).gap(12.0).center_y().child(slots.avatar).child(title_block))
        .child(slots.options);
    let mut rows = vec![
        ("settings-project-name", setting(p, "settings-project-name", t!("project.settings.name.title"), t!("project.settings.name.description"), slots.name_field)),
        ("settings-project-icon", setting(p, "settings-project-icon", t!("dialog.project.edit.icon"), t!("project.settings.icon.description"), slots.icon_btn)),
    ];
    if let Some(colors) = slots.color_picker {
        rows.push(("settings-project-color", setting(p, "settings-project-color", t!("dialog.project.edit.color"), t!("project.settings.color.description"), colors)));
    }
    rows.push(("settings-project-auto-accept-permissions", setting(p, "settings-project-auto-accept-permissions", t!("command.permissions.autoaccept.enable"), t!("project.settings.autoAccept.description"), slots.auto_accept)));
    rows.push(("settings-project-startup", slots.startup));
    let card = list(p, "settings-project-list", super::rows(s, p, 20.0, rows));
    let body = col().w_full().gap(16.0).children(s.settings_pages().project.missing.then(|| folder_missing(p, &x.directory))).child(card);
    page(p, "settings-project-page", head, body)
}

fn general<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, x: &Project) -> El {
    let st = &s.settings_pages().project;
    let folder = super::projects::folder_name(&x.directory);
    let name_failed = st.failed.contains(&Field::Name);
    let server_link = (super::servers::inventory::list(s).len() > 1).then(|| {
        server_link_face(p, super::servers::inventory::selected(s).name)
            .on_press(|s: &mut H, tx: &mut Tx| super::open_page(s, Page::Servers, tx))
    });
    let mut name_builder = rune_kit::TextInput::new(&st.name)
        .placeholder(folder)
        .label(t!("project.settings.name.title"))
        // `.project-settings-name { width: min(280px, 100%); }` inside `width: auto`
        // `[data-slot="settings-row-control"]` resolves to the `<input>`'s intrinsic width (195 px at 1x).
        .width(if crate::rows_wrap() { None } else { Some(195.0) })
        .spellcheck(s.settings().spellcheck)
        .text_style(super::NAME_REGULAR)
        .height(28.0)
        .selection_style(p.field_selection)
        .invalid(name_failed)
        .on_edit(|s: &mut H| &mut s.settings_pages_mut().project.name);
    if name_failed {
        name_builder = name_builder.description(t!("common.requestFailed"));
    }
    let mut name_input = name_builder
        .build(&kit(p))
        .key("settings-project-name-input");
    if name_failed {
        name_input = name_input.described_by("project-settings-save-failed");
    }
    let name_field = col().items_end().gap(6.0).child(name_input).children(name_failed.then(|| save_failed::<H>(p, Field::Name)));
    build_project_page(
        s,
        p,
        x,
        ProjectPageSlots {
            avatar: avatar::view(s, p, x),
            server_link,
            options: options(s, p, x, "settings-project-options", 28.0),
            name_field,
            icon_btn: avatar::icon_button(s, p, x),
            color_picker: x.icon.override_url.is_empty().then(|| avatar::colors::<H>(p, x)),
            auto_accept: auto_accept(s, p, x),
            startup: startup(s, p),
        },
    )
}

fn pick_project_auto_accept(s: &mut dyn SettingsHost, id: &str, _tx: &mut Tx) {
    let Some(project_id) = active_project_id(s) else { return };
    s.set_project_auto_accept(&project_id, match id { "on" => Some(true), "off" => Some(false), _ => None });
}

#[inline(never)]
fn auto_accept_options(default_on: bool) -> Vec<(String, String)> {
    let default = if default_on { t!("project.settings.autoAccept.default.on") } else { t!("project.settings.autoAccept.default.off") };
    vec![
        ("default".to_owned(), default.to_owned()),
        ("on".to_owned(), t!("project.settings.autoAccept.on").to_owned()),
        ("off".to_owned(), t!("project.settings.autoAccept.off").to_owned()),
    ]
}

fn auto_accept<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, x: &Project) -> El {
    let options = auto_accept_options(s.settings().auto_accept);
    let current = match s.project_auto_accept(&x.id) { Some(true) => "on", Some(false) => "off", None => "default" };
    select(s, p, "settings-project-auto-accept-permissions-select", t!("command.permissions.autoaccept.enable"), options, current, pick_project_auto_accept)
}

const STARTUP_MIN_H: f32 = 80.0 - 16.0;

fn drag_startup_resize(s: &mut dyn SettingsHost, d: &mut Drag, tx: &mut Tx) {
    tx.instant();
    let st = &mut s.settings_pages_mut().project;
    if matches!(d.phase, Phase::Down) {
        d.data = st.startup_h.unwrap_or(5.0 * 17.55);
    }
    st.startup_h = Some((d.data + d.dy).max(STARTUP_MIN_H));
}

#[inline(never)]
fn resize_grip_face() -> El {
    const DARK: [(u8, u8); 13] = [(5, 0), (6, 0), (4, 1), (5, 1), (3, 2), (4, 2), (2, 3), (3, 3), (1, 4), (2, 4), (0, 5), (1, 5), (0, 6)];
    const DARK_SHORT: [(u8, u8); 5] = [(5, 4), (6, 4), (4, 5), (5, 5), (4, 6)];
    const LIGHT: [(u8, u8); 8] = [(6, 1), (5, 2), (4, 3), (3, 4), (2, 5), (1, 6), (6, 5), (5, 6)];
    let dot = |(x, y): (u8, u8), c: Color| el().absolute(f32::from(x), f32::from(y)).size(1.0, 1.0).fill(c);
    let black = Color::BLACK.alpha(0.6);
    let white = Color::WHITE.alpha(0.6);
    let glyph = el().key("glyph").absolute(4.0, 4.0).size(7.0, 7.0)
        .children(LIGHT.iter().map(|&d| dot(d, white)))
        .children(DARK.iter().chain(DARK_SHORT.iter()).map(|&d| dot(d, black)));
    el().key("settings-project-startup-resize").size(15.0, 15.0).pin(None, None, Some(0.0), Some(0.0)).cursor(rune::Cursor::ResizeRow).child(glyph)
}

fn resize_grip<H: SettingsHost + 'static>() -> El {
    resize_grip_face().on_drag(|s: &mut H, d: &mut Drag, tx: &mut Tx| drag_startup_resize(s, d, tx))
}

#[inline(never)]
fn startup_input_face(p: &Pal, edit: &TextEdit, startup_h: Option<f32>) -> El {
    let input = opencode_ui::style::field(edit, STARTUP)
        .key("settings-project-startup-input")
        .w_full()
        .color(p.text)
        .placeholder(t!("dialog.project.edit.worktree.startup.placeholder"), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
        .label_static(t!("dialog.project.edit.worktree.startup"));
    match startup_h { Some(h) => input.h(h), None => input.min_h(5.0 * 17.55) }
}

#[inline(never)]
fn startup_hint(p: &Pal, pad_sz: f32, sentence: &'static str) -> El {
    let at = sentence.find('$').unwrap_or(sentence.len());
    let end = sentence[at..].find(|c: char| !(c == '$' || c == '_' || c.is_ascii_alphanumeric())).map_or(sentence.len(), |n| at + n);
    if at >= end {
        return text(sentence).w_full().font(COPY).color(p.muted).wrap();
    }
    let (before, var, after) = (&sentence[..at], &sentence[at..end], &sentence[end..]);
    let mut buf = String::with_capacity(sentence.len() + INLINE_CODE_PAD.len() * 2);
    buf.push_str(before);
    let pad_l_start = buf.len();
    buf.push_str(INLINE_CODE_PAD);
    let code_start = buf.len();
    buf.push_str(var);
    let code_end = buf.len();
    buf.push_str(INLINE_CODE_PAD);
    let pad_r_end = buf.len();
    buf.push_str(after);
    rich(
        buf,
        vec![
            Span::new(pad_l_start, code_start).size(pad_sz),
            Span::new(code_end, pad_r_end).size(pad_sz),
            Span::new(code_start, code_end).mono().size(12.0).color(p.text).bg(p.layer2, 4.0),
        ],
    )
    .w_full().font(COPY).color(p.muted).wrap().uncopied(pad_l_start..code_start).uncopied(code_end..pad_r_end)
}

#[inline(never)]
fn startup_frame(p: &Pal, input: El, grip: El, failed_el: Option<El>) -> El {
    let field = col().key("settings-project-startup-field").w_full().pt(8.0).pl(8.0).pr(10.0).pb(10.0).radius(6.0)
        .fill(p.bg_base).elevate(input_lift(p)).child(input).child(grip);
    let field = if failed_el.is_some() { field.box_shadow(Pal::ring_out(p.danger)) } else { field };
    // `workspaces/project.tsx:189-192,262-265` + `project.css:373-389` + `tokens/theme.css:143`:
    // `13px / 20px` muted copy containing an inline `12px` mono `<code>` span (`padding-inline: 4px`,
    // `border-radius: 4px`, `bg-layer-02`, `text-base`). Rendering as real inline `rich` text lets
    // Rune's font-metric `Span::bg` box (`ascent.round() + descent.round()`) match Chromium across
    // every scale factor (1x, 1.25x, 1.5x, 2x) with zero hardcoded row or pill heights.
    let pad_sz = inline_code_pad_size(COPY, 4.0);
    col().key("setting-settings-project-startup").w_full().py(20.0).gap(12.0)
        .child(col().w_full().gap(8.0).child(text(t!("dialog.project.edit.worktree.startup")).font(TITLE).color(p.text)).child(text(t!("project.settings.worktree.startup.description")).font(COPY).color(p.muted).wrap()))
        .child(field)
        .children(failed_el)
        .child(col().w_full().child(startup_hint(p, pad_sz, t!("project.settings.worktree.startup.hint.base"))).child(startup_hint(p, pad_sz, t!("project.settings.worktree.startup.hint.new"))))
}

fn startup<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    let st = &s.settings_pages().project;
    let failed = st.failed.contains(&Field::Startup);
    let input = startup_input_face(p, &st.startup, st.startup_h).on_edit(|s: &mut H| &mut s.settings_pages_mut().project.startup);
    startup_frame(p, input, resize_grip::<H>(), failed.then(|| save_failed::<H>(p, Field::Startup)))
}

#[inline(never)]
fn save_failed_retry_face(p: &Pal) -> El {
    text(t!("common.retry")).key("project-settings-save-retry").role("button").label_static(t!("common.retry"))
        .font(FAILED).color(p.text).radius(4.0).cursor(Cursor::Pointer).focus_default(p)
        .spans(vec![rune::Span::new(0, t!("common.retry").len()).underline(p.text)])
}

#[inline(never)]
fn save_failed_row(p: &Pal, retry: El) -> El {
    row().key("project-settings-save-failed").role("alert").gap(8.0).center_y().justify_end()
        .child(text(t!("common.requestFailed")).font(FAILED).color(p.danger)).child(retry)
}

fn save_failed<H: SettingsHost + 'static>(p: &Pal, field: Field) -> El {
    save_failed_row(p, save_failed_retry_face(p).on_press(move |s: &mut H, tx: &mut Tx| save(s, field, tx)))
}

fn dirty_fields(st: &State, force: bool) -> (Option<String>, Option<String>) {
    let trimmed = st.name.text.trim();
    let name = ((force || !st.name.focused) && trimmed != st.sent.0).then(|| trimmed.to_owned());
    let start = ((force || !st.startup.focused) && st.startup.text != st.sent.1).then(|| st.startup.text.clone());
    (name, start)
}

fn has_dirty_fields(st: &State, force: bool) -> bool {
    ((force || !st.name.focused) && st.name.text.trim() != st.sent.0)
        || ((force || !st.startup.focused) && st.startup.text != st.sent.1)
}

/// Backfills `project_id` and `folder_name` once metadata arrives for `(st.server, st.dir)`
/// on the currently active server; never reads another server's project list.
fn resolve_project_id(s: &mut dyn SettingsHost) -> bool {
    {
        let st = &s.settings_pages().project;
        if st.server.is_none() {
            return false;
        }
        if !st.project_id.is_empty() {
            return true;
        }
        if st.dir.is_empty() {
            return false;
        }
    }
    let active = s.active_server_key();
    let dir = {
        let st = &s.settings_pages().project;
        if st.server.as_ref() != Some(&active) {
            return false;
        }
        st.dir.clone()
    };
    let Some(found) = project(s, &dir) else { return false };
    if found.id.is_empty() {
        return false;
    }
    let id = found.id.clone();
    let folder_name = super::projects::folder_name(&found.directory);
    let st = &mut s.settings_pages_mut().project;
    st.project_id = id;
    if !folder_name.is_empty() {
        st.folder_name = folder_name;
    }
    true
}

fn flush_dirty(s: &mut dyn SettingsHost, force: bool) {
    if !resolve_project_id(s) {
        return;
    }
    let (name, start) = dirty_fields(&s.settings_pages().project, force);
    if name.is_none() && start.is_none() {
        return;
    }
    let (server, id, folder_name) = {
        let st = &mut s.settings_pages_mut().project;
        let Some(server) = st.server.clone() else { return };
        if let Some(ref n) = name {
            st.sent.0 = n.clone();
        }
        if let Some(ref t) = start {
            st.sent.1 = t.clone();
        }
        (server, st.project_id.clone(), st.folder_name.clone())
    };
    if let Some(typed) = name {
        let body = json!({ "name": if typed == folder_name { "" } else { typed.as_str() } });
        patch(s, server.clone(), &id, Field::Name, body);
    }
    if let Some(start) = start {
        patch(s, server, &id, Field::Startup, json!({ "commands": { "start": start } }));
    }
}

/// A field left with a change saves it (Desktop saves on `blur`); leaving General flushes immediately.
pub fn poll(s: &mut dyn SettingsHost, _tx: &mut Tx) -> bool {
    let open = s.settings_open();
    let force = {
        let pages = s.settings_pages();
        let st = &pages.project;
        if st.server.is_none() || (st.project_id.is_empty() && st.dir.is_empty()) {
            return false;
        }
        let force = !(open && matches!(pages.page, Page::Project(_, Tab::General)));
        if !st.project_id.is_empty() && !has_dirty_fields(st, force) {
            return false;
        }
        force
    };
    flush_dirty(s, force);
    false
}

fn save(s: &mut dyn SettingsHost, field: Field, _tx: &mut Tx) {
    let (server, dir) = {
        let st = &s.settings_pages().project;
        let Some(server) = st.server.clone() else { return };
        (server, st.dir.clone())
    };
    if s.active_server_key() != server {
        return;
    }
    let Some(x) = project(s, &dir).cloned() else { return };
    let st = &s.settings_pages().project;
    let body = match field {
        Field::Name => {
            let typed = st.name.text.trim();
            json!({ "name": if typed == super::projects::folder_name(&x.directory) { "" } else { typed } })
        }
        Field::Startup => json!({ "commands": { "start": st.startup.text } }),
        Field::Icon => avatar::icon_patch(&x.icon.color, &x.icon.override_url),
    };
    patch(s, server, &x.id, field, body);
}

fn patch_request(s: &mut dyn SettingsHost, server: ServerKey, id: &str, field: Field, request: SettingsRequest) {
    let clear_failed = {
        let st = &s.settings_pages().project;
        st.server.as_ref() == Some(&server) && st.project_id == id && st.failed.contains(&field)
    };
    if clear_failed {
        s.settings_pages_mut().project.failed.retain(|f| *f != field);
    }
    s.spawn_job(SettingsJob::ForServer { server, request });
}

fn patch(s: &mut dyn SettingsHost, server: ServerKey, id: &str, field: Field, body: Value) {
    let request = SettingsRequest::PatchProject { server: server.clone(), id: id.to_owned(), field, body };
    patch_request(s, server, id, field, request);
}

/// Opens Settings on project `dir`'s own General page (Edit project).
pub fn edit_project(s: &mut dyn SettingsHost, dir: &str, tx: &mut Tx) {
    tx.instant();
    crate::open_settings_tx(s, Page::Project(dir.to_owned(), Tab::General), tx);
}

/// Renames project `dir` as a Projects row's field has it (`createInlineRename`).
pub fn commit_project_rename(s: &mut dyn SettingsHost, _tx: &mut Tx) {
    let (dir, typed) = {
        let st = &mut s.settings_pages_mut().project;
        let Some(dir) = st.renaming.take() else { return };
        (dir, st.rename.text.trim().to_owned())
    };
    let server = s.active_server_key();
    let Some(x) = project(s, &dir).cloned() else { return };
    if typed.is_empty() || typed == super::projects::name(&x) {
        return;
    }
    let name = if typed == super::projects::folder_name(&dir) { String::new() } else { typed };
    s.spawn_job(SettingsJob::ForServer {
        server: server.clone(),
        request: SettingsRequest::RenameProject { server, id: x.id, name },
    });
}
