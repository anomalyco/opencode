//! The display language, as Desktop's language provider has it (`runtime/i18n/language.tsx`):
//! Settings › Preferences › Language picks one of Desktop's locales (`opencode_i18n::locales`),
//! and until one is picked the system's preferred languages choose (`detectLocale`). A pick
//! switches every window at once: each rebuilds its memoized rows on its next poll.

#![forbid(unsafe_code)]

use rune::Tx;

pub use super::adapter::{
    language_poll as poll, language_set as set, language_sync_setting as sync_setting,
};
use super::host::{self, AppearanceHost};

/// The locale this window's view last built in.
#[derive(Debug, Default)]
pub struct Applied(Option<usize>);

/// Makes the saved language current, else `--language <id>`, else the system's; a headless run
/// with neither stays in English, so captures don't follow the machine they run on.
pub(super) fn apply_host(host: &mut dyn AppearanceHost) {
    if let Some(id) = super::cli_arg("--language") {
        host.settings_mut().language = Some(id);
    }
    let id = match &host.settings().language {
        Some(id) => id.as_str(),
        None if rune::is_headless() => "en",
        None => opencode_i18n::detect(),
    };
    opencode_i18n::set_locale(id);
    host.applied_language_mut().0 = Some(opencode_i18n::I18N.locale());
    rune::set_labels(label);
    sync_runtime_locale(host);
}

/// Applies `settings.spellcheck_languages` to Rune's spellchecker without mutating or persisting
/// the saved list.
///
/// When `configured` is empty, macOS, Linux, and web already resolve defaults inside `rune-spell`
/// (macOS auto-detects via `NSSpellChecker`, Linux reads POSIX locale variables, and web reads
/// `navigator.languages`). On Windows, `rune-spell`'s `preferred()` reads
/// `GetUserPreferredUILanguages`, which omits non-UI languages added in Settings › Time & language
/// (such as `ru` beside an `en-US` display language); resolve from `rune::system_languages()`
/// (`HKCU\Control Panel\International\User Profile\Languages`, falling back to
/// `GetUserPreferredUILanguages`) unless running headless.
pub(crate) fn apply_spellcheck_languages(configured: &[String]) {
    #[cfg(target_os = "windows")]
    if configured.is_empty() && !rune::is_headless() {
        let defaults = default_spellcheck_languages(&rune::system_languages());
        rune::spell::set_languages(&defaults);
        return;
    }
    rune::spell::set_languages(configured);
}

/// Builds Windows' automatic spellcheck language list from `preferred` (most preferred first),
/// adapting Electron 2.5.1's `defaultSpellcheckLanguages` to run before querying installed
/// dictionaries so Windows' COM `ISpellCheckerFactory` stays lazily initialized at startup.
/// Electron deduplicated by primary language after matching installed dictionaries and did not
/// normalize bare `en` or preserve distinct scripts; the `en` -> `en-US` mapping and
/// script-preserving deduplication below are deliberate adaptations:
/// - Trims whitespace, normalizes `_` to `-`, and skips empty entries.
/// - Maps bare `en` to `en-US` so `rune-spell`'s `match_tag` does not pick another regional tag
///   (such as `en-029`) first when `en-US` is installed.
/// - Keeps one tag per `(primary language, optional 4-letter script)` so regional aliases
///   (`en-US` / `en-GB`, `ru-RU` / `ru`) collapse while distinct scripts (`zh-Hans` / `zh-Hant`,
///   `sr-Latn` / `sr-Cyrl`) stay separate.
/// - Appends `en-US` when `preferred` yields at least one tag and none is English, because
///   prompts mix prose with English code terms.
/// - Returns an empty list when `preferred` yields nothing so `rune-spell` keeps its own fallback.
#[cfg(target_os = "windows")]
fn default_spellcheck_languages(preferred: &[String]) -> Vec<String> {
    if preferred.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::with_capacity(preferred.len().saturating_add(1));
    let mut has_english = false;
    for raw in preferred {
        let trimmed = raw.trim();
        let Some((base, script)) = spellcheck_language_key(trimmed) else {
            continue;
        };
        if out.iter().any(|existing| {
            spellcheck_language_key(existing)
                .is_some_and(|other| same_language_key(other, (base, script)))
        }) {
            continue;
        }
        if base.eq_ignore_ascii_case("en") {
            has_english = true;
        }
        let tag = if trimmed.eq_ignore_ascii_case("en") {
            "en-US".to_owned()
        } else {
            trimmed.replace('_', "-")
        };
        out.push(tag);
    }
    if !out.is_empty() && !has_english {
        out.push("en-US".to_owned());
    }
    out
}

/// Extracts `(primary_language, optional_script)` from a BCP 47 or POSIX tag (accepting `-` or `_`
/// separators), returning `None` when the primary language subtag is empty.
#[cfg(target_os = "windows")]
fn spellcheck_language_key(tag: &str) -> Option<(&str, Option<&str>)> {
    let mut parts = tag.split(['-', '_']);
    let base = parts.next().filter(|part| !part.is_empty())?;
    let script = parts
        .next()
        .filter(|part| part.len() == 4 && part.bytes().all(|b| b.is_ascii_alphabetic()));
    Some((base, script))
}

/// Compares two `(primary_language, optional_script)` keys ASCII case-insensitively.
#[cfg(target_os = "windows")]
fn same_language_key(a: (&str, Option<&str>), b: (&str, Option<&str>)) -> bool {
    a.0.eq_ignore_ascii_case(b.0)
        && match (a.1, b.1) {
            (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
            (None, None) => true,
            _ => false,
        }
}

/// Settings' Language row: saves `id` and switches to it, the macOS menu bar included.
pub(super) fn set_host(host: &mut dyn AppearanceHost, id: &str) {
    if opencode_i18n::locales().iter().all(|l| l.id() != id) {
        return;
    }
    let id = id.to_owned();
    if opencode_i18n::set_locale(&id) {
        sync_runtime_locale(host);
        host.refresh_menubar();
        host.wake_all_windows();
    }
    host::change_settings(host, |x| x.language = Some(id));
}

/// Applies a live `settings.language` change (including `None` resetting to the system locale),
/// refreshing runtime labels, the menu bar, memoized views, and waking sibling windows.
pub(super) fn sync_setting_host(host: &mut dyn AppearanceHost, tx: &mut Tx) {
    let id = match &host.settings().language {
        Some(id) => id.as_str(),
        None if rune::is_headless() => "en",
        None => opencode_i18n::detect(),
    };
    let changed = opencode_i18n::set_locale(id);
    sync_runtime_locale(host);
    host.refresh_menubar();
    let _ = poll_host(host, tx);
    if changed {
        host.wake_all_windows();
    }
}

fn sync_runtime_locale(host: &dyn AppearanceHost) {
    text_language();
    opencode_i18n::date::set_24_hour(!rune::is_headless() && rune::system_hour_cycle().is_24_hour());
    rune::labels::set_locale(opencode_i18n::t!("intl.names.locale"));
    // Rune's native menus (text fields', Windows' window menu, macOS's) read the language's way.
    rune::labels::set_direction(host.ui_direction());
}

/// Sets Rune's text-shaping and fallback language, preserving a matching-script OS regional
/// subtag (such as `zh-Hant-HK` or `zh-Hans-SG`) so script-only UI catalogs do not collapse
/// regional Han glyph preferences (for example `PingFang HK` to `PingFang TC`).
fn text_language() {
    const HANT_REGIONS: &[&str] = &["HK", "MO", "TW"];
    const HANS_REGIONS: &[&str] = &["CN", "SG"];

    let tag = opencode_i18n::locale().tag();
    let (script, implied) = match tag {
        "zh-Hant" => ("Hant", HANT_REGIONS),
        "zh-Hans" => ("Hans", HANS_REGIONS),
        _ => {
            rune::text::set_language(Some(tag));
            return;
        }
    };
    let languages = rune::system_languages();
    if let Some(region) = languages
        .iter()
        .find_map(|candidate| matching_zh_region(candidate, script, implied))
    {
        let regional = format!("{tag}-{}", region.to_ascii_uppercase());
        rune::text::set_language(Some(&regional));
    } else {
        rune::text::set_language(Some(tag));
    }
}

/// Returns `candidate`'s BCP-47 region subtag when `candidate` is a Chinese tag matching
/// `script` (`"Hant"` or `"Hans"`) with a region in `regions`, ignoring ASCII case and accepting
/// `-` or `_` separators. Both explicit-script and region-only tags are restricted to `regions`
/// because Rune's Han fallback resolves region before script (so `zh-Hans-HK` must not pick
/// Traditional fonts on a Simplified UI, nor `zh-Hant-SG` pick Simplified fonts on Traditional).
fn matching_zh_region<'a>(candidate: &'a str, script: &str, regions: &[&str]) -> Option<&'a str> {
    let mut parts = candidate.split(['-', '_']);
    if !parts.next()?.eq_ignore_ascii_case("zh") {
        return None;
    }
    let second = parts.next()?;
    let region = if second.eq_ignore_ascii_case(script) {
        parts.next()?
    } else {
        second
    };
    regions
        .iter()
        .any(|allowed| region.eq_ignore_ascii_case(allowed))
        .then_some(region)
}

/// Rune's own words in the chosen language, as Desktop translates them: the text menu's Cut,
/// Copy, Paste and Select All (`desktop.menu.*`, environment.ts), its Spellcheck items
/// (`desktop.contextMenu.*`, spellcheck.ts) and the macOS menu bar's Edit items and menu titles
/// (native/menu.ts), and the dictionaries by Chromium's names for them (`nativeLanguageOptions`),
/// which Rune sorts in `intl.names.locale`. Learn Spelling, No Guesses Found and the app and
/// Window menus' role items stay in English, as Electron's are.
fn label(label: rune::Label<'_>) -> Option<String> {
    let key = match label {
        rune::Label::Language(tag) => return Some(opencode_i18n::names::language_name(tag)),
        rune::Label::Cut => opencode_i18n::key!("desktop.menu.cut"),
        rune::Label::Copy => opencode_i18n::key!("desktop.menu.copy"),
        rune::Label::Paste => opencode_i18n::key!("desktop.menu.paste"),
        rune::Label::SelectAll => opencode_i18n::key!("desktop.menu.selectAll"),
        rune::Label::Undo => opencode_i18n::key!("desktop.menu.undo"),
        rune::Label::Redo => opencode_i18n::key!("desktop.menu.redo"),
        rune::Label::Spellcheck => opencode_i18n::key!("desktop.contextMenu.spellcheck"),
        rune::Label::SpellcheckLanguages => opencode_i18n::key!("desktop.contextMenu.spellcheckLanguages"),
        rune::Label::Menu("File") => opencode_i18n::key!("desktop.menu.file"),
        rune::Label::Menu("Edit") => opencode_i18n::key!("desktop.menu.edit"),
        rune::Label::Menu("View") => opencode_i18n::key!("desktop.menu.view"),
        rune::Label::Menu("Go") => opencode_i18n::key!("desktop.menu.go"),
        rune::Label::Menu("Window") => opencode_i18n::key!("desktop.menu.window"),
        rune::Label::Menu("Help") => opencode_i18n::key!("desktop.menu.help"),
        _ => return None,
    };
    Some(opencode_i18n::I18N.text(key).to_owned())
}

/// A switch made in any window: rebuilds this window's memoized subtrees, which keep the strings
/// they were built with.
pub(super) fn poll_host(host: &mut dyn AppearanceHost, tx: &mut Tx) -> bool {
    let now = opencode_i18n::I18N.locale();
    if host.applied_language().0 == Some(now) {
        return false;
    }
    let first = host.applied_language().0.is_none();
    host.applied_language_mut().0 = Some(now);
    if first {
        return false;
    }
    sync_runtime_locale(host);
    host.refresh_menubar();
    if host.is_settings_window() {
        tx.set_title(host.settings_window_title());
    }
    tx.invalidate_memos_by_prefix("");
    host.notify_locale_changed();
    true
}
