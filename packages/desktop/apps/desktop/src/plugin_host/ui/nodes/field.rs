//! `ui.field` host node (default `TextInput`, `bare`, `filter`, and multiline/code dispatch),
//! modifier-chord `keys` parsing, and auxiliary-window editable field synchronization.

use opencode_plugin_runtime::ui_nodes::{dir, named_icon};
use rune::{El, Key, KeyEvent, TextEdit, TextStyle, Tx, el};
use rune_psychoscript::{Data, NodeArgs};

use super::p;
use crate::App;
use crate::palette::kit;
use crate::plugin_host::{SurfaceScope, bump_for_plugin, bump_scope, cx, input_changed, key_pressed, native, submitted};

/// One parsed entry from `UiFieldProps.keys`, supporting bare keys and modifier chords
/// (`Mod+Enter`, `Ctrl+Enter`, `Cmd+Enter`, `Alt+Enter`, `Shift+Tab`, `Mod+S`, etc.).
#[derive(Clone, Debug)]
pub(in crate::plugin_host::ui) struct HandedKey {
    pub key: Key,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub cmd: bool,
    pub primary: bool,
    pub name: String,
}

impl HandedKey {
    fn parse(raw: &str) -> Option<Self> {
        let mut shift = false;
        let mut ctrl = false;
        let mut alt = false;
        let mut cmd = false;
        let mut primary = false;
        let parts: Vec<&str> = raw.split('+').map(str::trim).filter(|s| !s.is_empty()).collect();
        let (&last, mods) = parts.split_last()?;
        for &m in mods {
            if m.eq_ignore_ascii_case("shift") {
                shift = true;
            } else if m.eq_ignore_ascii_case("ctrl") || m.eq_ignore_ascii_case("control") {
                ctrl = true;
            } else if m.eq_ignore_ascii_case("alt") || m.eq_ignore_ascii_case("option") {
                alt = true;
            } else if m.eq_ignore_ascii_case("cmd") || m.eq_ignore_ascii_case("meta") || m.eq_ignore_ascii_case("super") {
                cmd = true;
            } else if m.eq_ignore_ascii_case("mod") {
                primary = true;
            } else {
                return None;
            }
        }
        let key = match last {
            "ArrowUp" | "Up" => Key::Up,
            "ArrowDown" | "Down" => Key::Down,
            "ArrowLeft" | "Left" => Key::Left,
            "ArrowRight" | "Right" => Key::Right,
            "Escape" | "Esc" => Key::Escape,
            "Tab" => Key::Tab,
            "Enter" | "Return" => Key::Enter,
            "Backspace" => Key::Backspace,
            "Delete" | "Del" => Key::Delete,
            "Home" => Key::Home,
            "End" => Key::End,
            "PageUp" => Key::PageUp,
            "PageDown" => Key::PageDown,
            "Space" => Key::Text(" ".to_owned()),
            s if s.len() == 1 => {
                let ch = s.chars().next()?.to_ascii_lowercase();
                if primary || cmd || ctrl {
                    Key::Command(ch)
                } else {
                    Key::Text(ch.to_string())
                }
            }
            _ => return None,
        };
        Some(Self { key, shift, ctrl, alt, cmd, primary, name: raw.to_owned() })
    }

    pub fn matches(&self, ev: &KeyEvent) -> bool {
        if ev.mods.shift != self.shift || ev.mods.alt != self.alt {
            return false;
        }
        let mods_ok = if self.primary {
            ev.mods.cmd
        } else if self.cmd {
            ev.mods.cmd || ev.mods.logo
        } else if self.ctrl {
            ev.mods.ctrl
        } else {
            !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.logo
        };
        if !mods_ok {
            return false;
        }
        match (&self.key, &ev.key) {
            (Key::Command(a), Key::Command(b)) => a.eq_ignore_ascii_case(b),
            (Key::Command(a), Key::Text(b)) if b.len() == 1 => {
                b.chars().next().is_some_and(|c| c.eq_ignore_ascii_case(a))
            }
            (Key::Text(a), Key::Text(b)) => a.eq_ignore_ascii_case(b),
            (a, b) => a == b,
        }
    }
}

/// Fires both the editor's `Submitted` signal and any `onSubmit` handler prop on `ui.field`.
pub(in crate::plugin_host) fn fire_submit(
    app: &mut App,
    plugin: &str,
    index: usize,
    on_submit: Option<&rune_psychoscript::Press>,
    tx: &mut Tx,
) {
    let text = crate::plugin_host::editors::text_in(app, plugin, index);
    submitted(app, plugin, index, tx);
    if let Some(cb) = on_submit {
        cb.run(app, tx, vec![("text", Data::String(text))]);
    }
}

pub(in crate::plugin_host::ui) fn find_handed_key<'a>(handed: &'a [HandedKey], ev: &KeyEvent) -> Option<&'a str> {
    handed.iter().find(|h| h.matches(ev)).map(|h| h.name.as_str())
}

pub(in crate::plugin_host::ui) fn handed_keys(a: &NodeArgs) -> Vec<HandedKey> {
    let Some(Data::List(keys)) = a.data("keys") else { return Vec::new() };
    keys.iter().filter_map(|k| HandedKey::parse(k.as_str()?)).collect()
}

/// Snapshot of a parent editor used to seed an auxiliary window's shadow `TextEdit` on first edit.
#[derive(Clone)]
pub(in crate::plugin_host::ui) struct AuxSeed {
    #[cfg(not(target_arch = "wasm32"))]
    pub text: String,
    #[cfg(not(target_arch = "wasm32"))]
    pub anchor: usize,
    #[cfg(not(target_arch = "wasm32"))]
    pub focus: usize,
    #[cfg(not(target_arch = "wasm32"))]
    pub ver: u64,
}

impl AuxSeed {
    fn of(edit: &TextEdit, ver: u64) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self { text: edit.text.clone(), anchor: edit.anchor, focus: edit.focus, ver }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (edit, ver);
            Self {}
        }
    }
}

pub(in crate::plugin_host::ui) fn edit_target<'a>(
    app: &'a mut App,
    plugin: &str,
    index: usize,
    seed: Option<&AuxSeed>,
) -> &'a mut TextEdit {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(seed) = seed
        && crate::plugin_host::aux_windows::is_aux(app)
    {
        return crate::plugin_host::aux_windows::get_or_seed_aux_editor(
            app, plugin, index, &seed.text, seed.anchor, seed.focus, seed.ver,
        );
    }
    let _ = seed;
    crate::plugin_host::editors::note_side_field(app, plugin);
    crate::plugin_host::editors::get_mut(app, plugin, index)
}

pub(in crate::plugin_host::ui) fn notify_aux_or_changed(app: &mut App, plugin: &str, index: usize, tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    if crate::plugin_host::aux_windows::is_aux(app) {
        crate::plugin_host::aux_windows::sync_aux_editor_to_parent(app, plugin, index);
        return;
    }
    input_changed(app, plugin, index, tx);
}

pub(in crate::plugin_host::ui) fn notify_aux_or_submit(
    app: &mut App,
    plugin: &str,
    index: usize,
    on_submit: Option<&rune_psychoscript::Press>,
    tx: &mut Tx,
) {
    #[cfg(not(target_arch = "wasm32"))]
    if crate::plugin_host::aux_windows::is_aux(app) {
        crate::plugin_host::aux_windows::submit_aux_editor_to_parent(app, plugin, index, on_submit.cloned());
        return;
    }
    fire_submit(app, plugin, index, on_submit, tx);
}

pub(in crate::plugin_host::ui) fn notify_aux_or_key(app: &mut App, plugin: &str, index: usize, name: &str, tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    if crate::plugin_host::aux_windows::is_aux(app) {
        crate::plugin_host::aux_windows::key_aux_editor_to_parent(app, plugin, index, name);
        return;
    }
    tx.instant();
    key_pressed(app, plugin, index, name, tx);
}

/// Desktop's `TextInput` over the plugin's editor (`ctx:CreateEditor`). Enter fires the
/// editor's `Submitted` signal and any `onSubmit` handler prop.
pub(super) fn field(a: &mut NodeArgs) -> Result<El, String> {
    let editor = a.data("editor").ok_or("ui.field needs an editor from ctx.CreateEditor")?;
    let raw_id = editor
        .get("id")
        .as_i64()
        .or_else(|| editor.get("id").as_f64().filter(|n| n.is_finite() && *n >= 0.0).map(|n| n as i64));
    let (Some(plugin), Some(index)) = (editor.get("plugin").as_str().map(str::to_owned), raw_id.and_then(|n| usize::try_from(n).ok())) else {
        return Err("ui.field needs an editor from ctx.CreateEditor".into());
    };
    let in_aux = crate::plugin_host::aux_windows::aux_render_context().is_some();
    cx::read(cx::Dep::Editor(plugin.as_str().into(), index));
    cx::with_app(|app| {
        let editors = rune::Tracked::untracked(&app.plugins).editors.borrow();
        let Some(edit) = editors.get(&plugin, index) else { return Ok(el()) };
        let seed = in_aux.then(|| AuxSeed::of(edit, editors.version(&plugin, index)));
        if a.string("variant") == Some("filter") {
            return Ok(filter_field(a, edit, plugin, index, seed));
        }
        if a.string("variant") == Some("bare") {
            return Ok(bare_field(a, edit, plugin, index, seed));
        }
        if a.flag("multiline") || a.flag("lineNumbers") {
            return Ok(crate::plugin_host::ui::code_field::build(a, edit, plugin, index, handed_keys(a), seed));
        }
        let pal = p(a);
        let read_only = a.flag("readOnly");
        let disabled = a.flag("disabled");
        let invalid = a.flag("invalid");
        let described_by = a
            .string("describedBy")
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut input = rune_kit::TextInput::new(edit)
            .placeholder(a.string("placeholder").unwrap_or_default().to_owned())
            .selection_style(pal.field_selection)
            .invalid(invalid)
            .disabled(disabled)
            .read_only(read_only);
        if invalid && let Some(msg) = a.string("error").filter(|s| !s.is_empty()) {
            input = input.description(msg);
        }
        if !read_only && !disabled {
            let edit_plugin = plugin.clone();
            let edit_seed = seed.clone();
            input = input.on_edit(move |app: &mut App| edit_target(app, &edit_plugin, index, edit_seed.as_ref()));
            if seed.is_some() {
                let change_plugin = plugin.clone();
                input = input.on_change(move |app: &mut App, tx: &mut Tx| {
                    notify_aux_or_changed(app, &change_plugin, index, tx);
                });
            }
        }
        if a.string("size") == Some("large") {
            input = input.large();
        } else if a.string("size") == Some("small") {
            input = input.height(24.0);
        }
        if a.flag("mono") {
            input = input.text_style(TextStyle::new(13.0, 440.0).mono().lh(20.0));
        }
        if a.flag("secure") {
            input = input.secure();
        }
        if let Some(name) = a.string("icon") {
            match named_icon(name) {
                rune::IconSource::Static(ic) => input = input.leading_icon(ic),
                rune::IconSource::Dynamic(ic) => {
                    let k = kit(&pal);
                    input = input.leading(rune::icon(ic, k.text_size(16.0)).color(k.c.icon_muted).a11y_hidden());
                }
            }
        }
        if a.flag("clearable") && !disabled && !read_only {
            let clear_plugin = plugin.clone();
            let clear_seed = seed.clone();
            input = input.clear_button().on_action(move |app: &mut App, tx: &mut Tx| {
                tx.instant();
                edit_target(app, &clear_plugin, index, clear_seed.as_ref()).replace_text("");
                if clear_seed.is_some() {
                    notify_aux_or_changed(app, &clear_plugin, index, tx);
                } else {
                    bump_for_plugin(app, &clear_plugin);
                }
            });
        }
        let handed = handed_keys(a);
        let focus_down = a.string("focusDown").map(str::to_owned);
        if !disabled && (!handed.is_empty() || (seed.is_none() && focus_down.is_some())) {
            let key_plugin = plugin.clone();
            let is_aux = seed.is_some();
            input = input.on_key(move |app: &mut App, ev: &KeyEvent, tx: &mut Tx| {
                if !is_aux && crate::plugin_host::editors::is_composing(app, &key_plugin, index) {
                    return false;
                }
                if !is_aux
                    && let Some(target) = focus_down.as_deref()
                    && ev.key == Key::Down
                    && ev.mods == rune::Mods::default()
                {
                    tx.instant();
                    crate::plugin_host::editors::get_mut(app, &key_plugin, index).focused = false;
                    tx.focus(target, true);
                    bump_for_plugin(app, &key_plugin);
                    return true;
                }
                let Some(name) = find_handed_key(&handed, ev) else { return false };
                notify_aux_or_key(app, &key_plugin, index, name, tx);
                true
            });
        }
        if let Some(w) = a.number("w").filter(|w| *w > 0.0) {
            input = input.width(Some(w as f32));
        } else if a.string("w") == Some("full") {
            input = input.width(None);
        }
        input = input.dir(dir(a).unwrap_or(if a.flag("secure") { rune::Direction::Ltr } else { rune::Direction::Auto }));
        if !disabled && !read_only {
            let on_submit_cb = a.press_later("onSubmit");
            input = input.on_submit(move |app: &mut App, tx: &mut Tx| {
                notify_aux_or_submit(app, &plugin, index, on_submit_cb.as_ref(), tx);
            });
        }
        if let Some(on_paste) = a.press_later("onPaste") {
            input = input.on_input_paste(move |app: &mut App, content: &rune::ClipboardContent, tx: &mut Tx| {
                on_paste.run(app, tx, paste_fields(content));
                false
            });
        }
        let mut built = input.build(&kit(&pal));
        if let Some(target) = described_by {
            built = built.described_by(target);
        }
        Ok(built)
    })
    .ok_or_else(|| "ui.field draws only in a render".to_owned())?
}

pub(in crate::plugin_host::ui) fn paste_fields(content: &rune::ClipboardContent) -> Vec<(&'static str, Data)> {
    let mut fields = vec![("hasImage", Data::Bool(content.image().is_some()))];
    let text = content.text();
    if !text.is_empty() {
        fields.push(("text", Data::String(text.to_owned())));
    }
    fields
}

fn bare_field(a: &NodeArgs, edit: &TextEdit, plugin: String, index: usize, seed: Option<AuxSeed>) -> El {
    let pal = p(a);
    let handed = handed_keys(a);
    let is_aux = seed.is_some();
    let (on_edit, on_change, on_submit, on_key) = (plugin.clone(), plugin.clone(), plugin.clone(), plugin);
    let font = if a.flag("mono") {
        TextStyle::new(13.0, 440.0).mono().lh(16.0)
    } else {
        TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04)
    };
    let read_only = a.flag("readOnly");
    let mut input = session_view::style::field(edit, font)
        .single_line()
        .spellcheck(false)
        .placeholder(a.string("placeholder").unwrap_or_default().to_owned(), pal.faint)
        .selection_style(pal.field_selection)
        .color(pal.text)
        .read_only(read_only)
        .grow(1.0)
        .shrink()
        .min_w(0.0);
    if !read_only {
        let on_submit_cb = a.press_later("onSubmit");
        input = input
            .on_edit(move |app: &mut App| edit_target(app, &on_edit, index, seed.as_ref()))
            .on_input_change(move |app: &mut App, tx: &mut Tx| notify_aux_or_changed(app, &on_change, index, tx))
            .on_submit(move |app: &mut App, tx: &mut Tx| {
                notify_aux_or_submit(app, &on_submit, index, on_submit_cb.as_ref(), tx);
            });
    }
    input = input.dir(dir(a).unwrap_or(if a.flag("secure") { rune::Direction::Ltr } else { rune::Direction::Auto }));
    if !read_only
        && let Some(on_paste) = a.press_later("onPaste")
    {
        input = input.on_input_paste(move |app: &mut App, content: &rune::ClipboardContent, tx: &mut Tx| {
            on_paste.run(app, tx, paste_fields(content));
            false
        });
    }
    if !handed.is_empty() || !is_aux {
        input = input.on_input_key(move |app: &mut App, ev: &KeyEvent, tx: &mut Tx| {
            if !is_aux && crate::plugin_host::editors::is_composing(app, &on_key, index) {
                return false;
            }
            if !is_aux && ev.key == Key::Command('v') && !ev.mods.shift && !ev.mods.alt {
                crate::plugin_host::editors::mark_pasted(&on_key, index);
                return false;
            }
            let Some(name) = find_handed_key(&handed, ev) else { return false };
            notify_aux_or_key(app, &on_key, index, name, tx);
            true
        });
    }
    input
}

fn step_filter_highlight(list: &[String], current: Option<&str>, down: bool) -> Option<String> {
    if list.is_empty() {
        return None;
    }
    let cur = current.and_then(|p| list.iter().position(|x| x == p)).unwrap_or(0);
    let next = if down { (cur + 1).min(list.len() - 1) } else { cur.saturating_sub(1) };
    Some(list[next].clone())
}

#[derive(Clone, Copy)]
enum FilterTarget {
    Files,
    Review,
}

impl FilterTarget {
    fn parse(key: &str) -> Option<Self> {
        match key {
            "files-filter" => Some(Self::Files),
            "review-filter" => Some(Self::Review),
            _ => None,
        }
    }

    fn candidates(self, app: &App, sid: &str, query: &str) -> (Vec<String>, Option<String>) {
        match self {
            Self::Files => crate::files::split::ready_module(app).map_or_else(|| (Vec::new(), None), |m| (m.filter_candidates)(app, sid, query)),
            Self::Review => crate::files::split::ready_review_module(app).map_or_else(|| (Vec::new(), None), |m| (m.filter_candidates)(app, sid, query)),
        }
    }

    fn open_match(self, app: &mut App, sid: &str, path: &str, tx: &mut Tx) {
        match self {
            Self::Files => crate::files::split::open_file_or_page(app, path, false, tx),
            Self::Review => crate::files::split::filter_open_review(app, sid, path, tx),
        }
    }

    fn set_highlight(self, app: &mut App, sid: &str, path: Option<String>, tx: Option<&mut Tx>) {
        match self {
            Self::Files => if let Some(m) = crate::files::split::ready_module(app) { (m.filter_set_highlight)(app, sid, path, tx); },
            Self::Review => if let Some(m) = crate::files::split::ready_review_module(app) { (m.filter_set_highlight)(app, sid, path, tx); },
        }
    }
}

pub(crate) fn filter_candidates_impl(app: &App, sid: &str, query: &str) -> (Vec<String>, Option<String>) {
    let list = app.filtered_files(sid, query);
    let cur = app.kernel.slots.get(&crate::files::FILES).sessions.get(sid).and_then(|w| w.highlighted_filter_path.clone());
    (list, cur)
}

pub(crate) fn filter_review_candidates_impl(app: &App, sid: &str, query: &str) -> (Vec<String>, Option<String>) {
    let sr = native::diff::session_review(app, sid);
    (sr.map(|r| r.filtered_paths_cached(query).0.to_vec()).unwrap_or_default(), sr.and_then(|r| r.highlighted_filter_path.clone()))
}

pub(crate) fn filter_open_review_impl(app: &mut App, sid: &str, path: &str, tx: &mut Tx) {
    let mut matched = false;
    native::diff::with_review_mut(app, sid, |sr| { sr.show(path); sr.reveal_in_tree(path, tx); matched = true; });
    if matched { crate::review::request_missing_file_texts(app, sid); }
}

pub(crate) fn filter_set_highlight_impl(app: &mut App, sid: &str, path: Option<String>, tx: Option<&mut Tx>) {
    if app
        .kernel
        .slots
        .try_untracked(&crate::files::FILES)
        .and_then(|f| f.sessions.get(sid))
        .is_some_and(|ws| ws.highlighted_filter_path != path)
        && let Some(ws) = app.kernel.slots.get_mut(&crate::files::FILES).sessions.get_mut(sid)
    {
        ws.highlighted_filter_path.clone_from(&path);
    }
    if let (Some(next), Some(tx)) = (path, tx) { tx.scroll_into_view(format!("ff:{next}")); }
}

pub(crate) fn filter_review_set_highlight_impl(app: &mut App, sid: &str, path: Option<String>, tx: Option<&mut Tx>) {
    native::diff::with_review_mut(app, sid, |sr| { sr.highlighted_filter_path.clone_from(&path); sr.stamp += 1; });
    if let (Some(next), Some(tx)) = (path, tx) { tx.scroll_into_view(format!("rf:{next}")); }
}

fn clear_filter_highlight(app: &mut App, field_key: &str) {
    if let (Some(target), Some(sid)) = (FilterTarget::parse(field_key), app.active_session_id().map(str::to_owned)) {
        target.set_highlight(app, &sid, None, None);
    }
}

fn filter_field(a: &NodeArgs, edit: &TextEdit, plugin: String, index: usize, seed: Option<AuxSeed>) -> El {
    let pal = p(a);
    let placeholder = a.string("placeholder").unwrap_or(opencode_i18n::t!("ui.sessionReviewV2.filterFiles")).to_owned();
    let key = a.string("key").unwrap_or("filter").to_owned();
    if let Some(aux_seed) = seed {
        let on_edit = plugin.clone();
        let on_change = plugin.clone();
        let on_submit_cb = a.press_later("onSubmit");
        let disabled = a.flag("disabled");
        let read_only = a.flag("readOnly");
        let mut ti = rune_kit::TextInput::new(edit)
            .placeholder(placeholder)
            .width(None)
            .height(28.0)
            .disabled(disabled)
            .read_only(read_only)
            .selection_style(pal.field_selection);
        if !disabled && !read_only {
            ti = ti
                .on_edit(move |app: &mut App| edit_target(app, &on_edit, index, Some(&aux_seed)))
                .on_change(move |app: &mut App, tx: &mut Tx| notify_aux_or_changed(app, &on_change, index, tx))
                .on_submit(move |app: &mut App, tx: &mut Tx| notify_aux_or_submit(app, &plugin, index, on_submit_cb.as_ref(), tx));
            if let Some(on_paste) = a.press_later("onPaste") {
                ti = ti.on_input_paste(move |app: &mut App, content: &rune::ClipboardContent, tx: &mut Tx| {
                    on_paste.run(app, tx, paste_fields(content));
                    false
                });
            }
        }
        return ti.build(&kit(&pal)).key(key);
    }
    let (key_sub, key_clear, key_k) = (key.clone(), key.clone(), key.clone());
    let (on_edit, on_submit, on_key, on_clear) = (plugin.clone(), plugin.clone(), plugin.clone(), plugin);
    let on_submit_cb = a.press_later("onSubmit");
    crate::review::chrome::filter_field(
        &pal,
        &key,
        edit,
        &format!("{key}-inner"),
        &placeholder,
        move |app: &mut App| crate::plugin_host::editors::get_mut(app, &on_edit, index),
        move |app: &mut App, tx: &mut Tx| {
            let query = crate::plugin_host::editors::get_mut(app, &on_submit, index).text.trim().to_owned();
            if !query.is_empty()
                && let Some(target) = FilterTarget::parse(&key_sub)
                && let Some(sid) = app.active_session_id().map(str::to_owned)
            {
                let (list, cur) = target.candidates(app, &sid, &query);
                if let Some(path) = cur.filter(|p| list.contains(p)).or_else(|| list.into_iter().next()) {
                    tx.instant();
                    target.open_match(app, &sid, &path, tx);
                    bump_scope(SurfaceScope::Panels);
                    return;
                }
            }
            fire_submit(app, &on_submit, index, on_submit_cb.as_ref(), tx);
        },
        move |app: &mut App, tx: &mut Tx| {
            tx.instant();
            let edit = crate::plugin_host::editors::get_mut(app, &on_clear, index);
            let focused = edit.focused;
            edit.replace_text("");
            edit.focused = focused;
            clear_filter_highlight(app, &key_clear);
            bump_scope(SurfaceScope::Panels);
        },
        false,
        move |app: &mut App, ev: &KeyEvent, tx: &mut Tx| {
            if app.kernel.slots.get(&crate::panels::SIDE).focus.is_quiet() {
                app.kernel.slots.get_mut(&crate::panels::SIDE).focus.wake();
            }
            use crate::keymap::Bind;
            if Bind::TabClose.matches_tx(ev, tx) {
                app.close_tab_key(tx);
                return true;
            }
            if [Bind::TabPrev, Bind::TabNext, Bind::PaneTabPrev, Bind::PaneTabNext].iter().any(|b| b.matches_tx(ev, tx)) {
                return app.panels_key(ev, tx);
            }
            if let Some(step) = opencode_ui::popover::nav_step_tx(ev, false, tx) {
                if crate::plugin_host::editors::is_composing(app, &on_key, index) {
                    return false;
                }
                let query = crate::plugin_host::editors::get_mut(app, &on_key, index).text.trim().to_owned();
                if query.is_empty() {
                    return false;
                }
                let (Some(target), Some(sid)) = (FilterTarget::parse(&key_k), app.active_session_id().map(str::to_owned)) else {
                    return false;
                };
                let (list, cur) = target.candidates(app, &sid, &query);
                if let Some(next) = step_filter_highlight(&list, cur.as_deref(), step > 0) {
                    tx.instant();
                    target.set_highlight(app, &sid, Some(next), Some(tx));
                    bump_scope(SurfaceScope::Panels);
                    return true;
                }
                return false;
            }
            if ev.key != Key::Escape {
                return false;
            }
            tx.instant();
            let edit = crate::plugin_host::editors::get_mut(app, &on_key, index);
            if !edit.text.is_empty() {
                edit.replace_text("");
            }
            clear_filter_highlight(app, &key_k);
            bump_scope(SurfaceScope::Panels);
            true
        },
    )
}