//! Built-in `@rune/ui` constructors (`box`, `row`, `col`, `spacer`, `text`, `hex`) and children decoding.

use std::rc::Rc;

use crate::bridge::{DirectArgs, HostCtx, Key, Val};
use rune::{El, col, el, row, spacer, text};

use super::props::{self, Atom, Props, Value};
use super::{Callback, Env, Frame, Reuse, Slots, top, unwrap_handle, wrap_handle};

type BuiltinFn = fn(&mut HostCtx<'_>, DirectArgs<'_>) -> Result<Val, Val>;

/// Installs built-in constructors onto the `@rune/ui` module object.
pub(crate) fn install_builtins(ctx: &mut HostCtx<'_>, ui: Val) {
    let fns: [(&str, BuiltinFn); 8] = [
        ("row", ui_row),
        ("col", ui_col),
        ("box", ui_box),
        ("spacer", ui_spacer),
        ("text", ui_text),
        ("virtualList", super::rows::ui_virtual_list),
        ("each", super::view::ui_each),
        ("hex", ui_hex),
    ];
    for (name, f) in fns {
        let k = ctx.key(name);
        let fn_val = ctx.new_local_fn(name, f);
        ctx.obj_set(ui, k, fn_val);
    }
}

fn ui_hex(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let v = args.get(0);
    let owned = props::read(ctx, v);
    let ok = matches!(
        owned.as_ref(),
        Value::Str(s) if s.starts_with('#') && matches!(s.len(), 7 | 9) && rune::color::hex(s).is_some()
    );
    if !ok {
        return Err(ctx.error("ui.hex needs \"#RRGGBB\" or \"#RRGGBBAA\""));
    }
    Ok(v)
}

fn ui_row(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, row, 0)
}

fn ui_col(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, col, 1)
}

fn ui_box(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, el, 2)
}

fn ui_spacer(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    container(ctx, args, spacer, 3)
}

enum Base {
    Box(fn() -> El, u8),
    Text(String),
}

#[derive(Clone, Copy)]
struct Layers {
    style: Option<Val>,
    props: Option<Val>,
}

impl Layers {
    const NONE: Layers = Layers { style: None, props: None };

    fn one(v: Val) -> Self {
        Layers { style: Some(v), props: None }
    }
}

/// `ui.row(props?, children?)`, `ui.row(style, props?, children?)`, or `ui.row(children)`.
fn container(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    base: fn() -> El,
    kind: u8,
) -> Result<Val, Val> {
    let a0 = args.get(0);
    let a1 = args.get(1);
    let a2 = args.get(2);
    let (layers, children) = match (
        is_props_obj(ctx, a0),
        is_props_obj(ctx, a1),
        ctx.is_array(a0),
        ctx.is_array(a1),
        ctx.is_array(a2),
    ) {
        (true, true, _, _, true) => (Layers { style: Some(a0), props: Some(a1) }, Some(a2)),
        (true, false, _, false, true) if a1.is_nullish() => (Layers::one(a0), Some(a2)),
        (true, true, _, _, false) => (Layers { style: Some(a0), props: Some(a1) }, None),
        (true, false, _, true, _) => (Layers::one(a0), Some(a1)),
        (true, false, _, false, _) => (Layers::one(a0), None),
        (false, _, true, _, _) => (Layers::NONE, Some(a0)),
        (false, _, false, true, _) if a0.is_nullish() => (Layers::NONE, Some(a1)),
        _ => (Layers::NONE, None),
    };
    build(ctx, Base::Box(base, kind), layers, children).map_err(|msg| ctx.error(&msg))
}

/// `ui.text(content, props?, ...values)` or `ui.text(content, style, props?, ...values)`.
fn ui_text(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let a1 = args.get(1);
    let a2 = args.get(2);
    let (layers, values_start) = match (is_props_obj(ctx, a1), is_props_obj(ctx, a2)) {
        (true, true) => (Layers { style: Some(a1), props: Some(a2) }, 3),
        (true, false) if a2.is_nullish() && args.len() > 3 => (Layers::one(a1), 3),
        (true, false) => (Layers::one(a1), 2),
        (false, true) if a1.is_nullish() => (Layers::one(a2), 3),
        (false, false) if a1.is_nullish() && args.len() > 2 => (Layers::NONE, 2),
        _ => (Layers::NONE, 1),
    };
    let text_str = words(ctx, args, values_start).map_err(|msg| ctx.error(&msg))?;
    build(ctx, Base::Text(text_str), layers, None).map_err(|msg| ctx.error(&msg))
}

/// Interpolates `{1}`, `{2}`... placeholders in argument 0 from arguments starting at `values_start`.
fn words(ctx: &HostCtx<'_>, args: DirectArgs<'_>, values_start: usize) -> Result<String, String> {
    let content = props::read(ctx, args.get(0));
    let template = match content.as_ref() {
        Value::Str(s) => s,
        Value::Num(n) => return Ok(props::format_num(n)),
        other => return Err(format!("ui.text needs a string, got {}", props::name(other))),
    };
    if args.len() <= values_start {
        return Ok(template.to_owned());
    }
    let count = args.len() - values_start;
    let mut out = String::with_capacity(template.len() + 8 * count);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || after.as_bytes().get(digits) != Some(&b'}') {
            out.push('{');
            rest = after;
            continue;
        }
        let written = &after[..digits];
        let at = written
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|k| values_start.checked_add(k))
            .filter(|&at| at < args.len());
        let Some(at) = at else {
            return Err(format!("ui.text: {{{written}}} has no value"));
        };
        match props::read(ctx, args.get(at)).as_ref() {
            Value::Str(s) => out.push_str(s),
            Value::Num(n) => props::push_num(&mut out, n),
            other => {
                return Err(format!(
                    "ui.text: {{{written}}} must be a string or a number, got {}",
                    props::name(other)
                ));
            }
        }
        rest = &after[digits + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Whether `v` is a props object (plain object, not an array, not nullish).
#[inline]
pub(crate) fn is_props_obj(ctx: &HostCtx<'_>, v: Val) -> bool {
    ctx.is_plain_object(v)
}

fn build(
    ctx: &mut HostCtx<'_>,
    base: Base,
    layers: Layers,
    children: Option<Val>,
) -> Result<Val, String> {
    let Some(handle_info) = top(|frame| -> Result<(u64, Key), String> {
        let is_text = matches!(base, Base::Text(_));
        let kind = match base {
            Base::Box(_, kind) => kind,
            Base::Text(_) => u8::MAX,
        };
        let Frame { arena, attach, env } = frame;
        let template = layers
            .style
            .filter(|&s| ctx.obj_is_frozen(s))
            .and_then(|s| ctx.obj_id(s).map(|id| (id, kind)));
        let reused = template.and_then(|key| env.templates.borrow().get(key, env, layers.props.is_some()));

        let (slot, pending) = match reused {
            Some(Reuse::Whole(mut el)) => {
                if let Base::Text(s) = base {
                    el.set_content(s);
                }
                (arena.alloc(el)?, None)
            }
            Some(Reuse::Under(mut el, mut p)) => {
                if let Base::Text(s) = base {
                    el.set_content(s);
                }
                let slot = arena.alloc(el)?;
                let press = decode_props(ctx, layers.props, env, is_text, &mut p, arena.get_mut(slot))?;
                (slot, Some((p, press)))
            }
            None => {
                let slot = arena.alloc(match base {
                    Base::Box(f, _) => f(),
                    Base::Text(s) => text(s).dir(rune::Direction::Auto),
                })?;
                let mut p = Props::new(env);
                if template.is_some() {
                    *env.recording.borrow_mut() = Some(Vec::new());
                }
                let decoded = decode_props(ctx, layers.style, env, is_text, &mut p, arena.get_mut(slot));
                let colors = env.recording.take();
                let mut press = decoded?;
                if let (Some(key), Some(style_val), Some(colors), None, None, false) = (
                    template,
                    layers.style,
                    colors,
                    &press,
                    p.on_hover.as_ref().or(p.on_middle_press.as_ref()).or(p.on_scroll.as_ref()),
                    p.uncacheable,
                ) {
                    let mut under = arena.get_mut(slot).clone();
                    if is_text {
                        under.set_content(String::new());
                    }
                    let mut finished = under.clone();
                    p.clone().finish(&mut finished, env, is_text, None, attach);
                    env.templates
                        .borrow_mut()
                        .put(ctx, style_val, key, env, finished, under, p.clone(), colors);
                }
                if let Some(own) = decode_props(ctx, layers.props, env, is_text, &mut p, arena.get_mut(slot))? {
                    press = Some(own);
                }
                (slot, Some((p, press)))
            }
        };

        if let Some(children_arr) = children {
            let (slots, el) = arena.split(slot);
            let mut failed = None;
            el.extend_children(Children::new(ctx, children_arr, slots, env, &mut failed));
            if let Some(message) = failed {
                return Err(message);
            }
        }
        if let Some((p, press)) = pending {
            p.finish(arena.get_mut(slot), env, is_text, press, attach);
        }
        Ok((arena.handle(slot), env.keys.el_handle))
    }) else {
        return Err("ui nodes can only be built while rendering".into());
    };
    let (handle, handle_key) = handle_info?;
    Ok(wrap_handle(ctx, handle_key, handle))
}

/// Decodes an optional props object onto `el` and returns its pinned `onPress` callback if set.
fn decode_props(
    ctx: &mut HostCtx<'_>,
    props_val: Option<Val>,
    env: &Env,
    is_text: bool,
    p: &mut Props,
    el: &mut El,
) -> Result<Option<Rc<Callback>>, String> {
    let Some(obj) = props_val else {
        return Ok(None);
    };
    let mut press_val: Option<Val> = None;
    let mut hover_val: Option<Val> = None;
    let mut middle_val: Option<Val> = None;
    let mut scroll_val: Option<Val> = None;
    let mut err: Option<String> = None;

    ctx.obj_for_each_key(obj, |key, name, val| {
        if err.is_some() {
            return;
        }
        match key.and_then(|k| env.keys.atom(k)) {
            Some(Atom::OnPress) => match props::read(ctx, val).as_ref() {
                Value::Func => press_val = Some(val),
                Value::Nil => {}
                other => err = Some(format!("onPress must be a function, got {}", props::name(other))),
            },
            Some(Atom::OnHover) => match props::read(ctx, val).as_ref() {
                Value::Func => hover_val = Some(val),
                Value::Nil => {}
                other => err = Some(format!("onHover must be a function, got {}", props::name(other))),
            },
            Some(Atom::OnMiddlePress) => match props::read(ctx, val).as_ref() {
                Value::Func => middle_val = Some(val),
                Value::Nil => {}
                other => err = Some(format!("onMiddlePress must be a function, got {}", props::name(other))),
            },
            Some(Atom::OnScroll) => match props::read(ctx, val).as_ref() {
                Value::Func => scroll_val = Some(val),
                Value::Nil => {}
                other => err = Some(format!("onScroll must be a function, got {}", props::name(other))),
            },
            Some(atom) => {
                if let Err(e) = p.decode_val(el, ctx, atom, val, env, is_text) {
                    err = Some(e);
                }
            }
            None => {
                if let Err(e) = super::unknown_prop(env, None, name) {
                    err = Some(e);
                }
            }
        }
    });

    if let Some(e) = err {
        return Err(e);
    }
    if let Some(v) = hover_val {
        p.on_hover = env.reference(ctx, v);
    }
    if let Some(v) = middle_val {
        p.on_middle_press = env.reference(ctx, v);
    }
    if let Some(v) = scroll_val {
        p.on_scroll = env.reference(ctx, v);
    }
    Ok(press_val.and_then(|v| env.reference(ctx, v)))
}

/// Takes elements from a children array; strings/numbers become text, nullish/false are skipped.
pub(crate) fn take_children(ctx: &HostCtx<'_>, arr: Val, frame: &mut Frame) -> Result<Vec<El>, String> {
    let mut failed = None;
    let Frame { arena, env, .. } = frame;
    let out: Vec<El> = Children::new(ctx, arr, arena.all(), env, &mut failed).collect();
    failed.map_or(Ok(out), Err)
}

pub(crate) struct Children<'a, 'ctx> {
    ctx: &'a HostCtx<'ctx>,
    arr: Val,
    next: usize,
    len: usize,
    slots: Slots<'a>,
    env: &'a Env,
    failed: &'a mut Option<String>,
}

impl<'a, 'ctx> Children<'a, 'ctx> {
    fn new(
        ctx: &'a HostCtx<'ctx>,
        arr: Val,
        slots: Slots<'a>,
        env: &'a Env,
        failed: &'a mut Option<String>,
    ) -> Self {
        let len = ctx.array_len(arr).unwrap_or(0);
        Children { ctx, arr, next: 0, len, slots, env, failed }
    }
}

impl Iterator for Children<'_, '_> {
    type Item = El;

    fn next(&mut self) -> Option<El> {
        while self.next < self.len && self.failed.is_none() {
            let i = self.next;
            self.next += 1;
            let item = self.ctx.array_get(self.arr, i).unwrap_or(Val::UNDEFINED);
            if item.is_nullish() || item.as_bool() == Some(false) {
                continue;
            }
            if let Some(handle) = unwrap_handle(self.ctx, self.env.keys.el_handle, item) {
                match self.slots.slot(handle) {
                    Ok(slot) if slot.is_some() => return slot.take(),
                    Ok(_) => {
                        *self.failed = Some("a node can only be placed once".into());
                        return None;
                    }
                    Err(message) => {
                        *self.failed = Some(message);
                        return None;
                    }
                }
            }
            match props::read(self.ctx, item).as_ref() {
                Value::Str(s) => {
                    let mut t = text(s.to_owned());
                    t.set_color(self.env.text_color());
                    return Some(t);
                }
                Value::Num(n) => {
                    let mut t = text(props::format_num(n));
                    t.set_color(self.env.text_color());
                    return Some(t);
                }
                other => {
                    *self.failed = Some(format!("child {i} is a {}, not a ui node", props::name(other)));
                    return None;
                }
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.len.saturating_sub(self.next);
        (left.min(64), Some(left))
    }
}
