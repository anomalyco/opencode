//! `view.Memo(key, version, build)`, `view.Handler(fn)`, `view.dark`, `view.reducedMotion`,
//! and `ui.each(items, key, version, build)` (0-based).

use std::hash::{Hash, Hasher};

use crate::bridge::{DirectArgs, HostCtx, Key, Val};
use rune::El;

use super::props::{self, Value};
use super::{top, unwrap_handle, wrap_handle};

/// `view.Memo(key, version, build)`: caches the rendered subtree by `(key, version)`.
pub(crate) fn view_memo(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let key_str = match props::read(ctx, args.get(0)).as_ref() {
        Value::Str(s) => s.to_owned(),
        Value::Num(n) => props::format_num(n),
        other => {
            return Err(ctx.error(&format!(
                "view.Memo key must be a string or number, got {}",
                props::name(other)
            )));
        }
    };
    let version = version_hash(ctx, args.get(1)).map_err(|m| ctx.error(&m))?;
    let build_fn = args.get(2);
    if !ctx.is_fn(build_fn) {
        return Err(ctx.error("view.Memo needs a build function"));
    }
    let Some((salt, prefix, handle_key)) = top(|f| {
        (
            mix_salt(f.env.salt, f.env.dark, f.env.reduced_motion),
            f.env.prefix.clone(),
            f.env.keys.el_handle,
        )
    }) else {
        return Err(ctx.error("view.Memo can only be called while rendering"));
    };

    let mut failed: Option<String> = None;
    let memo_key = format!("{prefix}{key_str}");
    let id = memo_key.clone();
    let el = rune::memo::memo_with_hash(memo_key, mix(version, salt), || {
        build_el(ctx, build_fn, &[], handle_key, &mut failed, "view.Memo build").key(id)
    });
    if let Some(message) = failed {
        top(|f| f.env.memo_failed.set(true));
        drop(el);
        return Err(ctx.error(&message));
    }
    let handle = top(|f| f.put(el))
        .ok_or_else(|| ctx.error("view.Memo can only be called while rendering"))?
        .map_err(|m| ctx.error(&m))?;
    Ok(wrap_handle(ctx, handle_key, handle))
}

/// `view.Handler(fn)`: identity helper for symmetry with hosts that wrap handlers.
pub(crate) fn view_handler(_ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    Ok(args.get(0))
}

/// `ui.each(items, key, version, build)`: per-item memoized list builder (0-based index).
pub(crate) fn ui_each(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let items = args.get(0);
    let key_by = args.get(1);
    let ver_by = args.get(2);
    let build_fn = args.get(3);
    let valid_pick = |ctx: &HostCtx<'_>, v: Val| v.is_str() || ctx.is_fn(v);
    if !ctx.is_array(items)
        || !valid_pick(ctx, key_by)
        || !valid_pick(ctx, ver_by)
        || !ctx.is_fn(build_fn)
    {
        return Err(ctx.error(
            "ui.each needs items (array), a key and a version (field names or functions) and a build function",
        ));
    }
    let Some((salt, prefix, surface, each_seq, handle_key)) = top(|f| {
        let seq = f.env.each_seq.get();
        f.env.each_seq.set(seq.wrapping_add(1));
        (
            mix_salt(f.env.salt, f.env.dark, f.env.reduced_motion),
            f.env.prefix.clone(),
            f.env.surface.clone(),
            seq,
            f.env.keys.el_handle,
        )
    }) else {
        return Err(ctx.error("ui.each can only be called while rendering"));
    };

    let key_field = ctx.as_str(key_by);
    let ver_field = ctx.as_str(ver_by);
    let len = ctx.array_len(items).unwrap_or(0);
    let out = ctx.new_array(len);

    for i in 0..len {
        let item = ctx.array_get(items, i).unwrap_or(Val::UNDEFINED);
        let key_val = eval_picker(ctx, item, i, key_by, key_field.as_deref())
            .map_err(|m| ctx.error(&m))?;
        let item_key = match props::read(ctx, key_val).as_ref() {
            Value::Str(s) => s.to_owned(),
            Value::Num(n) => props::format_num(n),
            other => {
                return Err(ctx.error(&format!(
                    "ui.each: item {i}'s key must be a string or a number, got {}",
                    props::name(other)
                )));
            }
        };
        let ver_val = eval_picker(ctx, item, i, ver_by, ver_field.as_deref())
            .map_err(|m| ctx.error(&m))?;
        let version = version_hash(ctx, ver_val)
            .map_err(|e| ctx.error(&format!("ui.each: item {i}: {e}")))?;

        let mut failed: Option<String> = None;
        let memo_id = format!("{prefix}{surface}:each:{each_seq}:{item_key}");
        let id = memo_id.clone();
        let el = rune::memo::memo_with_hash(memo_id, mix(version, salt), || {
            build_el(ctx, build_fn, &[item, Val::from(i)], handle_key, &mut failed, "ui.each build")
                .key(id)
        });
        if let Some(message) = failed {
            top(|f| f.env.memo_failed.set(true));
            return Err(ctx.error(&message));
        }
        let handle = top(|f| f.put(el))
            .ok_or_else(|| ctx.error("ui.each can only be called while rendering"))?
            .map_err(|m| ctx.error(&m))?;
        let node_val = wrap_handle(ctx, handle_key, handle);
        ctx.array_push(out, node_val);
    }
    Ok(out)
}

fn eval_picker(
    ctx: &mut HostCtx<'_>,
    item: Val,
    i: usize,
    picker: Val,
    field_name: Option<&str>,
) -> Result<Val, String> {
    if let Some(name) = field_name {
        if !ctx.is_object(item) {
            return Err(format!(
                "ui.each: item {i} is a {}, not an object with fields",
                ctx.type_name(item)
            ));
        }
        return Ok(ctx.obj_get_str(item, name).unwrap_or(Val::UNDEFINED));
    }
    ctx.call_fn_val(picker, Val::UNDEFINED, &[item, Val::from(i)])
        .map_err(|e| ctx.format_val(e))
}

fn build_el(
    ctx: &mut HostCtx<'_>,
    build_fn: Val,
    call_args: &[Val],
    handle_key: Key,
    failed: &mut Option<String>,
    what: &str,
) -> El {
    match ctx.call_fn_val(build_fn, Val::UNDEFINED, call_args) {
        Err(e) => {
            *failed = Some(ctx.format_val(e));
            rune::el()
        }
        Ok(out) => {
            if out.is_nullish() {
                return rune::el();
            }
            let Some(handle) = unwrap_handle(ctx, handle_key, out) else {
                *failed = Some(format!("{what} must return a ui node"));
                return rune::el();
            };
            match top(|f| f.take(handle)) {
                Some(Ok(el)) => el,
                Some(Err(message)) => {
                    *failed = Some(message);
                    rune::el()
                }
                None => rune::el(),
            }
        }
    }
}

/// Hashes a memo version value: null/undefined, boolean, number, or string.
pub(crate) fn version_hash(ctx: &HostCtx<'_>, v: Val) -> Result<u64, String> {
    let mut h = rustc_hash::FxHasher::default();
    match props::read(ctx, v).as_ref() {
        Value::Nil => 0u8.hash(&mut h),
        Value::Bool(b) => (1u8, b).hash(&mut h),
        Value::Num(n) => (2u8, n.to_bits()).hash(&mut h),
        Value::Str(s) => (3u8, s).hash(&mut h),
        other => {
            return Err(format!(
                "a memo version must be null, undefined, a boolean, a number or a string, got {}",
                props::name(other)
            ));
        }
    }
    Ok(h.finish())
}

pub(crate) fn mix(version: u64, salt: u64) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    (version, salt).hash(&mut h);
    h.finish()
}

pub(crate) fn mix_salt(salt: u64, dark: bool, reduced_motion: bool) -> u64 {
    mix(salt, u64::from(reduced_motion) | (u64::from(dark) << 1))
}
