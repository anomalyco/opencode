//! The narrow window's Files view (`gui-plugins/src/file/mobile.tsx`): a 40 pt header with All
//! files and a tab per open file, over the file tree at the panel's full width while browsing,
//! or the open file.

use std::rc::Rc;

use opencode_code_view::notes::LineNotes;
use opencode_i18n::t;
use opencode_ui::popup::PopupHost;
use rune::{Color, El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::Pal;
use opencode_ui::style::INSTANT;
use opencode_ui::tab::TabExt;

use crate::data::{file_tab_key, file_tab_path};
use crate::{FilesHost, ops, view, viewer};

/// What a session's Files view shows: the tree (All files), or its selected file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NarrowFiles {
    /// The selected file tab, or the tree while none is open.
    #[default]
    File,
    /// All files: the tree, whatever is open.
    Browse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NarrowFilesEvent {
    AllFiles,
    /// A file was opened or a file tab picked.
    Opened,
}

impl NarrowFiles {
    pub fn step(self, event: NarrowFilesEvent) -> NarrowFiles {
        match event {
            NarrowFilesEvent::AllFiles => NarrowFiles::Browse,
            NarrowFilesEvent::Opened => NarrowFiles::File,
        }
    }
}

/// `button-v2` small: 13 / 20 at 530.
const BUTTON: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0);
/// `tabs-v2-trigger`: 13 / 16 at 440, -0.04 tracking.
const TAB: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

fn on_all_files_press(host: &mut dyn FilesHost, sid: &str, tx: &mut Tx) {
    tx.instant();
    let ws = host.files_mut().sessions.entry(sid.to_owned()).or_default();
    ws.narrow = ws.narrow.step(NarrowFilesEvent::AllFiles);
}

fn on_tab_press(host: &mut dyn FilesHost, sid: &str, tab_id: &str, tx: &mut Tx) {
    tx.instant();
    if let Some(path) = file_tab_path(tab_id) {
        ops::open_workspace_file_for_session(host, sid, &path, false, None, false, tx);
    }
}

fn on_tab_close(host: &mut dyn FilesHost, sid: &str, tab_id: &str, tx: &mut Tx) {
    if let Some(path) = file_tab_path(tab_id).filter(|_| host.active_session_id() == Some(sid)) {
        host.close_side_tab(&file_tab_key(&path), tx);
    }
}

pub fn view<H: FilesHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    sid: &str,
    project_id: &str,
    width: f32,
    notes: Option<Rc<dyn LineNotes<H>>>,
) -> El {
    let ws = s.files().session_or_empty(sid);
    let (opened, active) = s.session_open_file_tabs(sid);
    let selected = active
        .and_then(|act| opened.iter().find(|id| *id == &act).cloned())
        .or_else(|| opened.first().cloned());
    let browsing = ws.narrow == NarrowFiles::Browse || selected.is_none();
    let title = s
        .project_title(project_id)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| t!("rune.files.workspace").into());
    let body = if browsing {
        view::files_sidebar(s, p, sid, &title, ws, None, width)
    } else {
        let path = selected.as_deref().and_then(file_tab_path);
        viewer::files_main(s, p, sid, &title, ws, path.as_deref(), false, false, notes)
    };
    col()
        .key("narrow-files")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(header::<H>(p, sid, &opened, selected.as_deref().filter(|_| !browsing)))
        .child(col().key("narrow-files-body").w_full().grow(1.0).min_h(0.0).child(body))
}

/// Formats `"{prefix}{value}"` into a 256-byte stack buffer, replacing ASCII `/`, `\`, and `:`
/// with `_`, falling back to a single heap `String` when the combined length exceeds 256 bytes.
fn with_sanitized_key<R>(prefix: &str, value: &str, f: impl FnOnce(&str) -> R) -> R {
    let total = prefix.len().checked_add(value.len());
    if let Some(len) = total
        && len <= 256
    {
        let mut buf = [0u8; 256];
        buf[..prefix.len()].copy_from_slice(prefix.as_bytes());
        for (dst, &b) in buf[prefix.len()..len].iter_mut().zip(value.as_bytes()) {
            *dst = match b {
                b'/' | b'\\' | b':' => b'_',
                _ => b,
            };
        }
        if let Ok(s) = std::str::from_utf8(&buf[..len]) {
            return f(s);
        }
    }
    let mut owned = total.map_or_else(String::new, String::with_capacity);
    owned.push_str(prefix);
    for ch in value.chars() {
        owned.push(match ch {
            '/' | '\\' | ':' => '_',
            _ => ch,
        });
    }
    f(&owned)
}

/// `session-mobile-files-header`: All files (`Button` small ghost, `mx-2`), then the open files
/// as line tabs, under the strip's 1 px `border-base` rule.
fn header<H: FilesHost + 'static>(p: &Pal, sid: &str, opened: &[String], selected: Option<&str>) -> El {
    let all = {
        let sid = sid.to_owned();
        row()
            .key("narrow-files-all")
            .role("button")
            .label_static(t!("plugin.file.tree.all"))
            .h(24.0)
            .mx(8.0)
            .px(9.0)
            .center_y()
            .radius(4.0)
            .hover(p.hover)
            .hover_motion(INSTANT, INSTANT)
            .on_press(move |s: &mut H, tx: &mut Tx| on_all_files_press(s, &sid, tx))
            .child(text(t!("plugin.file.tree.all")).font(BUTTON).color(p.text))
    };
    let tabs = opened.iter().fold(
        row().key("narrow-files-tabs").h_full().gap(6.0).grow(1.0).min_w(0.0).scroll_x(),
        |strip, id| {
            let on = selected == Some(id.as_str());
            let name = file_tab_path(id)
                .map(|path| opencode_kit::path::basename(&path).to_owned())
                .unwrap_or_default();
            let (pick, close, mid, sid) = (id.clone(), id.clone(), id.clone(), sid.to_owned());
            let (sid2, sid3) = (sid.clone(), sid.clone());
            strip.child(
                with_sanitized_key("narrow-files-tab-", id, |k| row().key(k))
                    .role("tab")
                    .label(name.clone())
                    .focus_selected(on)
                    .h_full()
                    .max_w(192.0)
                    .gap(4.0)
                    .center_y()
                    .hover_group()
                    .closable_tab(move |s: &mut H, tx: &mut Tx| on_tab_close(s, &sid3, &mid, tx))
                    .on_press(move |s: &mut H, tx: &mut Tx| on_tab_press(s, &sid, &pick, tx))
                    .child(
                        el().key("rule")
                            .pin(Some(0.0), None, Some(0.0), Some(0.0))
                            .h(1.0)
                            .fill(if on { p.faint } else { Color::TRANSPARENT }),
                    )
                    .child(
                        row()
                            .h_full()
                            .padding(6.0)
                            .center_y()
                            .min_w(0.0)
                            .child(
                                text(opencode_ui::one_line::one_line(&name).into_owned())
                                    .font(TAB)
                                    .color(if on { p.text } else { p.muted })
                                    .group_color(p.text)
                                    .truncate(),
                            ),
                    )
                    .child(
                        row()
                            .key("close")
                            .role("button")
                            .label_static(t!("common.closeTab"))
                            .size(20.0, 20.0)
                            .ml(-5.0)
                            .center()
                            .hover_group()
                            .on_press(move |s: &mut H, tx: &mut Tx| on_tab_close(s, &sid2, &close, tx))
                            .child(icon(&ic::XMARK_SMALL, 14.0).color(p.faint)),
                    ),
            )
        },
    );
    row()
        .key("narrow-files-header")
        .w_full()
        .h(40.0)
        .min_h(40.0)
        .center_y()
        .child(all)
        .child(
            row()
                .key("narrow-files-strip")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .child(el().key("rule").pin(Some(-8.0), None, Some(-8.0), Some(0.0)).h(1.0).fill(p.border))
                .child(tabs),
        )
}
