//! The find bar over a file or a diff, built on [`opencode_ui::find_bar`].

use std::rc::Rc;

use opencode_ui::find_bar::{chrome, close_button_shell, input_base, step_button_shell};
use opencode_ui::keymap::{Bind, is_bare_escape};
use opencode_ui::palette::Pal;
use rune::{El, Key, KeyEvent, TextEdit, Tx, col};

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

pub(crate) struct FindBarProps<'a> {
    key: &'static str,
    top: f32,
    input: &'a TextEdit,
    count: usize,
    index: usize,
    spellcheck: bool,
}

pub(crate) trait FindBarOps {
    fn wire_field(&self, field: El) -> El;
    fn wire_step(&self, button: El, forward: bool) -> El;
    fn wire_close(&self, button: El) -> El;
}

const _: Option<&dyn FindBarOps> = None;

struct FindBarHooks<S: 'static> {
    edit: for<'a, 'b> fn(&'a mut S, &'b str) -> &'a mut TextEdit,
    changed: fn(&mut S, &str, &mut Tx),
    step: fn(&mut S, &str, bool, &mut Tx),
    close: fn(&mut S, &str, &mut Tx),
    target: Rc<str>,
}

pub(crate) enum FindKeyAction {
    Ignore,
    Close,
    Step(bool),
}

#[inline]
fn classify_find_key(ev: &KeyEvent, tx: &Tx) -> FindKeyAction {
    #[cfg(target_arch = "wasm32")]
    {
        return crate::core_ops::find_bar_classify_key(ev, tx);
    }
    #[cfg(not(target_arch = "wasm32"))]
    classify_find_key_impl(ev, tx)
}

#[inline(never)]
pub(crate) fn classify_find_key_impl(ev: &KeyEvent, tx: &Tx) -> FindKeyAction {
    if is_bare_escape(ev, tx) {
        return FindKeyAction::Close;
    }
    if Bind::FindNext.matches_tx(ev, tx) {
        return FindKeyAction::Step(true);
    }
    if Bind::FindPrev.matches_tx(ev, tx) {
        return FindKeyAction::Step(false);
    }
    match ev.key {
        Key::Escape => FindKeyAction::Close,
        Key::Enter => FindKeyAction::Step(!ev.mods.shift),
        _ => FindKeyAction::Ignore,
    }
}

#[inline]
fn focus_find_input(edit: &mut TextEdit, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    {
        crate::core_ops::find_bar_focus_input(edit, tx);
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    focus_find_input_impl(edit, tx);
}

#[inline(never)]
pub(crate) fn focus_find_input_impl(edit: &mut TextEdit, tx: &mut Tx) {
    edit.focused = true;
    tx.focus("find-input", false);
}

impl<S: 'static> FindBarOps for FindBarHooks<S> {
    fn wire_field(&self, field: El) -> El {
        let (edit, changed, step, close) = (self.edit, self.changed, self.step, self.close);
        let (t_edit, t_changed, t_key, t_submit) = (
            Rc::clone(&self.target),
            Rc::clone(&self.target),
            Rc::clone(&self.target),
            Rc::clone(&self.target),
        );
        field
            .on_edit(move |s: &mut S| edit(s, &t_edit))
            .on_input_change(move |s: &mut S, tx: &mut Tx| changed(s, &t_changed, tx))
            // The editor receives Escape and ⌘G/⇧⌘G before a pane shortcut. Unless an IME is using
            // it, dismiss or step the owning bar directly.
            .on_input_key(move |s: &mut S, ev, tx| {
                if edit(s, &t_key).is_composing() {
                    return false;
                }
                match classify_find_key(ev, tx) {
                    FindKeyAction::Ignore => false,
                    FindKeyAction::Close => {
                        close(s, &t_key, tx);
                        true
                    }
                    FindKeyAction::Step(forward) => {
                        step(s, &t_key, forward, tx);
                        true
                    }
                }
            })
            .on_submit(move |s: &mut S, tx: &mut Tx| step(s, &t_submit, true, tx))
    }

    fn wire_step(&self, button: El, forward: bool) -> El {
        let (edit, step, target) = (self.edit, self.step, Rc::clone(&self.target));
        button.on_press(move |s: &mut S, tx: &mut Tx| {
            focus_find_input(edit(s, &target), tx);
            step(s, &target, forward, tx);
        })
    }

    fn wire_close(&self, button: El) -> El {
        let (close, target) = (self.close, Rc::clone(&self.target));
        button.on_press(move |s: &mut S, tx: &mut Tx| close(s, &target, tx))
    }
}

/// The bar, pinned in the view it searches: `count` matches with `index` lit.
#[inline]
pub fn find_bar<S: 'static>(p: &Pal, input: &TextEdit, count: usize, index: usize, spellcheck: bool, bar: FindBar<S>) -> El {
    let hooks = FindBarHooks {
        edit: bar.edit,
        changed: bar.changed,
        step: bar.step,
        close: bar.close,
        target: Rc::from(bar.target),
    };
    let props = FindBarProps { key: bar.key, top: bar.top, input, count, index, spellcheck };
    find_bar_inner(p, &props, &hooks)
}

#[inline]
fn find_bar_inner(p: &Pal, props: &FindBarProps<'_>, ops: &dyn FindBarOps) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        return crate::core_ops::find_bar_inner(p, props, ops);
    }
    #[cfg(not(target_arch = "wasm32"))]
    find_bar_inner_impl(p, props, ops)
}

#[inline(never)]
pub(crate) fn find_bar_inner_impl(p: &Pal, props: &FindBarProps<'_>, ops: &dyn FindBarOps) -> El {
    let enabled = props.count > 0;
    let focused = props.input.focused;
    let count_text = (!props.input.text.is_empty()).then(|| {
        let shown = if props.count > 0 { props.index + 1 } else { 0 };
        format!("{shown}/{}", props.count)
    });
    let field = ops.wire_field(input_base(
        p,
        "find",
        props.input,
        opencode_i18n::t!("ui.fileSearch.placeholder"),
        props.spellcheck,
    ));
    let step_btn = |up: bool| {
        let button = step_button_shell(p, "find", up, enabled);
        if enabled { ops.wire_step(button, !up) } else { button }
    };
    let prev = step_btn(true);
    let next = step_btn(false);
    let close_btn = ops.wire_close(close_button_shell(p, "find"));
    chrome(p, props.key, "find", Some(props.top), focused, count_text, field, [prev, next], close_btn)
}

/// `content` with the find bar over its top right.
///
/// Keeps `find-host` mounted whether `bar` is open or closed so toggling Find never changes
/// `content`'s ancestor path, `NodeId`, or `ScrollState`.
#[inline]
pub fn over(content: El, bar: Option<El>) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        return crate::core_ops::find_bar_over(content, bar);
    }
    #[cfg(not(target_arch = "wasm32"))]
    over_impl(content, bar)
}

pub(crate) fn over_impl(content: El, bar: Option<El>) -> El {
    col()
        .key("find-host")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(content)
        .children(bar)
}
