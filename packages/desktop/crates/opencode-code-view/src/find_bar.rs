//! The find bar over a file or a diff, built on [`opencode_ui::find_bar`].

use opencode_ui::find_bar::{chrome, close_button_shell, input_base, step_button_shell};
use opencode_ui::keymap::{Bind, is_bare_escape};
use opencode_ui::palette::Pal;
use rune::{El, Key, TextEdit, Tx, col};

/// What the bar does to the view it searches.
pub struct FindBar<S: 'static> {
    pub key: &'static str,
    /// Where its top sits in the view: 8 pt inside a plain scroll view, or under a sticky header.
    pub top: f32,
    pub edit: for<'a, 'b> fn(&'a mut S, &'b str) -> &'a mut TextEdit,
    /// The field's text changed: find it now, in the keystroke's own frame.
    pub changed: fn(&mut S, &str, &mut Tx),
    pub step: fn(&mut S, &str, bool, &mut Tx),
    pub close: fn(&mut S, &str, &mut Tx),
    /// Which view's: handed back to `edit`, `changed`, `step` and `close`.
    pub target: String,
}

/// The bar, pinned in the view it searches: `count` matches with `index` lit.
pub fn find_bar<S: 'static>(p: &Pal, input: &TextEdit, count: usize, index: usize, spellcheck: bool, bar: FindBar<S>) -> El {
    let FindBar { key, top, edit, changed, step, close, target } = bar;
    let enabled = count > 0;
    let focused = input.focused;
    let count_text = (!input.text.is_empty()).then(|| {
        let shown = if count > 0 { index + 1 } else { 0 };
        format!("{shown}/{count}")
    });
    let (t_edit, t_prev, t_next, t_close, t_submit, t_changed) = (
        target.clone(),
        target.clone(),
        target.clone(),
        target.clone(),
        target.clone(),
        target,
    );
    let t_key = t_close.clone();
    let field = input_base(p, "find", input, opencode_i18n::t!("ui.fileSearch.placeholder"), spellcheck)
        .on_edit(move |s: &mut S| edit(s, &t_edit))
        .on_input_change(move |s: &mut S, tx: &mut Tx| changed(s, &t_changed, tx))
        // The editor receives Escape and ⌘G/⇧⌘G before a pane shortcut. Unless an IME is using
        // it, dismiss or step the owning bar directly.
        .on_input_key(move |s: &mut S, ev, tx| {
            if edit(s, &t_key).is_composing() {
                return false;
            }
            if is_bare_escape(ev, tx) {
                close(s, &t_key, tx);
                return true;
            }
            if Bind::FindNext.matches_tx(ev, tx) {
                step(s, &t_key, true, tx);
                return true;
            }
            if Bind::FindPrev.matches_tx(ev, tx) {
                step(s, &t_key, false, tx);
                return true;
            }
            if !matches!(ev.key, Key::Enter | Key::Escape) {
                return false;
            }
            if ev.key == Key::Escape {
                close(s, &t_key, tx);
            } else {
                step(s, &t_key, !ev.mods.shift, tx);
            }
            true
        })
        .on_submit(move |s: &mut S, tx: &mut Tx| step(s, &t_submit, true, tx));
    let prev = {
        let b = step_button_shell(p, "find", true, enabled);
        if enabled {
            b.on_press(move |s: &mut S, tx: &mut Tx| {
                edit(s, &t_prev).focused = true;
                tx.focus("find-input", false);
                step(s, &t_prev, false, tx);
            })
        } else {
            b
        }
    };
    let next = {
        let b = step_button_shell(p, "find", false, enabled);
        if enabled {
            b.on_press(move |s: &mut S, tx: &mut Tx| {
                edit(s, &t_next).focused = true;
                tx.focus("find-input", false);
                step(s, &t_next, true, tx);
            })
        } else {
            b
        }
    };
    let close_btn = close_button_shell(p, "find").on_press(move |s: &mut S, tx: &mut Tx| close(s, &t_close, tx));
    chrome(p, key, "find", Some(top), focused, count_text, field, [prev, next], close_btn)
}

/// `content` with the find bar over its top right.
///
/// Keeps `find-host` mounted whether `bar` is open or closed so toggling Find never changes
/// `content`'s ancestor path, `NodeId`, or `ScrollState`.
pub fn over(content: El, bar: Option<El>) -> El {
    col()
        .key("find-host")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(content)
        .children(bar)
}
