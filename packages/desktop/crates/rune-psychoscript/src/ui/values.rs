//! Value readers, size/role parsers, and range validators for `ui.*` props.

use crate::bridge::{HostCtx, Key, Val};

/// Borrowed view of a prop value for pattern matching.
#[derive(Clone, Copy)]
pub(crate) enum Value<'a> {
    Nil,
    Bool(bool),
    Num(f64),
    Str(&'a str),
    Func,
    Other(&'static str),
}

/// Owned prop value read from a JS [`Val`]. Call [`OwnedValue::as_ref`] to borrow as [`Value`].
#[derive(Clone)]
pub(crate) enum OwnedValue {
    Nil,
    Bool(bool),
    Num(f64),
    Str(String),
    Func,
    Other(&'static str),
}

impl OwnedValue {
    #[inline]
    pub(crate) fn as_ref(&self) -> Value<'_> {
        match self {
            OwnedValue::Nil => Value::Nil,
            OwnedValue::Bool(b) => Value::Bool(*b),
            OwnedValue::Num(n) => Value::Num(*n),
            OwnedValue::Str(s) => Value::Str(s.as_str()),
            OwnedValue::Func => Value::Func,
            OwnedValue::Other(t) => Value::Other(t),
        }
    }
}

/// Classifies `v` into an [`OwnedValue`].
#[inline]
pub(crate) fn read(ctx: &HostCtx<'_>, v: Val) -> OwnedValue {
    if v.is_nullish() {
        return OwnedValue::Nil;
    }
    if let Some(b) = v.as_bool() {
        return OwnedValue::Bool(b);
    }
    if let Some(n) = v.as_f64() {
        return OwnedValue::Num(n);
    }
    if let Some(s) = ctx.as_str(v) {
        return OwnedValue::Str(s);
    }
    if ctx.is_fn(v) {
        return OwnedValue::Func;
    }
    OwnedValue::Other(ctx.type_name(v))
}

/// A size prop: points, `"full"`, or a CSS percentage fraction.
#[derive(Clone, Copy)]
pub(crate) enum Size {
    Points(f32),
    Full,
    Frac(f32),
}

/// Parses `w` / `h`: points, `"full"`, or a non-negative percentage string like `"40%"`.
pub(crate) fn parse_size(prop: &str, v: Value<'_>) -> Result<Size, String> {
    match v {
        Value::Num(n) => Ok(Size::Points(n as f32)),
        Value::Str("full") => Ok(Size::Full),
        Value::Str(s) => {
            if let Some(pct) = s.strip_suffix('%')
                && let Ok(n) = pct.parse::<f32>()
                && n.is_finite()
                && n >= 0.0
            {
                return Ok(Size::Frac(n / 100.0));
            }
            Err(format!(
                "{prop} must be a number, \"full\", or a percentage like \"40%\", got {s:?}"
            ))
        }
        other => Err(format!(
            "{prop} must be a number, \"full\", or a percentage like \"40%\", got {}",
            name(other)
        )),
    }
}

pub(crate) fn finite(prop: &str, v: Value<'_>) -> Result<f32, String> {
    match v {
        Value::Num(n) if n.is_finite() => Ok(n as f32),
        Value::Num(n) => Err(format!("{prop} must be a finite number, got {n}")),
        other => Err(format!("{prop} must be a number, got {}", name(other))),
    }
}

pub(crate) fn non_neg(prop: &str, v: Value<'_>) -> Result<f32, String> {
    match v {
        Value::Num(n) if n.is_finite() && n >= 0.0 => Ok(n as f32),
        Value::Num(n) => Err(format!("{prop} must be a non-negative finite number, got {n}")),
        other => Err(format!("{prop} must be a number, got {}", name(other))),
    }
}

pub(crate) fn positive(prop: &str, v: Value<'_>) -> Result<f32, String> {
    match v {
        Value::Num(n) if n.is_finite() && n > 0.0 => Ok(n as f32),
        Value::Num(n) => Err(format!("{prop} must be a positive finite number, got {n}")),
        other => Err(format!("{prop} must be a number, got {}", name(other))),
    }
}

pub(crate) fn non_neg_int(prop: &str, v: Value<'_>) -> Result<usize, String> {
    match v {
        Value::Num(n) if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= u32::MAX as f64 => {
            Ok(n as usize)
        }
        Value::Num(n) => Err(format!("{prop} must be a non-negative integer, got {n}")),
        other => Err(format!("{prop} must be a non-negative integer, got {}", name(other))),
    }
}

pub(crate) fn pos_int(prop: &str, v: Value<'_>) -> Result<usize, String> {
    match v {
        Value::Num(n) if n.is_finite() && n >= 1.0 && n.fract() == 0.0 && n <= u32::MAX as f64 => {
            Ok(n as usize)
        }
        Value::Num(n) => Err(format!("{prop} must be a positive integer, got {n}")),
        other => Err(format!("{prop} must be a positive integer, got {}", name(other))),
    }
}

/// Reads `N` numbers from a JS array (`keys` empty) or object by pre-interned keys.
pub(crate) fn numbers<const N: usize>(ctx: &HostCtx<'_>, val: Val, keys: &[Key]) -> [Option<f32>; N] {
    let mut out = [None; N];
    for (i, slot) in out.iter_mut().enumerate() {
        let item = match keys.get(i) {
            Some(&k) => ctx.obj_get(val, k),
            None => ctx.array_get(val, i),
        };
        if let Some(n) = item.and_then(Val::as_f64) {
            *slot = Some(n as f32);
        }
    }
    out
}

/// Reads an `{ x, y }` object, falling back to `default` for nullish axes.
pub(crate) fn xy_pair(
    ctx: &HostCtx<'_>,
    val: Val,
    prop: &str,
    keys: [Key; 2],
    default: [f32; 2],
) -> Result<[f32; 2], String> {
    let mut out = default;
    for (i, (axis, key)) in [("x", keys[0]), ("y", keys[1])].into_iter().enumerate() {
        match ctx.obj_get(val, key) {
            None => out[i] = default[i],
            Some(v) if v.is_nullish() => out[i] = default[i],
            Some(v) => match v.as_f64() {
                Some(n) if n.is_finite() => out[i] = n as f32,
                Some(n) => return Err(format!("{prop}.{axis} must be a finite number, got {n}")),
                None => {
                    return Err(format!(
                        "{prop}.{axis} must be a finite number, got {}",
                        ctx.type_name(v)
                    ));
                }
            },
        }
    }
    Ok(out)
}

/// Maps a WAI-ARIA role name to the static string `El::set_role` expects.
pub(crate) fn role(s: &str) -> Option<&'static str> {
    Some(match s {
        "none" => "none",
        "group" => "group",
        "region" => "region",
        "button" => "button",
        "link" => "link",
        "switch" => "switch",
        "checkbox" => "checkbox",
        "radio" => "radio",
        "tab" => "tab",
        "tablist" => "tablist",
        "list" => "list",
        "listitem" => "listitem",
        "heading" => "heading",
        "img" => "img",
        "status" => "status",
        "timer" => "timer",
        "alert" => "alert",
        "slider" => "slider",
        "spinbutton" => "spinbutton",
        "textbox" => "textbox",
        "progressbar" => "progressbar",
        "dialog" => "dialog",
        "combobox" => "combobox",
        "tooltip" => "tooltip",
        _ => return None,
    })
}

pub(crate) fn name(v: Value<'_>) -> &'static str {
    match v {
        Value::Nil => "null",
        Value::Bool(_) => "boolean",
        Value::Num(_) => "number",
        Value::Str(_) => "string",
        Value::Func => "function",
        Value::Other(t) => t,
    }
}

/// Formats a JS number cleanly (`3`, not `3.0`).
pub(crate) fn format_num(n: f64) -> String {
    let mut s = String::new();
    push_num(&mut s, n);
    s
}

pub(crate) fn push_num(out: &mut String, n: f64) {
    use std::fmt::Write;
    if n.fract() == 0.0 && n.abs() < 1e15 {
        write!(out, "{}", n as i64).ok();
    } else {
        write!(out, "{n}").ok();
    }
}
