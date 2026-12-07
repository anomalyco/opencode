//! Finding text in a terminal's screen and scrollback: Ctrl+F (⌘F), or Ctrl+Shift+F while a
//! program runs full screen (it keeps Ctrl+F: vim and less page with it). The bar matches the
//! session's Find bar (`240 × 28 pt`, `r6` surface, `20 × 20 r4` step and close buttons) and sits
//! at the pane's top right; the worker runs libghostty-vt's own search (`crates/terminal/src/find.rs`),
//! so it follows output as it arrives. Enter / ⌘G goes to the next older match, Shift+Enter / ⇧⌘G
//! to the newer one, Escape closes.

use opencode_ui::focus::FocusExt;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::style::{INSTANT, UI};
use rune::{El, Key, KeyEvent, Shadow, TextEdit, TextStyle, Transition, Tx, icon, row, text};
use rune_theme_opencode::icons as ic;
use terminal::TerminalSnapshot;

use crate::{TerminalSurfaceHost, TerminalTab, ops};

const COUNT: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0).features("\"tnum\"");

/// Opens terminal `tid`'s find bar with the keyboard in it, holding the selection as its query
/// when there's a short one.
pub fn open(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str) {
    let Some(t) = ops::terminal_tab_mut(host, wk, tid) else { return };
    let mut field = t.find.take().unwrap_or_default();
    if let Some(sel) = t.session.selected_text().filter(|s| !s.contains('\n') && s.len() <= 200) {
        field = TextEdit::new(sel);
        t.session.find(Some(field.text.clone()));
    }
    field.focused = true;
    t.find = Some(field);
}

fn close(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, tx: &mut Tx) {
    tx.instant();
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        t.find = None;
        t.session.find(None);
    }
    ops::focus_terminal_surface(host);
}

fn step(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, older: bool, tx: &mut Tx) {
    tx.instant();
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        if let Some(field) = t.find.as_mut() {
            field.focused = true;
        }
        t.session.find_step(older);
    }
    tx.focus("terminal-find-input", false);
}

fn on_change(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, tx: &mut Tx) {
    tx.instant();
    if let Some(t) = ops::terminal_tab_mut(host, wk, tid) {
        let needle = t.find.as_ref().map(|f| f.text.clone());
        t.session.find(needle);
    }
}

fn key(host: &mut dyn TerminalSurfaceHost, wk: &str, tid: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(t) = ops::terminal_tab_mut(host, wk, tid) else { return false };
    if t.find.as_ref().is_some_and(TextEdit::is_composing) {
        return false;
    }
    if Bind::FindNext.matches_tx(ev, tx) {
        tx.instant();
        t.session.find_step(true);
        return true;
    }
    if Bind::FindPrev.matches_tx(ev, tx) {
        tx.instant();
        t.session.find_step(false);
        return true;
    }
    let m = ev.mods;
    match ev.key {
        Key::Escape => {
            close(host, wk, tid, tx);
            true
        }
        Key::Enter | Key::Down | Key::Up if !m.alt && !m.cmd && !m.ctrl => {
            tx.instant();
            // Older output is up the screen: Enter and Down go there, as from a prompt.
            t.session.find_step(!(m.shift || ev.key == Key::Up));
            true
        }
        _ => false,
    }
}

/// The bar over terminal `tab`, while it's open.
pub fn bar<H: TerminalSurfaceHost + 'static>(
    p: &Pal,
    wk: &str,
    tab: &TerminalTab,
    snap: &TerminalSnapshot,
) -> Option<El> {
    let field = tab.find.as_ref()?;
    let view = snap.find.as_ref();
    let total = view.map_or(0, |v| v.total);
    let count = (!field.text.is_empty()).then(|| {
        let shown = view.and_then(|v| v.selected).map_or(0, |i| i + 1);
        text(format!("{shown}/{total}")).key("terminal-find-count").font(COUNT).color(p.muted)
    });
    let (wk_edit, tid_edit) = (wk.to_owned(), tab.id.clone());
    let (wk_change, tid_change) = (wk.to_owned(), tab.id.clone());
    let (wk_key, tid_key) = (wk.to_owned(), tab.id.clone());
    let (wk_prev, tid_prev) = (wk.to_owned(), tab.id.clone());
    let (wk_next, tid_next) = (wk.to_owned(), tab.id.clone());
    let (wk_close, tid_close) = (wk.to_owned(), tab.id.clone());
    let input = field_shell(p, field)
        .on_edit(move |s: &mut H| s.terminal_mut().find_field_mut(&wk_edit, &tid_edit))
        .on_input_change(move |s: &mut H, tx: &mut Tx| on_change(s, &wk_change, &tid_change, tx))
        .on_input_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| key(s, &wk_key, &tid_key, ev, tx));
    let enabled = total > 0;
    let prev_btn = {
        let b = step_button_shell(p, true, enabled);
        if enabled {
            b.on_press_tx(move |s: &mut H, tx: &mut Tx| step(s, &wk_prev, &tid_prev, false, tx))
        } else {
            b
        }
    };
    let next_btn = {
        let b = step_button_shell(p, false, enabled);
        if enabled {
            b.on_press_tx(move |s: &mut H, tx: &mut Tx| step(s, &wk_next, &tid_next, true, tx))
        } else {
            b
        }
    };
    let close_btn = close_button_shell(p)
        .on_press_tx(move |s: &mut H, tx: &mut Tx| close(s, &wk_close, &tid_close, tx));
    Some(bar_shell(p, field.focused, input, count, [prev_btn, next_btn], close_btn))
}

fn field_shell(p: &Pal, field: &TextEdit) -> El {
    opencode_ui::style::field(field, UI.lh(20.0))
        .key("terminal-find-input")
        .single_line()
        .truncate_fade()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(p.text)
        .placeholder(opencode_i18n::t!("rune.terminal.find"), p.faint)
        .caret(p.text, p.selection)
        .selection_style(p.field_selection)
}

fn step_button_shell(p: &Pal, up: bool, enabled: bool) -> El {
    let (key, label, bind) = if up {
        ("terminal-find-prev", opencode_i18n::t!("ui.fileSearch.previousMatch"), Bind::FindPrev)
    } else {
        ("terminal-find-next", opencode_i18n::t!("ui.fileSearch.nextMatch"), Bind::FindNext)
    };
    let glyph = icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted);
    let glyph = if up { glyph.icon_rotation(std::f32::consts::PI) } else { glyph };
    let b = row()
        .key(key)
        .role("button")
        .label_static(label)
        .help(label)
        .help_keys(bind.keycaps())
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .preserve_focus_on_press(true)
        .child(glyph);
    if enabled {
        b.focus_inset(p).hover(p.hover).press(p.pressed).hover_motion(INSTANT, INSTANT)
    } else {
        b.opacity(0.4).disabled(true).focusable(false)
    }
}

fn close_button_shell(p: &Pal) -> El {
    let close_label = opencode_i18n::t!("ui.common.close");
    row()
        .key("terminal-find-close")
        .role("button")
        .label_static(close_label)
        .help(close_label)
        .help_keys([opencode_i18n::t!("common.key.esc")])
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .child(icon(&ic::XMARK_SMALL, 16.0).color(p.icon_muted))
}

fn bar_shell(p: &Pal, focused: bool, input: El, count: Option<El>, steps: [El; 2], close_btn: El) -> El {
    let bar = row().key("terminal-find");
    let bar = match opencode_ui::palette::kit(p).forced {
        Some(highlight) => {
            let bar = bar.box_shadow(Shadow { spread: 1.0, color: p.text, ..Shadow::default() });
            if focused { bar.outline(2.0, 2.0, highlight) } else { bar }
        }
        None if focused => bar
            .elevate(p.floating)
            .box_shadow(Shadow { spread: 1.0, color: p.v2.border_focus, ..Shadow::default() }),
        None => bar.elevate(p.floating),
    };
    bar.transition(Transition::none())
        .pin(None, Some(8.0), Some(8.0), None)
        .h(28.0)
        .w(240.0)
        .pl(8.0)
        .pr(4.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(p.bg_base)
        .child(
            row()
                .key("terminal-find-value")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.icon_muted))
                .child(input),
        )
        .children(count)
        .child(row().key("terminal-find-actions").center_y().children(steps).child(close_btn))
}
