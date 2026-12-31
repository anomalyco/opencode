//! Native Rust `session.header` triggers for the bundled `context` usage ring (order 10) and
//! `details` button (order 20), waking their PsychoScript VMs on demand when clicked.
//!
//! Parity references:
//! - Context ring and compact menu trigger:
//!   `packages/gui-plugins/src/context/indicator.tsx` (formerly `plugins/context/indicator.js`).
//! - Session details button, project gate, and `details.toggle` shortcut tooltip:
//!   `packages/gui-plugins/src/details` (formerly `plugins/details/init.js`).

mod context;

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::{SessionInfo, Transcript};
use opencode_plugin_runtime::icons as plugin_icons;
use opencode_plugin_spec::SlotName;
use rune::{El, Tx, icon, row};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::{Life, Tier, commands, sources};

use super::scoped;
use context::context_button;
pub(crate) use context::{ContextSnapshot, context_snapshot};

/// Slot order of the bundled `context` usage ring trigger in `session.header`.
const CONTEXT_ORDER: i64 = 10;
/// Slot order of the bundled `details` button trigger in `session.header`.
const DETAILS_ORDER: i64 = 20;
const _: () = assert!(CONTEXT_ORDER < DETAILS_ORDER);
/// Default shortcut bound by bundled `plugins/details/init.js` (`AddCommand("toggle")`).
const DETAILS_DEFAULT_BIND: &str = "mod+shift+y";

struct HeaderPluginsEntry {
    plugins_id: u64,
    plugins_ver: u64,
    contrib_epoch: u64,
    keymap_ver: u64,
    locale_id: &'static str,
    context_on: bool,
    details_on: bool,
    details_bind_found: bool,
    details_bind_hash: u64,
    details_keycaps: Rc<[String]>,
    header_slots_hash: u64,
}

fn compute_native_enabled(plugins: &crate::plugin_host::PluginHost, id: &str) -> bool {
    if plugins.is_disabled(id) {
        return false;
    }
    if let Some(p) = plugins.list.iter().find(|p| p.manifest.id == id) {
        let eligible_tier = matches!(p.tier, Tier::Bundled | Tier::Dev);
        let active_life = p.life.listed() || matches!(p.life, Life::Loading | Life::Errored { script: None, .. });
        let has_header_slot = || {
            p.half.contribs.borrow().slots.iter().any(|sl| sl.spec.at == SlotName::SessionHeader)
        };
        return eligible_tier && active_life && !has_header_slot();
    }
    plugins.plugin_available(id)
}

/// Caches `context` / `details` eligibility, the `"details.toggle"` command bind digest, and its
/// precomputed localized keycaps by
/// `(Tracked::id(&s.plugins), Tracked::version(&s.plugins), plugin_host::contrib::epoch(), keymap_ver, locale_id)`
/// so builds never linearly scan `plugins.list` or re-parse `Keybind`s on every header render.
#[inline]
fn with_header_plugins<R>(s: &App, f: impl FnOnce(&HeaderPluginsEntry) -> R) -> R {
    let mut f = Some(f);
    let mut out = None;
    with_header_plugins_dyn(s, &mut |entry: &HeaderPluginsEntry| {
        if let Some(cb) = f.take() {
            out = Some(cb(entry));
        }
    });
    match out {
        Some(val) => val,
        None => unreachable!("with_header_plugins_dyn always invokes callback once"),
    }
}

#[inline(never)]
fn with_header_plugins_dyn(s: &App, f: &mut dyn FnMut(&HeaderPluginsEntry)) {
    const CAP: usize = 4;
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<HeaderPluginsEntry>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    let plugins_id = rune::Tracked::id(&s.plugins);
    let plugins_ver = rune::Tracked::version(&s.plugins);
    let contrib_epoch = crate::plugin_host::contrib::epoch();
    let keymap_ver = crate::keymap::overrides::version();
    let locale_id = opencode_i18n::locale().id();
    CACHE.with_borrow_mut(|entries| {
        if let Some(pos) = entries.iter().position(|e| {
            e.plugins_id == plugins_id
                && e.plugins_ver == plugins_ver
                && e.contrib_epoch == contrib_epoch
                && e.keymap_ver == keymap_ver
                && e.locale_id == locale_id
        }) {
            f(&entries[pos]);
            return;
        }
        let plugins = rune::Tracked::untracked(&s.plugins);
        let context_on = compute_native_enabled(plugins, "context");
        let details_on = compute_native_enabled(plugins, "details");
        let mut slots_hasher = rustc_hash::FxHasher::default();
        let mut details_bind_found = false;
        let mut details_bind_hash = 0u64;
        let mut details_keycaps = None;
        for (_, p) in plugins.listed() {
            let c = p.half.contribs.borrow();
            for sl in c.slots.iter().filter(|sl| sl.spec.at == SlotName::SessionHeader) {
                (p.half.id.as_ref(), sl.key).hash(&mut slots_hasher);
            }
            if details_on
                && !details_bind_found
                && let Some(cmd) = c.commands.iter().find(|c| c.key == "details.toggle")
            {
                details_bind_found = true;
                let mut bh = std::hash::DefaultHasher::new();
                cmd.spec.bind.as_deref().hash(&mut bh);
                details_bind_hash = bh.finish();
                details_keycaps = Some(compute_details_keycaps(cmd.spec.bind.as_deref()));
            }
        }
        let details_keycaps = if details_on {
            Rc::<[String]>::from(details_keycaps.unwrap_or_else(|| compute_details_keycaps(None)))
        } else {
            Rc::<[String]>::from([])
        };
        let header_slots_hash = slots_hasher.finish();
        let next = HeaderPluginsEntry {
            plugins_id,
            plugins_ver,
            contrib_epoch,
            keymap_ver,
            locale_id,
            context_on,
            details_on,
            details_bind_found,
            details_bind_hash,
            details_keycaps,
            header_slots_hash,
        };
        let idx = if let Some(pos) = entries.iter().position(|e| e.plugins_id == plugins_id) {
            entries[pos] = next;
            pos
        } else {
            if entries.len() >= CAP {
                entries.remove(0);
            }
            entries.push(next);
            entries.len() - 1
        };
        f(&entries[idx]);
    });
}

/// Whether the native header trigger should render for bundled (or `--plugin-dir` dev) plugin `id`:
/// returns `false` when the plugin is disabled, unavailable (`--no-plugins` or unbooted storybook
/// stage), overridden by a non-dev user/override plugin (`Tier::Override | Tier::User`), errored
/// or untrusted, or when the plugin itself registered a live/recorded `session.header` JS slot.
fn native_enabled(s: &App, id: &str) -> bool {
    match id {
        "context" => with_header_plugins(s, |e| e.context_on),
        "details" => with_header_plugins(s, |e| e.details_on),
        _ => compute_native_enabled(rune::Tracked::untracked(&s.plugins).as_ref(), id),
    }
}

/// Reads localized message `key` for plugin `plugin_id` in `lang` (falling back to English, then
/// `fallback`), preferring the plugin's already-loaded in-memory `Catalogs` (avoiding repeated
/// directory reads in debug / `--plugin-dir` builds) before falling back to `sources::builtin_message`.
fn plugin_message(
    s: &App,
    plugin_id: &str,
    lang: &str,
    key: &str,
    fallback: &'static str,
) -> Cow<'static, str> {
    let plugins = rune::Tracked::untracked(&s.plugins);
    if let Some(p) = plugins.list.iter().find(|p| p.manifest.id == plugin_id) {
        let catalogs = p.half.catalogs.borrow();
        if let Some(msg) = catalogs.get(lang, key).or_else(|| catalogs.get("en", key)) {
            return msg;
        }
    }
    Cow::Borrowed(sources::builtin_message(plugin_id, lang, key).unwrap_or(fallback))
}

/// Zero-allocation, untracked-on-`s.plugins` memo version covering everything the native
/// `session.header` triggers depend on outside `header_info_hash` / `context_snapshot` / palette /
/// locale. Included in both `header_with_context()` and `session_body()`'s `header_page_inputs`
/// (when `with_header` is true) so popover close (scrim/Escape), shortcut edits, knob changes,
/// provider catalog updates, and plugin enable/disable refresh only `session-header` without
/// invalidating `timeline-area`, `timeline-fade`, or `composer-dock`.
pub(crate) fn version(s: &App) -> u64 {
    let plugins = rune::Tracked::untracked(&s.plugins);
    let (context_on, details_on, details_bind_found, details_bind_hash) = with_header_plugins(s, |e| {
        (e.context_on, e.details_on, e.details_bind_found, e.details_bind_hash)
    });
    let cat_stamp = (
        rune::Tracked::id(&s.composer_ext.pickers.catalog),
        rune::Tracked::version(&s.composer_ext.pickers.catalog),
    );
    let mut h = std::hash::DefaultHasher::new();
    (
        context_on,
        details_on,
        plugins.overlay.popover_open("context", "usage"),
        plugins.overlay.popover_open("details", "main"),
        cat_stamp,
        crate::keymap::overrides::version(),
    )
        .hash(&mut h);
    if details_on {
        (details_bind_found, details_bind_hash).hash(&mut h);
    }
    h.finish()
}

/// Cached hash of listed `session.header` slot registrations (`(plugin_id, key)`), excluding live
/// plugin surface versions so in-place slot updates do not reset a settled `HeaderFit`.
pub(super) fn header_slots_hash(s: &App) -> u64 {
    with_header_plugins(s, |e| e.header_slots_hash)
}

/// Builds all `session.header` action triggers for `info`, interleaving native `context` (order
/// 10) and `details` (order 20) triggers with any third-party or overridden `session.header`
/// plugin slots in exact declared `order`.
pub(super) fn header_actions(
    s: &App,
    p: &Pal,
    info: &SessionInfo,
    t: Option<&Transcript>,
    compact: bool,
    scope: &str,
    precomputed: Option<ContextSnapshot>,
) -> Vec<El> {
    let ctx_el = native_enabled(s, "context")
        .then(|| context_button(s, p, info, t, compact, scope, precomputed))
        .flatten();
    let det_el = native_enabled(s, "details")
        .then(|| details_button(s, p, info, scope))
        .flatten();

    let plugin_els =
        crate::plugin_host::slot_with_orders(s, p, "session.header", &info.id, true, compact);
    let native_len = usize::from(ctx_el.is_some()) + usize::from(det_el.is_some());
    if plugin_els.len() <= 1 {
        let mut out = Vec::with_capacity(native_len + plugin_els.len());
        let mut pending = plugin_els.into_iter().next();
        if let Some(el) = ctx_el {
            if let Some((_, p_el)) = pending.take_if(|(order, _)| *order < CONTEXT_ORDER) {
                out.push(p_el);
            }
            out.push(el);
        }
        if let Some(el) = det_el {
            if let Some((_, p_el)) = pending.take_if(|(order, _)| *order < DETAILS_ORDER) {
                out.push(p_el);
            }
            out.push(el);
        }
        if let Some((_, p_el)) = pending {
            out.push(p_el);
        }
        return out;
    }
    // Stable sort: keeps `context` (10) before `details` (20) and breaks ties by insertion order.
    let mut ordered: Vec<(i64, El)> = Vec::with_capacity(native_len + plugin_els.len());
    ordered.extend(ctx_el.map(|el| (CONTEXT_ORDER, el)));
    ordered.extend(det_el.map(|el| (DETAILS_ORDER, el)));
    ordered.extend(plugin_els);
    ordered.sort_by_key(|(order, _)| *order);
    ordered.into_iter().map(|(_, el)| el).collect()
}

#[inline]
pub(crate) fn with_colon_key<R>(a: &str, b: &str, f: impl FnOnce(&str) -> R) -> R {
    let len = a.len().saturating_add(1).saturating_add(b.len());
    if len <= 128 {
        let mut buf = [0u8; 128];
        buf[..a.len()].copy_from_slice(a.as_bytes());
        buf[a.len()] = b':';
        buf[a.len() + 1..len].copy_from_slice(b.as_bytes());
        if let Ok(key) = std::str::from_utf8(&buf[..len]) {
            return f(key);
        }
    }
    let mut owned = String::with_capacity(len);
    owned.push_str(a);
    owned.push(':');
    owned.push_str(b);
    f(&owned)
}

// ---------------------------------------------------------------------------------------------
// Native `details` button trigger

fn details_button(s: &App, p: &Pal, info: &SessionInfo, scope: &str) -> Option<El> {
    // Match `Sessions.Get(sid)` and `ofProject(session)` (`plugins/details/init.js:160, 223`).
    let info = s.session_untracked(info.id.as_str())?;
    crate::plugin_host::services::session::session_project_id(s, info)?;

    let open = rune::Tracked::untracked(&s.plugins).overlay.popover_open("details", "main");
    let lang = opencode_i18n::locale().id();
    let (details_bind_found, details_bind_hash) =
        with_header_plugins(s, |e| (e.details_bind_found, e.details_bind_hash));
    let inputs = (
        (p.theme, p.generation, p.dark, p.forced),
        lang,
        open,
        crate::keymap::overrides::version(),
        details_bind_found,
        details_bind_hash,
        crate::plugin_host::contrib::epoch(),
        crate::plugin_host::scope_epoch(crate::plugin_host::SurfaceScope::Header),
        rune::Tracked::untracked(&s.plugins).half("details").map(|h| h.epoch.get()),
    );
    let key_owned;
    let region_key = if scope.is_empty() {
        "details-trigger"
    } else {
        key_owned = scoped(scope, "details-trigger");
        key_owned.as_str()
    };
    Some(rune::region_with(region_key, inputs, || {
        let title = plugin_message(s, "details", lang, "title", "Session details");
        let tooltip = plugin_message(s, "details", lang, "tooltip", "Session details");
        let keys = details_keycaps(s);

        let base = row().role("button");
        let mut btn = match title {
            Cow::Borrowed(t) => base.label_static(t),
            Cow::Owned(t) => base.label(t),
        }
        .has_popup(rune::HasPopup::Dialog)
            .expanded(open)
            .help(tooltip.into_owned())
            .size(28.0, 28.0)
            .center()
            .radius(6.0)
            .hover(p.hover)
            .press(p.pressed)
            .on_press(|s: &mut App, tx: &mut Tx| {
                commands::run_command(s, "details.toggle", tx);
            })
            .child(
                icon(plugin_icons::resolve("details", "window-analytics"), 16.0)
                    .color(if open { p.icon } else { p.icon_muted }),
            );
        if !keys.is_empty() {
            btn = btn.help_keys(keys.iter());
        }
        if open {
            btn = btn.fill(p.pressed);
        }
        btn
    }))
}

fn compute_details_keycaps(recorded_bind: Option<&str>) -> Vec<String> {
    const ID: &str = "details.toggle";
    if let Some(strokes) = crate::keymap::sequence::first(ID) {
        return crate::keymap::sequence::caps(&strokes);
    }
    if let Some(override_kb) = crate::keymap::overrides::command(ID) {
        return override_kb.chords().first().copied().map(crate::keymap::caps).unwrap_or_default();
    }
    let chord = recorded_bind
        .and_then(|b| b.parse::<rune::Keybind>().ok())
        .and_then(|k| k.chords().first().copied())
        .or_else(|| {
            DETAILS_DEFAULT_BIND
                .parse::<rune::Keybind>()
                .ok()
                .and_then(|k| k.chords().first().copied())
        });
    chord.map(crate::keymap::caps).unwrap_or_default()
}

/// Active shortcut keycaps for `details.toggle` (matching `Commands.Keybind("details.toggle")`),
/// served from `HeaderPluginsEntry` so builds avoid parsing `Keybind`s; empty when unbound.
fn details_keycaps(s: &App) -> Rc<[String]> {
    with_header_plugins(s, |e| Rc::clone(&e.details_keycaps))
}
