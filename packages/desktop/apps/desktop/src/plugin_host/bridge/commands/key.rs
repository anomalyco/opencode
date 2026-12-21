//! Keybind-first dispatch for plugin commands (`key`, `takes_chord`, `panel_key`), split out of
//! `bridge/commands.rs` to stay below the 800-line file cap.
//!
//! Filters `editable`/`unfocused`, `requires_session`, and the effective keybind (Settings ›
//! Shortcuts override, else cached parsed `CommandSpec::bind`) before cloning any spec, interning
//! strings, or evaluating `enabled`. `hidden` is skipped because `offered` ignores it and hidden
//! commands' keybinds remain active.

use std::cell::RefCell;

use opencode_plugin_runtime::js::JsFn;
use rune::{KeyEvent, Keybind, Tx};
use rustc_hash::FxHashMap;

use super::{flag, panels, run};
use crate::App;

const MAX_PARSED_BINDS: usize = 512;

thread_local! {
    /// Bounded cache of parsed default `CommandSpec::bind` strings so key dispatch avoids
    /// re-parsing every plugin command's default keybind on each non-plain keystroke.
    static PARSED_BINDS: RefCell<FxHashMap<String, Option<Keybind>>> =
        RefCell::new(FxHashMap::default());
}

fn default_bind_matches(bind: &str, ev: &KeyEvent, tx: &Tx) -> bool {
    PARSED_BINDS.with_borrow_mut(|cache| {
        if let Some(kb) = cache.get(bind) {
            return kb.as_ref().is_some_and(|k| k.matches_tx(ev, tx));
        }
        let parsed = bind
            .parse::<Keybind>()
            .ok()
            .filter(|k| !k.chords().is_empty());
        let matched = parsed.as_ref().is_some_and(|k| k.matches_tx(ev, tx));
        if cache.len() >= MAX_PARSED_BINDS {
            cache.clear();
        }
        cache.insert(bind.to_owned(), parsed);
        matched
    })
}

/// Whether a command's effective keybind (Settings › Shortcuts override, else default) matches `ev`.
fn bind_matches(id: &str, bind: Option<&str>, ev: &KeyEvent, tx: &Tx) -> bool {
    if let Some(override_kb) = crate::keymap::overrides::command(id) {
        return override_kb.matches_tx(ev, tx);
    }
    bind.is_some_and(|b| default_bind_matches(b, ev, tx))
}

struct Candidate {
    plugin_idx: usize,
    instance_id: u64,
    key: &'static str,
    enabled: Option<bool>,
    enabled_fn: Option<JsFn>,
}

#[inline]
fn visit_matching(
    app: &App,
    ev: &KeyEvent,
    tx: &Tx,
    require_editable: bool,
    mut extra: impl FnMut(&App, &'static str) -> bool,
    mut on_hit: impl FnMut(&'static str) -> bool,
) {
    visit_matching_inner(app, ev, tx, require_editable, &mut extra, &mut on_hit);
}

#[inline(never)]
fn visit_matching_inner(
    app: &App,
    ev: &KeyEvent,
    tx: &Tx,
    require_editable: bool,
    extra: &mut dyn FnMut(&App, &'static str) -> bool,
    on_hit: &mut dyn FnMut(&'static str) -> bool,
) {
    if crate::keymap::types_plain_text_in_field(ev, tx) {
        return;
    }
    let has_session = app.active_session_id().is_some();
    let mut candidates = Vec::new();
    for (plugin_idx, p) in app.plugins.listed() {
        let instance_id = p.half.instance_id;
        let contribs = p.half.contribs.borrow();
        for c in &contribs.commands {
            if require_editable && c.spec.editable != Some(true) {
                continue;
            }
            if c.spec.requires_session == Some(true) && !has_session {
                continue;
            }
            if !bind_matches(c.key, c.spec.bind.as_deref(), ev, tx) {
                continue;
            }
            candidates.push(Candidate {
                plugin_idx,
                instance_id,
                key: c.key,
                enabled: c.spec.enabled,
                enabled_fn: c.f("enabled").cloned(),
            });
        }
    }

    // All `contribs` borrows are dropped before running `extra` or evaluating JS `enabled` flags.
    for c in candidates {
        if !extra(app, c.key) {
            continue;
        }
        if app
            .plugins
            .list
            .get(c.plugin_idx)
            .is_none_or(|p| p.half.instance_id != c.instance_id)
        {
            continue;
        }
        if flag(
            app,
            c.plugin_idx,
            c.key,
            "enabled",
            c.enabled_fn.as_ref(),
            c.enabled,
            true,
        ) && !on_hit(c.key)
        {
            return;
        }
    }

    #[cfg(target_arch = "wasm32")]
    if app
        .plugins
        .list
        .iter()
        .any(|p| matches!(p.life, super::Life::Loading))
    {
        let mut loading = Vec::new();
        crate::plugin_host::runtime::psbc_web::extend_loading_commands(app, &mut loading);
        for c in loading {
            if require_editable && !c.editable {
                continue;
            }
            if !super::offered(app, &c) {
                continue;
            }
            let matched = crate::keymap::overrides::command(c.id)
                .as_deref()
                .or(c.keybind.as_ref())
                .is_some_and(|k| k.matches_tx(ev, tx));
            if !matched || !extra(app, c.id) {
                continue;
            }
            let shadowed = app.plugins.listed().any(|(_, p)| {
                p.half
                    .contribs
                    .borrow()
                    .commands
                    .iter()
                    .any(|l| l.key == c.id)
            });
            if !shadowed && !on_hit(c.id) {
                return;
            }
        }
    }
}

fn run_matching_key(
    app: &mut App,
    ev: &KeyEvent,
    tx: &mut Tx,
    require_editable: bool,
    extra: impl FnMut(&App, &'static str) -> bool,
) -> bool {
    let mut hits = Vec::new();
    visit_matching(app, ev, tx, require_editable, extra, |id| {
        hits.push(id);
        true
    });
    hits.into_iter().any(|id| run(app, id, None, tx))
}

/// A plugin command's keybind.
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if matches!(ev.key, rune::Key::Modifier { .. })
        || crate::keymap::types_plain_text_in_field(ev, tx)
    {
        return false;
    }
    crate::plugin_host::runtime::boot::adopt_later_for_key(app, ev, tx);
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt);
    let unfocused = tx.focused().is_none();
    run_matching_key(app, ev, tx, plain && !unfocused, |_, _| true)
}

/// Whether `ev` is the chord (with Ctrl, Alt or the primary key) of a command a plugin offers
/// here: a focused terminal lets it go to the app (New terminal, Toggle terminal), as Desktop's
/// keymap takes a modified chord on the document's capture phase before the terminal sees it
/// (`command.tsx` `handleKeyDown`).
pub fn takes_chord(app: &App, ev: &KeyEvent, tx: &Tx) -> bool {
    if !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt) {
        return false;
    }
    let mut matched = false;
    visit_matching(
        app,
        ev,
        tx,
        false,
        |_, _| true,
        |_| {
            matched = true;
            false
        },
    );
    matched
}

/// A chord (with Ctrl, Alt or the primary key) of a command of a plugin with panels, ahead of the
/// pane that has the keyboard, as the side region's own commands are: Toggle terminal and New
/// terminal answer inside a focused terminal, Open review inside a focused file.
pub fn panel_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt) || matches!(ev.key, rune::Key::Modifier { .. })
    {
        return false;
    }
    crate::plugin_host::runtime::boot::adopt_later_for_panel_key(app, ev, tx);
    let mut panels: Option<Vec<&'static str>> = None;
    run_matching_key(app, ev, tx, false, |a, id| {
        let list = panels
            .get_or_insert_with(|| panels::providers(a).into_iter().map(|p| p.plugin).collect());
        list.iter()
            .any(|p| id.strip_prefix(*p).is_some_and(|r| r.starts_with('.')))
    })
}
