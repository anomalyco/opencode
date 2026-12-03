//! `ui.virtualList({ count, estimatedRowHeight, renderRow, rowKey?, version?, rowVersions?, onVisibleRows?, scrollToIndex?, key, ... })`:
//! vertical virtualized list over `El::virtual_rows` using JS 0-based indexing (`0..count`).

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use crate::bridge::{DirectArgs, HostCtx, Key, Val};
use rune::{El, GrowthSpec, col};
use rustc_hash::FxHashMap;

use super::props::{self, Atom, Props, Value};
use super::view::{mix, mix_salt, version_hash};
use super::{Callback, Event, top, wrap_handle};
use crate::script::Inner;

const KEY_CACHE_CAP: usize = 65_536;
const ROW_KEY_BATCH: usize = 64;

#[derive(Clone)]
pub(crate) struct Spec {
    pub(crate) count: usize,
    pub(crate) estimate: f32,
    pub(crate) render: Rc<Callback>,
    pub(crate) key: Option<Rc<Callback>>,
    pub(crate) version: u64,
    pub(crate) row_versions: Option<Rc<[u64]>>,
    pub(crate) keys_version: Option<u64>,
    pub(crate) id: Rc<str>,
    pub(crate) visible: Option<Rc<Callback>>,
    pub(crate) gap: f32,
    pub(crate) inline: bool,
    pub(crate) dark: bool,
    pub(crate) reduced_motion: bool,
}

pub(crate) fn ui_virtual_list(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>) -> Result<Val, Val> {
    let props_obj = args.get(0);
    if !ctx.is_object(props_obj) {
        return Err(ctx.error("ui.virtualList needs a props object"));
    }

    let built = (|| -> Result<(u64, Key), String> {
        let env = top(|f| f.env.clone()).ok_or("ui nodes can only be built while rendering")?;
        let mut p = Props::new(&env);
        let mut list = col();
        list.set_w_full();

        let (mut count, mut estimate, mut version, mut key) = (0usize, 32.0f32, None, None::<String>);
        let (mut render_val, mut row_key_val, mut visible_val, mut scroll_val) = (None, None, None, None);
        let (mut gap, mut own) = (0.0f32, true);
        let mut row_versions: Option<Vec<u64>> = None;
        let mut scroll_to_index: Option<Option<i64>> = None;
        let mut err: Option<String> = None;

        ctx.obj_for_each_key(props_obj, |prop_key, name, val| {
            if err.is_some() {
                return;
            }
            let owned = props::read(ctx, val);
            let v = owned.as_ref();
            match (prop_key.and_then(|k| env.keys.atom(k)), v) {
                (Some(Atom::Count), Value::Num(n)) => {
                    if !(n.is_finite() && (0.0..=1_000_000.0).contains(&n)) {
                        err = Some("ui.virtualList count must be 0..1000000".into());
                    } else {
                        count = n as usize;
                    }
                }
                (Some(Atom::EstimatedRowHeight), Value::Num(n)) => {
                    if !(n.is_finite() && (1.0..=100_000.0).contains(&n)) {
                        err = Some("ui.virtualList estimatedRowHeight must be 1..100000".into());
                    } else {
                        estimate = n as f32;
                    }
                }
                (Some(Atom::RowVersions), _) if ctx.is_array(val) => match read_versions(ctx, val) {
                    Ok(vs) => row_versions = Some(vs),
                    Err(e) => err = Some(e),
                },
                (Some(Atom::RowVersions), Value::Nil) => {}
                (Some(Atom::Version), _) => match version_hash(ctx, val) {
                    Ok(h) => version = Some(h),
                    Err(e) => err = Some(e),
                },
                (Some(Atom::RenderRow), Value::Func) => render_val = Some(val),
                (Some(Atom::RowKey), Value::Func) => row_key_val = Some(val),
                (Some(Atom::RowKey), Value::Nil) => {}
                (Some(Atom::OnVisibleRows), Value::Func) => visible_val = Some(val),
                (Some(Atom::OnVisibleRows), Value::Nil) => {}
                (Some(Atom::OnScroll), Value::Func) => scroll_val = Some(val),
                (Some(Atom::OnScroll), Value::Nil) => {}
                (Some(Atom::OnScroll), other) => {
                    err = Some(format!("onScroll must be a function, got {}", props::name(other)));
                }
                (Some(Atom::ScrollToIndex), Value::Nil) => scroll_to_index = Some(None),
                (Some(Atom::ScrollToIndex), Value::Num(n)) if n.is_finite() => {
                    scroll_to_index = Some(Some(n.trunc() as i64));
                }
                (Some(Atom::ScrollToIndex), _) => {
                    err = Some("ui.virtualList scrollToIndex must be a number".into());
                }
                (Some(Atom::Gap), Value::Num(n)) => {
                    if !(n.is_finite() && (0.0..=100_000.0).contains(&n)) {
                        err = Some("ui.virtualList gap must be 0..100000".into());
                    } else {
                        gap = n as f32;
                    }
                }
                (Some(Atom::ScrollY), Value::Bool(b)) => own = b,
                (Some(Atom::Key), Value::Str(s)) => key = Some(s.to_owned()),
                (Some(Atom::Key), Value::Num(n)) => key = Some(props::format_num(n)),
                (
                    Some(
                        atom @ (Atom::Count
                        | Atom::EstimatedRowHeight
                        | Atom::RenderRow
                        | Atom::RowKey
                        | Atom::RowVersions
                        | Atom::OnVisibleRows
                        | Atom::Gap),
                    ),
                    other,
                ) => {
                    err = Some(format!(
                        "ui.virtualList {atom:?} can't be a {}",
                        props::name(other)
                    ));
                }
                (Some(Atom::OnPress), _) => {
                    if let Err(e) = super::unknown_prop(&env, Some("virtualList"), "onPress") {
                        err = Some(e);
                    }
                }
                (Some(atom), _) => {
                    if let Err(e) = p.decode_val(&mut list, ctx, atom, val, &env, false) {
                        err = Some(e);
                    }
                }
                (None, _) => {
                    if let Err(e) = super::unknown_prop(&env, Some("virtualList"), name) {
                        err = Some(e);
                    }
                }
            }
        });

        if let Some(e) = err {
            return Err(e);
        }

        let render = render_val
            .and_then(|v| env.reference(ctx, v))
            .ok_or("ui.virtualList needs renderRow")?;
        let row_key = row_key_val.and_then(|v| env.reference(ctx, v));
        let visible = visible_val.and_then(|v| env.reference(ctx, v));
        if let Some(v) = scroll_val {
            p.on_scroll = env.reference(ctx, v);
        }

        let seq = env.list_seq.get();
        env.list_seq.set(seq.wrapping_add(1));
        let key = key.unwrap_or_else(|| format!("{}:list:{seq}", env.surface));

        // Handle optional 0-based `scrollToIndex` natively.
        if let Some(script) = env.script.upgrade() {
            match scroll_to_index {
                Some(Some(raw)) if raw >= 0 && count > 0 => {
                    let idx = (raw as usize).min(count - 1);
                    if script.should_scroll_to(&key, idx) {
                        let resolved_row_key = match row_key_val {
                            Some(f) => match ctx.call_fn_val(f, Val::UNDEFINED, &[Val::from(idx)]) {
                                Ok(v) => match props::read(ctx, v).as_ref() {
                                    Value::Str(s) => s.to_owned(),
                                    Value::Num(n) => props::format_num(n),
                                    _ => idx.to_string(),
                                },
                                Err(_) => idx.to_string(),
                            },
                            None => idx.to_string(),
                        };
                        script.queue_scroll_to(key.clone(), resolved_row_key, idx, !own);
                    }
                }
                Some(_) | None => {
                    script.clear_scroll_to(&key);
                }
            }
        }

        let env_salt = mix_salt(env.salt, env.dark, env.reduced_motion);
        let explicit_version = version;
        let version = mix(explicit_version.unwrap_or(env.version), env_salt);
        let keys_version = match (row_key.is_some(), explicit_version) {
            (false, _) => Some(mix(count as u64, env.salt)),
            (true, Some(v)) => Some(mix(mix(v, count as u64), env.salt)),
            (true, None) => Some(mix(mix(env.version, count as u64), env.salt)),
        };
        let spec = Spec {
            count,
            estimate,
            keys_version,
            version,
            row_versions: row_versions.map(|vs| vs.into_iter().map(|v| mix(v, version)).collect()),
            render,
            key: row_key,
            visible,
            gap,
            id: format!("{}{key}", env.prefix).into(),
            inline: !own,
            dark: env.dark,
            reduced_motion: env.reduced_motion,
        };
        if own {
            p.scroll = Some((false, true));
        }
        p.key = Some(key);

        top(|frame| {
            p.finish(&mut list, &frame.env, false, None, frame.attach);
            let el = (frame.attach.rows)(list, spec);
            let handle = frame.put(el)?;
            Ok((handle, frame.env.keys.el_handle))
        })
        .ok_or("ui nodes can only be built while rendering")?
    })();

    let (handle, handle_key) = built.map_err(|msg| ctx.error(&msg))?;
    Ok(wrap_handle(ctx, handle_key, handle))
}

fn read_versions(ctx: &HostCtx<'_>, arr: Val) -> Result<Vec<u64>, String> {
    let len = ctx.array_len(arr).unwrap_or(0);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let item = ctx.array_get(arr, i).unwrap_or(Val::UNDEFINED);
        let h = version_hash(ctx, item).map_err(|e| format!("ui.virtualList rowVersions[{i}]: {e}"))?;
        out.push(h);
    }
    Ok(out)
}

fn cached_row_key(
    cache: &RefCell<FxHashMap<usize, Rc<str>>>,
    count: usize,
    i: usize,
    compute_batch: impl FnOnce(usize, usize) -> Option<Vec<String>>,
) -> String {
    if let Some(cached) = cache.borrow().get(&i) {
        return cached.to_string();
    }
    if i >= count {
        return i.to_string();
    }
    let start = (i / ROW_KEY_BATCH) * ROW_KEY_BATCH;
    let end = (start + ROW_KEY_BATCH).min(count);
    match compute_batch(start, end) {
        Some(batch) => {
            let target = batch
                .get(i - start)
                .cloned()
                .unwrap_or_else(|| i.to_string());
            let mut map = cache.borrow_mut();
            for (offset, key) in batch.into_iter().enumerate() {
                if map.len() >= KEY_CACHE_CAP {
                    break;
                }
                map.insert(start + offset, Rc::from(key.as_str()));
            }
            target
        }
        None => i.to_string(),
    }
}

pub(crate) fn attach<S: 'static>(list: El, spec: Spec) -> El {
    let keys = spec.clone();
    let rows = spec.clone();
    let key_cache: Rc<RefCell<FxHashMap<usize, Rc<str>>>> = Rc::default();
    let keys_cache = key_cache.clone();
    let rows_cache = key_cache;
    let (stack, viewport) = if spec.inline {
        (list, None)
    } else {
        (col().key("rows").w_full(), Some(list))
    };
    let mut stack = stack.gap(spec.gap).growth(GrowthSpec::default()).virtual_rows(
        spec.count,
        spec.estimate,
        move |s: &S, i| match &keys.key {
            Some(cb) => cached_row_key(&keys_cache, keys.count, i, |start, end| {
                upgrade(&cb.script)
                    .and_then(|script| script.around_read(s, || script.row_keys_batch(cb, start, end)))
            })
            .into(),
            None => i.to_string().into(),
        },
        move |s: &S, i| {
            let Some(script) = upgrade(&rows.render.script) else {
                return rune::el();
            };
            script
                .around_read(s, || {
                    let key = match &rows.key {
                        Some(cb) => cached_row_key(&rows_cache, rows.count, i, |start, end| {
                            Some(script.row_keys_batch(cb, start, end))
                        }),
                        None => i.to_string(),
                    };
                    let id = format!("{}/{key}", rows.id);
                    let version = rows
                        .row_versions
                        .as_ref()
                        .and_then(|vs| vs.get(i).copied())
                        .unwrap_or(rows.version);
                    rune::memo::memo_with_hash(id.clone(), version, || script.row::<S>(&rows, i).key(id))
                })
                .unwrap_or_else(rune::el)
        },
    );
    if let Some(v) = spec.keys_version {
        stack = stack.virtual_rows_version(v);
    }
    if let Some(cb) = spec.visible {
        stack = stack.on_visible_rows(move |s: &mut S, range| {
            let Some(script) = cb.script.upgrade() else {
                return false;
            };
            // 0-based visible range [start, end)
            let event = Event {
                kind: "visible-rows",
                key: None,
                mods: None,
                rows: Some((range.start, range.end)),
                entered: None,
                scroll: None,
                fields: Rc::new([]),
            };
            script.around_write(s, None, |tx| script.handle(&cb, event, tx));
            true
        });
    }
    match viewport {
        Some(viewport) => viewport.child(stack),
        None => stack,
    }
}

fn upgrade(script: &Weak<Inner>) -> Option<Rc<Inner>> {
    script.upgrade()
}
