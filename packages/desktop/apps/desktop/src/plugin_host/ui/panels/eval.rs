//! Memoized callback evaluation and zero-clone key helpers for [`super`].

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_runtime::contribs::Contrib;
use opencode_plugin_spec::{PanelSpec, PanelTab};
use opencode_ui::virtual_key::with_stack_key_parts;
use rune_psychoscript::{Data, JsFn};

use super::super::panel_cache::{AnswerKey, AnswerKeyRef, Listed, ListedKey, ListedKeyRef, deps_may_reenter};
use super::super::surfaces::stamp_surface_deps;
use crate::App;
use crate::plugin_host::{Plugin, cx, epoch};

/// Borrows `c.spec.id` from `c.key` (`"<plugin>.<id>"`, already interned) without cloning when
/// it matches, falling back to an owned clone otherwise.
pub(super) fn spec_id(plugin: &str, c: &Contrib<PanelSpec>) -> Cow<'static, str> {
    match c.key.strip_prefix(plugin).and_then(|r| r.strip_prefix('.')) {
        Some(rest) if rest == c.spec.id => Cow::Borrowed(rest),
        _ => Cow::Owned(c.spec.id.clone()),
    }
}

/// True when `key` equals `"{plugin}:{id}"` without allocating.
pub(super) fn is_panel_key(key: &str, plugin: &str, id: &str) -> bool {
    key.strip_prefix(plugin).and_then(|r| r.strip_prefix(':')) == Some(id)
}

/// The panel that draws tab `tab`: the panel of that id, else the instance panel.
pub(super) fn owner(all: &[Contrib<PanelSpec>], tab: &str) -> Option<usize> {
    all.iter()
        .position(|p| p.f("list").is_none() && p.spec.id == tab)
        .or_else(|| all.iter().position(|p| p.f("list").is_some()))
}

/// Narrow lookup for one owner panel's `(plugin_idx, spec_id, is_instance, fn)` without
/// cloning every `PanelSpec`, `spec.id`, or unused `JsFn` on hot memo-hit frames.
pub(super) fn find_panel_fn(app: &App, plugin: &str, tab: &str, name: &str) -> Option<(usize, Cow<'static, str>, bool, JsFn)> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let (i, p) = plugins.running().find(|(_, p)| p.manifest.id == plugin)?;
    let c = p.half.contribs.borrow();
    let q = &c.panels[owner(&c.panels, tab)?];
    Some((i, spec_id(plugin, q), q.f("list").is_some(), q.f(name)?.clone()))
}

/// `f(args)` of plugin `i`, the last answer while nothing it read changed, invoking `build_args`
/// only on a memo miss.
#[inline]
pub(super) fn answer_with<A: AsRef<[Data]>>(
    app: &App,
    i: usize,
    key: &str,
    f: &JsFn,
    build_args: impl FnOnce() -> A,
) -> Option<Data> {
    match lookup_answer(app, i, key) {
        AnswerLookup::Hit(out) => out,
        AnswerLookup::Miss(t0) => {
            let args = build_args();
            eval_and_store_answer(app, i, key, f, args.as_ref(), t0)
        }
    }
}

enum AnswerLookup {
    Hit(Option<Data>),
    Miss(Option<rune::time::Instant>),
}

/// Deterministic 64-bit change-detection stamp over strictly internal numeric versions across all
/// targets (including `wasm32`, avoiding `usize`-width 32-bit truncation).
fn answer_stamp(
    app: &App,
    plugins: &crate::plugin_host::PluginHost,
    surface: (Option<u64>, u64, u64),
    deps: &[cx::Dep],
) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    (surface, epoch(), stamp_surface_deps(app, plugins, deps)).hash(&mut h);
    h.finish()
}

#[inline(never)]
fn lookup_answer(app: &App, i: usize, key: &str) -> AnswerLookup {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let p = &plugins.list[i];
    let Some(script) = p.adopted_script() else {
        return AnswerLookup::Hit(None);
    };
    let base = |deps: &[cx::Dep]| answer_stamp(app, plugins, p.half.surface_version(Some(script)), deps);
    let lookup: &(dyn AnswerKeyRef + '_) = &(&*p.half.id, key);
    let deferred = {
        let answers = plugins.panel_answers.borrow();
        match answers.get(lookup) {
            Some((v, d, deps)) if deps_may_reenter(deps) => Some((*v, d.clone(), deps.clone())),
            Some((v, d, deps)) if *v == base(deps) => return AnswerLookup::Hit(d.clone()),
            _ => None,
        }
    };
    if let Some((v, d, deps)) = deferred
        && v == base(&deps)
    {
        return AnswerLookup::Hit(d);
    }
    AnswerLookup::Miss(crate::files::trace::on().then(rune::time::Instant::now))
}

#[inline(never)]
fn eval_and_store_answer(
    app: &App,
    i: usize,
    key: &str,
    f: &JsFn,
    args: &[Data],
    t0: Option<rune::time::Instant>,
) -> Option<Data> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let p = &plugins.list[i];
    let script = p.adopted_script()?;
    let (out, deps) = cx::recording(|| {
        cx::enter(app, || {
            crate::plugin_host::runtime::engine::ready(app)
                .and_then(|e| (e.eval_fn)(script, f, args))
        })
    });
    if let Some(t0) = t0 {
        crate::files::trace::plugin(&p.half.id, "answer", &format!("{}:{key}", p.half.id), "", t0.elapsed().as_micros() as u64);
    }
    let v = answer_stamp(app, plugins, p.half.surface_version(Some(script)), &deps);
    let lookup: &(dyn AnswerKeyRef + '_) = &(&*p.half.id, key);
    let mut answers = plugins.panel_answers.borrow_mut();
    if let Some(slot) = answers.get_mut(lookup) {
        *slot = (v, out.clone(), deps);
    } else {
        answers.insert(AnswerKey { plugin: Rc::clone(&p.half.id), key: key.to_owned() }, (v, out.clone(), deps));
    }
    drop(answers);
    crate::plugin_host::services::composer_state::refresh_composer_text_observers(app);
    out
}

/// Evaluates a session-scoped `"{kind}:{id}:{session}"` callback without heap-allocating the
/// lookup key or `Data::String(session)` argument on a memo hit (for keys up to 256 bytes).
pub(super) fn answer_session(
    app: &App,
    i: usize,
    kind: &str,
    id: &str,
    session: &str,
    f: &JsFn,
) -> Option<Data> {
    with_stack_key_parts(&[kind, ":", id, ":", session], |key| {
        answer_with(app, i, key, f, || [Data::String(session.to_owned())])
    })
}

/// `list(session, open)` of an instance panel, asked again only when the script ran, the open
/// tabs changed, or something the last call read did: the strip is built every frame, and an
/// unchanged frame enters no VM.
pub(super) fn listed(
    app: &App,
    owner: &Plugin,
    list: &JsFn,
    plugin: &str,
    panel: &str,
    session: &str,
    open: &[&str],
) -> Option<Rc<[PanelTab]>> {
    let script = owner.adopted_script()?;
    // Keep `DefaultHasher`: external fast-path readers compare against `entry.asked` using it.
    let mut h = std::hash::DefaultHasher::new();
    (owner.half.surface_version(Some(script)), open).hash(&mut h);
    let asked = h.finish();
    let plugins = rune::Tracked::untracked(&app.plugins);
    let lookup: &(dyn ListedKeyRef + '_) = &(plugin, panel, session);
    let deferred = {
        let map = plugins.panel_listed.borrow();
        match map.get(lookup) {
            Some(l) if l.asked != asked => None,
            Some(l) if deps_may_reenter(&l.reads) => Some((l.read, l.reads.clone(), Rc::clone(&l.tabs))),
            Some(l) if stamp_surface_deps(app, plugins, &l.reads) == l.read => return Some(Rc::clone(&l.tabs)),
            _ => None,
        }
    };
    if let Some((read, reads, tabs)) = deferred
        && stamp_surface_deps(app, plugins, &reads) == read
    {
        return Some(tabs);
    }
    let t0 = crate::files::trace::on().then(rune::time::Instant::now);
    let open_data = Data::List(open.iter().map(|&s| Data::String(s.to_owned())).collect());
    let (answer, reads) = cx::recording(|| {
        cx::enter(app, || {
            crate::plugin_host::runtime::engine::ready(app)
                .and_then(|e| (e.eval_fn)(script, list, &[Data::String(session.to_owned()), open_data]))
        })
    });
    if let Some(t0) = t0 {
        crate::files::trace::plugin(plugin, "list", &format!("{panel}:{session}"), &format!("{open:?}"), t0.elapsed().as_micros() as u64);
    }
    let tabs: Rc<[PanelTab]> = answer
        .and_then(|d| opencode_plugin_runtime::js::decode_data::<Vec<PanelTab>>(&d).ok())
        .unwrap_or_default()
        .into();
    let read = stamp_surface_deps(app, plugins, &reads);
    let mut map = plugins.panel_listed.borrow_mut();
    let entry = Listed { asked, reads, read, tabs: Rc::clone(&tabs) };
    if let Some(slot) = map.get_mut(lookup) {
        *slot = entry;
    } else {
        map.insert(ListedKey { plugin: plugin.to_owned(), panel: panel.to_owned(), session: session.to_owned() }, entry);
    }
    drop(map);
    crate::plugin_host::services::composer_state::refresh_composer_text_observers(app);
    Some(tabs)
}
