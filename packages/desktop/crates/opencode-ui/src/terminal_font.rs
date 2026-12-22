//! Shared custom terminal font family resolution and deduplicated interning for
//! `rune::Family::Named(&'static str)`.
//!
//! `rune::Family::Named` requires `&'static str` at the pinned Rune revision, so resolved custom
//! CSS family lists (`"<name>, OpenMono, OpenMono Icons"`) must live for the process lifetime.
//! To eliminate per-keystroke leaks while preserving every valid installed or saved selection
//! without an arbitrary entry cap that would drop user fonts:
//!
//! - Empty strings return `None`.
//! - Bundled faces, built-in presets, and CSS generic families return static literals (zero heap
//!   allocation and zero interning).
//! - In [`ResolveMode::Committed`] (startup load, cross-window sync, Enter, blur, leaving
//!   Appearance, or closing Settings), `rune::text::family_coverage(name, &[])` is probed first
//!   (a single OS lookup without full system font enumeration on the UI thread), falling back to
//!   `rune::text::installed_families()` for case-insensitive canonical matching when needed.
//! - In [`ResolveMode::Live`] (intermediate typing and per-frame preview), installed system
//!   families are matched case-insensitively in `O(log N)` against Rune's process-cached
//!   `rune::text::installed_families()` registry so arbitrary intermediate typing prefixes leak
//!   zero bytes.
//! - Interned entries are keyed by lowercase family name, so case duplicates such as
//!   `"jetbrains mono"` and `"JetBrains Mono"` intern at most once.

#[cfg(not(target_arch = "wasm32"))]
use std::cmp::Ordering;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, OnceLock, PoisonError};

/// Default fallback family list appended after a custom terminal font name.
pub const TERMINAL_FALLBACK: &str = "OpenMono, OpenMono Icons";

/// Maximum byte length of a trimmed non-catalog alias or localized family name probed through
/// `rune::text::family_coverage`.
#[cfg(not(target_arch = "wasm32"))]
const MAX_ALIAS_BYTES: usize = 256;

/// Stack lowercasing fast-path capacity for zero-allocation ASCII cache lookups.
#[cfg(not(target_arch = "wasm32"))]
const STACK_LOWER_CAP: usize = 128;

#[cfg(not(target_arch = "wasm32"))]
static INTERNED: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
static INTERNED_STR_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Controls how [`resolve_custom`] treats names absent from the cached
/// `rune::text::installed_families()` registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveMode {
    /// Intermediate typing and per-frame preview: match only static built-ins, previously
    /// interned entries, and `rune::text::installed_families()` so un-installed keystroke
    /// prefixes never allocate, leak, or query the platform font registry.
    Live,
    /// Committed selection (startup load, cross-window sync, submit, blur, or leaving Settings):
    /// probe `rune::text::family_coverage(name, &[])` first for a single OS lookup without full
    /// system font enumeration, falling back to `rune::text::installed_families()` for
    /// case-insensitive canonical matches.
    Committed,
}

/// Resolves a custom terminal font family `name` to a `'static` CSS family list with
/// [`TERMINAL_FALLBACK`] appended, or `None` when empty or unresolvable on this machine.
///
/// Unresolvable names return `None` without interning so callers can preserve the user's raw
/// setting string in `settings.json` for cross-machine sync while painting the default fallback.
#[cfg(not(target_arch = "wasm32"))]
pub fn resolve_custom(name: &str, mode: ResolveMode) -> Option<&'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(builtin) = built_in_list(trimmed) {
        return Some(builtin);
    }
    if let Some(cached) = lookup_cached(trimmed) {
        return Some(cached);
    }
    if !rune::text::system_fonts_enabled() {
        return None;
    }
    if mode == ResolveMode::Committed
        && trimmed.len() <= MAX_ALIAS_BYTES
        && rune::text::family_coverage(trimmed, &[]).is_some()
    {
        return Some(intern(trimmed));
    }
    if let Some(canonical) = find_installed(trimmed) {
        return Some(intern(canonical));
    }
    None
}

/// Resolves a built-in or generic terminal font family on `wasm32` (no system font registry).
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn resolve_custom(name: &str, _mode: ResolveMode) -> Option<&'static str> {
    built_in_list(name.trim())
}

/// Returns whether `name` matches a built-in/generic literal, an already-interned entry, or an
/// installed system family without allocating or interning new entries.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_live_resolvable(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    built_in_list(trimmed).is_some()
        || lookup_cached(trimmed).is_some()
        || (rune::text::system_fonts_enabled() && find_installed(trimmed).is_some())
}

/// Returns whether `name` matches a built-in or generic terminal font family on `wasm32`.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn is_live_resolvable(name: &str) -> bool {
    built_in_list(name.trim()).is_some()
}

/// Approximate heap bytes retained by interned custom terminal font family lists
/// (map capacity, lowercase lookup keys, and `'static` CSS family slices).
///
/// Returns `0` until a non-built-in installed terminal font has been resolved.
#[cfg(not(target_arch = "wasm32"))]
pub fn interned_bytes() -> usize {
    let Some(lock) = INTERNED.get() else {
        return 0;
    };
    let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let map_bytes = guard
        .capacity()
        .saturating_mul(size_of::<(String, &'static str)>());
    let key_bytes = guard
        .keys()
        .fold(0usize, |acc, key| acc.saturating_add(key.capacity()));
    map_bytes
        .saturating_add(key_bytes)
        .saturating_add(INTERNED_STR_BYTES.load(AtomicOrdering::Relaxed))
}

/// Always returns `0` on `wasm32`, where no custom system terminal font families are interned.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn interned_bytes() -> usize {
    0
}

fn built_in_list(name: &str) -> Option<&'static str> {
    if !name.is_ascii() || name.len() > 16 {
        return None;
    }
    let mut buf = [0u8; 16];
    for (dst, &src) in buf.iter_mut().zip(name.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    match std::str::from_utf8(&buf[..name.len()]).ok()? {
        "openmono" => Some(TERMINAL_FALLBACK),
        "commitmono" | "commit mono" => Some("CommitMono, OpenMono, OpenMono Icons"),
        "ibm plex mono" => Some("IBM Plex Mono, OpenMono, OpenMono Icons"),
        "inter" => Some("Inter, OpenMono, OpenMono Icons"),
        "system font" => Some("System Font, OpenMono, OpenMono Icons"),
        "ui-monospace" => Some("ui-monospace, OpenMono, OpenMono Icons"),
        "monospace" => Some("monospace, OpenMono, OpenMono Icons"),
        "sans-serif" => Some("sans-serif, OpenMono, OpenMono Icons"),
        "serif" => Some("serif, OpenMono, OpenMono Icons"),
        "system-ui" => Some("system-ui, OpenMono, OpenMono Icons"),
        "ui-sans-serif" => Some("ui-sans-serif, OpenMono, OpenMono Icons"),
        "ui-serif" => Some("ui-serif, OpenMono, OpenMono Icons"),
        "ui-rounded" => Some("ui-rounded, OpenMono, OpenMono Icons"),
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn with_lower_key<R>(text: &str, f: impl FnOnce(&str) -> R) -> R {
    if text.is_ascii() && text.len() <= STACK_LOWER_CAP {
        let mut buf = [0u8; STACK_LOWER_CAP];
        for (dst, &src) in buf.iter_mut().zip(text.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..text.len()]) {
            return f(lower);
        }
    }
    let owned = text.to_lowercase();
    f(&owned)
}

#[cfg(not(target_arch = "wasm32"))]
fn cmp_to_lower(candidate: &str, wanted_lower: &str) -> Ordering {
    if candidate.is_ascii() {
        candidate
            .bytes()
            .map(|b| b.to_ascii_lowercase())
            .cmp(wanted_lower.bytes())
    } else {
        candidate.to_lowercase().as_str().cmp(wanted_lower)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn find_installed(name: &str) -> Option<&'static str> {
    let families = rune::text::installed_families();
    if families.is_empty() {
        return None;
    }
    with_lower_key(name, |wanted_lower| {
        families
            .binary_search_by(|fam| cmp_to_lower(fam.name(), wanted_lower))
            .ok()
            .map(|idx| families[idx].name())
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn lookup_cached(name: &str) -> Option<&'static str> {
    let lock = INTERNED.get()?;
    with_lower_key(name, |key| {
        lock.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .copied()
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn intern(canonical: &str) -> &'static str {
    let lock = INTERNED.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    // A hit looks up the stack-lowered key; only a miss allocates the owned key it stores.
    if let Some(cached) = with_lower_key(canonical, |key| guard.get(key).copied()) {
        return cached;
    }
    let key = canonical.to_lowercase();
    // `rune::Family::Named` requires `&'static str`; callers only reach here for canonical
    // OS-installed families or committed names validated by `rune::text::family_coverage`.
    let boxed = format_family_list(canonical).into_boxed_str();
    INTERNED_STR_BYTES.fetch_add(boxed.len(), AtomicOrdering::Relaxed);
    let leaked: &'static str = Box::leak(boxed);
    guard.insert(key, leaked);
    leaked
}

#[cfg(not(target_arch = "wasm32"))]
fn format_family_list(name: &str) -> String {
    let bare = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_');
    let mut out =
        String::with_capacity(name.len() + TERMINAL_FALLBACK.len() + if bare { 2 } else { 6 });
    if bare {
        out.push_str(name);
    } else {
        out.push('"');
        for ch in name.chars() {
            if ch == '\\' || ch == '"' {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('"');
    }
    out.push_str(", ");
    out.push_str(TERMINAL_FALLBACK);
    out
}
