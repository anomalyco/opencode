//! Plugin-contributed fenced code block renderers (`AddCodeBlock`).

use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_plugin_runtime::sources::Found;
use opencode_plugin_spec::CodeBlockSpec;
use opencode_ui::virtual_key::with_stack_key_parts;
use rune::El;
use rune_psychoscript::{Data, JsFn};

use super::super::tooltip;
use super::{each, hash_dep_scoped, render_opt_lazy, want_asleep};
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::services::map;
use crate::plugin_host::{PluginHost, SurfaceScope, Tier, contrib, cx, dormant, scope_epoch, sources};

const BUILTIN_UI: &str = "rune-ui";

thread_local! {
    /// The host's own view of the code block a plugin renders now, for `ui.genUi` to place.
    static NATIVE: RefCell<Option<El>> = const { RefCell::new(None) };
    /// Active `(plugin_idx, spec_id)` stack guarding against recursive `ui.markdown` re-entry.
    static ACTIVE: RefCell<Vec<(usize, String)>> = const { RefCell::new(Vec::new()) };
}

struct RestoreNative(Option<El>);
impl Drop for RestoreNative {
    fn drop(&mut self) {
        NATIVE.set(self.0.take());
    }
}

struct ActiveGuard;
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        ACTIVE.with_borrow_mut(|v| {
            v.pop();
        });
    }
}

fn is_diff_lang(lang: &str) -> bool {
    lang.eq_ignore_ascii_case("diff") || lang.eq_ignore_ascii_case("patch")
}

fn later_matches(plugins: &PluginHost, f: &Found, matches_lang: impl Fn(&str) -> bool) -> bool {
    let id = f.manifest.id.as_str();
    if id == BUILTIN_UI {
        return false;
    }
    if f.tier == Tier::Bundled {
        if !sources::contributions(id).contains(&"CodeBlock") {
            return false;
        }
        if let Some(langs) = sources::code_languages(id) {
            return langs.iter().any(|l| matches_lang(l));
        }
    }
    sources::files_hash(id, &f.origin, f.tier)
        .and_then(|hash| plugins.dormant.kept(id, &hash))
        .and_then(dormant::code_block_languages)
        .is_none_or(|langs| langs.iter().any(|l| matches_lang(l)))
}

/// Takes the host's view of the block being rendered (`ui.genUi`); None outside a code block.
pub fn take_native() -> Option<El> {
    NATIVE.take()
}

/// The running plugin and code block that render ```` ```language ```` blocks.
fn code_block_of(app: &App, language: &str) -> Option<(usize, CodeBlockSpec, Option<JsFn>)> {
    let found: Vec<_> = each::<(), _>(app, |c| c.code_blocks.iter().map(|c| (c.spec.clone(), c.f("render").cloned())).collect())
        .into_iter()
        .filter(|(_, (spec, _))| spec.languages.iter().any(|l| l.eq_ignore_ascii_case(language)))
        .collect();
    want_asleep(app, &found, true);
    let plugins = rune::Tracked::untracked(&app.plugins);
    if found.is_empty() && !plugins.boot.later().is_empty() {
        for f in plugins.boot.later() {
            let id = f.manifest.id.as_str();
            let matches = f.tier != Tier::Bundled
                || (sources::contributions(id).contains(&"CodeBlock")
                    && sources::code_languages(id)
                        .is_none_or(|langs| langs.iter().any(|l| l.eq_ignore_ascii_case(language))));
            if matches {
                dormant::want_now(app, id);
            }
        }
    }
    found.into_iter().find(|(i, _)| plugins.list[*i].running()).map(|(i, (spec, f))| (i, spec, f))
}

pub fn code_block_lang(app: &App, language: &str) -> bool {
    code_block_of(app, language).is_some()
}

/// A plugin's view of one ```` ```language ```` block (`CodeBlock.render`), `native` the host's
/// own view of it, which `ui.genUi` places; `version` moves whenever `native` does.
#[allow(clippy::too_many_arguments)]
pub fn code_block(app: &App, p: &Pal, language: &str, key: &str, code: &str, streaming: bool, version: u64, native: El) -> Option<El> {
    let Some((i, spec, Some(f))) = code_block_of(app, language) else { return Some(native) };
    let sid = app.active_session_id();
    let mut ph = DefaultHasher::new();
    (code, language, sid, streaming, version).hash(&mut ph);
    let _restore_native = RestoreNative(NATIVE.replace(Some(native)));
    let sid_str = sid.unwrap_or_default();
    with_stack_key_parts(&["code:", &spec.id, ":", sid_str, ":", key], |surf| {
        render_opt_lazy(app, p, i, surf, &f, ph.finish(), || {
            map([
                ("code", Data::String(code.to_owned())),
                ("language", Data::String(language.to_ascii_lowercase())),
                ("sessionId", sid.map_or(Data::Nil, |s| Data::String(s.to_owned()))),
                ("streaming", Data::Bool(streaming)),
                ("revision", Data::Integer(version as i64)),
            ])
        })
    })
}

fn hash_code_set(set: &HashSet<String>) -> (usize, u64) {
    let (mut count, mut xor) = (0usize, 0u64);
    for key in set.iter().filter(|k| k.starts_with("code:")) {
        let mut kh = DefaultHasher::new();
        key.hash(&mut kh);
        xor ^= kh.finish();
        count += 1;
    }
    (count, xor)
}

/// Scoped memo version for plugin code-block renderers and actions (never wakes dormant plugins).
/// Returns `0` when no listed plugin contributes `code_block_actions` or non-`"rune-ui"`
/// `code_blocks`.
pub fn code_blocks_version(app: &App) -> u64 {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let mut any = false;
    let mut h = DefaultHasher::new();
    for (_, pl) in plugins.listed() {
        let is_ui = pl.half.id.as_ref() == BUILTIN_UI;
        let c = pl.half.contribs.borrow();
        let has_blocks = !is_ui && !c.code_blocks.is_empty();
        let has_actions = !c.code_block_actions.is_empty();
        if !has_blocks && !has_actions {
            continue;
        }
        any = true;
        (pl.half.id.as_ref(), pl.running(), pl.half.adopted_vm.get(), pl.half.surface_version(pl.script())).hash(&mut h);
        if has_blocks {
            c.code_blocks.len().hash(&mut h);
            for cb in &c.code_blocks {
                (cb.spec.id.as_str(), &cb.spec.languages).hash(&mut h);
            }
        }
        drop(c);
        if !is_ui {
            let (mut read_count, mut read_xor) = (0usize, 0u64);
            for (key, deps) in pl.half.reads.borrow().iter().filter(|(k, _)| k.starts_with("code:")) {
                let mut kh = DefaultHasher::new();
                key.hash(&mut kh);
                for dep in deps {
                    hash_dep_scoped(app, plugins, dep, &mut kh);
                }
                read_xor ^= kh.finish();
                read_count += 1;
            }
            (read_count, read_xor, hash_code_set(&pl.half.empty.borrow()), hash_code_set(&pl.half.failed.borrow())).hash(&mut h);
        }
    }
    if !any {
        return 0;
    }
    (
        scope_epoch(SurfaceScope::Session),
        contrib::epoch(),
        opencode_i18n::locale().id(),
        *app.appearance_state.reduced_motion,
        tooltip::slot_version(app, "code:"),
    )
        .hash(&mut h);
    h.finish().max(1)
}

/// Whether any listed or deferred non-`"rune-ui"` plugin may contribute a `CodeBlock` renderer
/// (excludes `code_block_actions`-only plugins so Markdown windowing stays enabled).
pub fn has_markdown_code_blocks_for(app: &App) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.listed().any(|(_, pl)| pl.half.id.as_ref() != BUILTIN_UI && !pl.half.contribs.borrow().code_blocks.is_empty())
        || plugins.boot.later().iter().any(|f| later_matches(plugins, f, |_| true))
}

pub fn active_code_blocks_version() -> u64 {
    cx::with_view_app(|app, _| code_blocks_version(app)).unwrap_or(0)
}

pub fn has_markdown_code_blocks() -> bool {
    cx::with_view_app(|app, _| has_markdown_code_blocks_for(app)).unwrap_or(false)
}

pub fn has_diff_code_blocks() -> bool {
    cx::with_view_app(|app, _| {
        let plugins = rune::Tracked::untracked(&app.plugins);
        plugins.listed().any(|(_, pl)| {
            pl.half.id.as_ref() != BUILTIN_UI
                && pl.half.contribs.borrow().code_blocks.iter().any(|c| c.spec.languages.iter().any(|l| is_diff_lang(l)))
        }) || plugins.boot.later().iter().any(|f| later_matches(plugins, f, is_diff_lang))
    })
    .unwrap_or(false)
}

/// Renders a fenced code block for `language` using the first matching non-`"rune-ui"`
/// `AddCodeBlock` plugin that returns a non-null element, leaving `NATIVE` unset so `ui.genUi`
/// parses its own `source`. Returns `None` to keep the native highlighted code card.
pub fn markdown_code_block(p: &Pal, language: &str, key: &str, code: &str, streaming: bool) -> Option<El> {
    if language.is_empty() {
        return None;
    }
    cx::with_view_app(|app, displayed_sid| {
        markdown_code_block_in(app, displayed_sid, p, language, key, code, streaming)
    })
    .flatten()
}

fn markdown_code_block_in(
    app: &App,
    displayed_sid: Option<&str>,
    p: &Pal,
    language: &str,
    key: &str,
    code: &str,
    streaming: bool,
) -> Option<El> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let mut asleep = Vec::new();
    let mut candidates = Vec::new();
    let mut any_match = false;
    for (i, pl) in plugins.listed() {
        if pl.half.id.as_ref() == BUILTIN_UI {
            continue;
        }
        let c = pl.half.contribs.borrow();
        let mut plugin_matched = false;
        for cb in &c.code_blocks {
            if cb.spec.languages.iter().any(|l| l.eq_ignore_ascii_case(language)) {
                plugin_matched = true;
                any_match = true;
                if pl.running()
                    && let Some(f) = cb.f("render").cloned()
                {
                    candidates.push((i, cb.spec.id.clone(), f));
                }
            }
        }
        drop(c);
        if plugin_matched && !pl.running() {
            asleep.push((i, ()));
        }
    }
    if !asleep.is_empty() {
        want_asleep(app, &asleep, true);
    }
    let wake_later = || {
        if !plugins.boot.later().is_empty() {
            for f in plugins.boot.later() {
                if later_matches(plugins, f, |l| l.eq_ignore_ascii_case(language)) {
                    dormant::want_now(app, f.manifest.id.as_str());
                }
            }
        }
    };
    if !any_match {
        wake_later();
        return None;
    }
    let sid = displayed_sid.or_else(|| app.active_session_id());
    let sid_str = sid.unwrap_or_default();
    let mut ph = DefaultHasher::new();
    (code, language, sid, streaming, 0u64).hash(&mut ph);
    let props_hash = ph.finish();
    let _restore_native = RestoreNative(NATIVE.replace(None));
    for (i, spec_id, f) in candidates {
        if ACTIVE.with_borrow(|v| v.iter().any(|(pi, id)| *pi == i && id == &spec_id)) {
            continue;
        }
        ACTIVE.with_borrow_mut(|v| v.push((i, spec_id.clone())));
        let _guard = ActiveGuard;
        let built = with_stack_key_parts(&["code:", &spec_id, ":", sid_str, ":", key], |surf| {
            render_opt_lazy(app, p, i, surf, &f, props_hash, || {
                map([
                    ("code", Data::String(code.to_owned())),
                    ("language", Data::String(language.to_ascii_lowercase())),
                    ("sessionId", sid.map_or(Data::Nil, |s| Data::String(s.to_owned()))),
                    ("streaming", Data::Bool(streaming)),
                    ("revision", Data::Integer(0)),
                ])
            })
        });
        if built.is_some() {
            return built;
        }
    }
    wake_later();
    None
}
