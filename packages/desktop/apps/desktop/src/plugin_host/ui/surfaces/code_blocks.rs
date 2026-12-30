//! Plugin-contributed fenced code block renderers (`AddCodeBlock`).

use std::cell::RefCell;
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_plugin_runtime::sources::Found;
use opencode_ui::virtual_key::with_stack_key_parts;
use rune::El;
use rune_psychoscript::{Data, JsFn};

use super::super::tooltip;
use super::{hash_dep_scoped, render_opt_lazy, want_asleep};
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::runtime::engine;
use crate::plugin_host::services::map;
use crate::plugin_host::{PluginHost, SurfaceScope, Tier, contrib, cx, dormant, scope_epoch, sources};

const BUILTIN_UI: &str = "rune-ui";

thread_local! {
    /// The host's own view of the code block a plugin renders now, for `ui.genUi` to place.
    static NATIVE: RefCell<Option<El>> = const { RefCell::new(None) };
}

struct RestoreNative(Option<El>);
impl Drop for RestoreNative {
    fn drop(&mut self) {
        NATIVE.set(self.0.take());
    }
}

fn is_diff_lang(lang: &str) -> bool {
    lang.eq_ignore_ascii_case("diff") || lang.eq_ignore_ascii_case("patch")
}

fn later_matches(
    plugins: &PluginHost,
    f: &Found,
    exclude_rune_ui: bool,
    matches_lang: impl Fn(&str) -> bool,
) -> bool {
    let id = f.manifest.id.as_str();
    if exclude_rune_ui && id == BUILTIN_UI {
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

fn wake_later_matching(app: &App, plugins: &PluginHost, language: &str, exclude_rune_ui: bool) {
    if !plugins.boot.later().is_empty() {
        for f in plugins.boot.later() {
            if later_matches(plugins, f, exclude_rune_ui, |l| l.eq_ignore_ascii_case(language)) {
                dormant::want_now(app, f.manifest.id.as_str());
            }
        }
    }
}

/// Resolved running `AddCodeBlock` candidate forwarded across `PsychoscriptEngine`.
pub type CodeBlockCandidate = (usize, String, Option<JsFn>);

/// Render arguments forwarded across `PsychoscriptEngine` for a live plugin code block.
#[derive(Clone, Copy)]
pub struct CodeBlockInput<'a> {
    pub language: &'a str,
    pub key: &'a str,
    pub code: &'a str,
    pub streaming: bool,
    pub version: u64,
}

struct ResolvedCodeBlocks {
    candidates: Vec<CodeBlockCandidate>,
    any_match: bool,
}

/// Shared resolver for `code_block` (`ui`) and `markdown_code_block` (custom Markdown fences):
/// collects matching running `AddCodeBlock` candidates, wakes sleeping matches immediately, and
/// wakes matching deferred (`boot.later()`) plugins when no listed plugin matches.
fn resolve_code_blocks(app: &App, language: &str, exclude_rune_ui: bool, first_only: bool) -> ResolvedCodeBlocks {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let mut asleep = Vec::new();
    let mut candidates = Vec::new();
    let mut any_match = false;
    for (i, pl) in plugins.listed() {
        if exclude_rune_ui && pl.half.id.as_ref() == BUILTIN_UI {
            continue;
        }
        let c = pl.half.contribs.borrow();
        let mut plugin_matched = false;
        for cb in &c.code_blocks {
            if cb.spec.languages.iter().any(|l| l.eq_ignore_ascii_case(language)) {
                plugin_matched = true;
                any_match = true;
                if pl.running() && (!first_only || candidates.is_empty()) {
                    candidates.push((i, cb.spec.id.clone(), cb.f("render").cloned()));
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
    if !any_match {
        wake_later_matching(app, plugins, language, exclude_rune_ui);
    }
    ResolvedCodeBlocks { candidates, any_match }
}

/// Takes the host's view of the block being rendered (`ui.genUi`); None outside a code block.
pub fn take_native() -> Option<El> {
    NATIVE.take()
}

/// The first running plugin and code block that render ```` ```language ```` blocks.
fn code_block_of(app: &App, language: &str) -> Option<CodeBlockCandidate> {
    resolve_code_blocks(app, language, false, true).candidates.into_iter().next()
}

pub fn code_block_lang(app: &App, language: &str) -> bool {
    code_block_of(app, language).is_some()
}

/// A plugin's view of one ```` ```language ```` block (`CodeBlock.render`), `native` the host's
/// own view of it, which `ui.genUi` places; `version` moves whenever `native` does.
#[allow(clippy::too_many_arguments)]
pub fn code_block(app: &App, p: &Pal, language: &str, key: &str, code: &str, streaming: bool, version: u64, native: El) -> Option<El> {
    let Some((i, spec_id, Some(f))) = code_block_of(app, language) else { return Some(native) };
    let Some(eng) = engine::ready(app) else { return Some(native) };
    (eng.code_block_in)(app, p, i, &spec_id, &f, CodeBlockInput { language, key, code, streaming, version }, native)
}

/// Live-VM [`code_block`] body invoked through `PsychoscriptEngine`.
pub fn code_block_impl(app: &App, p: &Pal, i: usize, spec_id: &str, f: &JsFn, input: CodeBlockInput<'_>, native: El) -> Option<El> {
    let sid = app.active_session_id();
    let mut ph = DefaultHasher::new();
    (input.code, input.language, sid, input.streaming, input.version).hash(&mut ph);
    let _restore_native = RestoreNative(NATIVE.replace(Some(native)));
    let sid_str = sid.unwrap_or_default();
    with_stack_key_parts(&["code:", spec_id, ":", sid_str, ":", input.key], |surf| {
        render_opt_lazy(app, p, i, surf, f, ph.finish(), || {
            map([
                ("code", Data::String(input.code.to_owned())),
                ("language", Data::String(input.language.to_ascii_lowercase())),
                ("sessionId", sid.map_or(Data::Nil, |s| Data::String(s.to_owned()))),
                ("streaming", Data::Bool(input.streaming)),
                ("revision", Data::Integer(input.version as i64)),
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

fn any_markdown_code_block(app: &App, matches_lang: impl Fn(&str) -> bool) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.listed().any(|(_, pl)| {
        pl.half.id.as_ref() != BUILTIN_UI
            && pl.half.contribs.borrow().code_blocks.iter().any(|c| c.spec.languages.iter().any(|l| matches_lang(l)))
    }) || plugins.boot.later().iter().any(|f| later_matches(plugins, f, true, |l| matches_lang(l)))
}

/// Whether any listed or deferred non-`"rune-ui"` plugin may contribute a `CodeBlock` renderer
/// (excludes `code_block_actions`-only plugins so Markdown windowing stays enabled).
pub fn has_markdown_code_blocks_for(app: &App) -> bool {
    any_markdown_code_block(app, |_| true)
}

pub fn active_code_blocks_version() -> u64 {
    cx::with_view_app(|app, _| code_blocks_version(app)).unwrap_or(0)
}

pub fn has_markdown_code_blocks() -> bool {
    cx::with_view_app(|app, _| has_markdown_code_blocks_for(app)).unwrap_or(false)
}

/// Whether `language` matches any listed or deferred non-`"rune-ui"` `AddCodeBlock` plugin
/// (including deferred plugins without cached languages). Never wakes dormant plugins.
pub fn may_match_markdown_code_block(language: &str) -> bool {
    if language.is_empty() {
        return false;
    }
    cx::with_view_app(|app, _| any_markdown_code_block(app, |l| l.eq_ignore_ascii_case(language)))
        .unwrap_or(false)
}

pub fn has_diff_code_blocks() -> bool {
    cx::with_view_app(|app, _| any_markdown_code_block(app, is_diff_lang)).unwrap_or(false)
}

/// Renders a fenced code block for `language` using the first matching non-`"rune-ui"`
/// `AddCodeBlock` plugin that returns a non-null element, leaving `NATIVE` unset so `ui.genUi`
/// parses its own `source`. Returns `None` to keep the native highlighted code card.
pub fn markdown_code_block(p: &Pal, language: &str, key: &str, code: &str, streaming: bool) -> Option<El> {
    if language.is_empty() {
        return None;
    }
    cx::with_view_app(|app, displayed_sid| {
        let resolved = resolve_code_blocks(app, language, true, false);
        if !resolved.any_match {
            return None;
        }
        if !resolved.candidates.is_empty()
            && let Some(eng) = engine::ready(app)
            && let Some(built) = (eng.markdown_code_block_in)(
                app,
                displayed_sid,
                p,
                &resolved.candidates,
                CodeBlockInput { language, key, code, streaming, version: 0 },
            )
        {
            return Some(built);
        }
        let plugins = rune::Tracked::untracked(&app.plugins);
        wake_later_matching(app, plugins, language, true);
        None
    })
    .flatten()
}

/// Live-VM [`markdown_code_block`] body invoked through `PsychoscriptEngine`.
pub fn markdown_code_block_impl(
    app: &App,
    displayed_sid: Option<&str>,
    p: &Pal,
    candidates: &[CodeBlockCandidate],
    input: CodeBlockInput<'_>,
) -> Option<El> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let sid = displayed_sid.or_else(|| app.active_session_id());
    let sid_str = sid.unwrap_or_default();
    let mut ph = DefaultHasher::new();
    (input.code, input.language, sid, input.streaming, input.version).hash(&mut ph);
    let props_hash = ph.finish();
    let _restore_native = RestoreNative(NATIVE.replace(None));
    for (i, spec_id, f) in candidates {
        let (Some(f), Some(vm)) = (f.as_ref(), plugins.list[*i].adopted_script()) else {
            continue;
        };
        if vm.is_entered() || vm.vm_id().is_some_and(cx::is_vm_active) || cx::is_vm_active(f.vm_id()) {
            continue;
        }
        let built = with_stack_key_parts(&["code:", spec_id.as_str(), ":", sid_str, ":", input.key], |surf| {
            render_opt_lazy(app, p, *i, surf, f, props_hash, || {
                map([
                    ("code", Data::String(input.code.to_owned())),
                    ("language", Data::String(input.language.to_ascii_lowercase())),
                    ("sessionId", sid.map_or(Data::Nil, |s| Data::String(s.to_owned()))),
                    ("streaming", Data::Bool(input.streaming)),
                    ("revision", Data::Integer(input.version as i64)),
                ])
            })
        });
        if built.is_some() {
            return built;
        }
    }
    None
}
