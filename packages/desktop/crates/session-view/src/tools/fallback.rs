//! Lazy fallback views for script file changes that arrived without an inline `patch`
//! (e.g. files written via `Bun.write` or exceeding the server's `MAX_PATCH_BYTES` budget).

use std::hash::{Hash, Hasher};

use rune::{El, Tx, col, row, text};
use rune_kit::diff::FileDiff;
use rustc_hash::FxHasher;

use super::TEXT_CONTEXT;
use super::files::{Kind, cached_fallback_diff};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{UI, UI_MED};

/// Maximum bytes rendered inline inside a timeline file accordion before truncating with an
/// "Open full file" footer (`512 KiB` for line-oriented text; `64 KiB` for single-line minified
/// blobs so text shaping stays instantaneous).
const MAX_INLINE_BYTES: usize = 512 * 1024;
const MAX_MINIFIED_BYTES: usize = 64 * 1024;

/// Host-supplied fallback content for a script file change that arrived without an inline `patch`.
pub enum ScriptFileFallback<'a> {
    /// Not yet loaded from the host.
    Unloaded,
    /// Currently loading asynchronously off the UI thread.
    Loading,
    /// Current file contents read from disk / server.
    Text(&'a str),
    /// A real unified diff from the turn's diff store (`GET /api/session/:id/diff`).
    Diff(&'a crate::turn_diff::TurnDiffFile),
    /// Binary file of `size` bytes.
    Binary(usize),
    /// Image file (previewable in the host's Files viewer).
    Image,
    /// PDF document (previewable in the host's Files viewer).
    Pdf,
    /// File no longer exists on disk (404).
    Missing,
    /// Read failed (network/server error); can be retried.
    Failed,
}

/// Renders the expanded body for a patchless script file change.
#[allow(clippy::too_many_arguments)]
pub(super) fn view<S: TimelineHost>(
    s: &S,
    p: &Pal,
    session: &str,
    msg: &str,
    path: &str,
    kind: Kind,
    (gap_prefix, scope): (&str, u64),
    bottom_r: f32,
) -> El {
    let round_bottom = |el: El| if bottom_r > 0.0 { el.corners([0.0, 0.0, bottom_r, bottom_r]) } else { el };
    let can_open = s.can_open_script_file();
    match s.script_file_fallback(session, msg, path, true) {
        ScriptFileFallback::Diff(tf) => {
            let patch = tf.patch().unwrap_or("");
            let mut h = FxHasher::default();
            (kind as u8, patch).hash(&mut h);
            let fd = cached_fallback_diff("fb-patch", h.finish(), path, || {
                super::diff::parse_patch(path, kind == Kind::Add, kind == Kind::Delete, patch)
            });
            super::diff::view::<S>(s, p, fd, kind == Kind::Add, gap_prefix, scope, bottom_r)
        }
        ScriptFileFallback::Text(content) => {
            if content.is_empty() {
                let open = can_open.then(|| open_button::<S>(p, "open-file", opencode_i18n::t!("rune.file.open"), session, path));
                return round_bottom(status_strip(p, "fallback-empty", opencode_i18n::t!("rune.diff.empty"), open));
            }
            let (shown, truncated) = slice_inline_preview(content);
            let mut h = FxHasher::default();
            shown.hash(&mut h);
            let fd = cached_fallback_diff("fb-text", h.finish(), path, || {
                FileDiff::from_texts_with_context(path, "", shown, TEXT_CONTEXT)
            });
            let diff_el = super::diff::view::<S>(s, p, fd, true, gap_prefix, scope, if truncated { 0.0 } else { bottom_r });
            if kind != Kind::Update && !truncated {
                return diff_el;
            }
            let mut out = col().key("fallback-text").w_full();
            if kind == Kind::Update {
                let open = (!truncated && can_open)
                    .then(|| open_button::<S>(p, "open-file", opencode_i18n::t!("rune.file.open"), session, path));
                out = out.child(bar_strip(
                    p,
                    "fallback-note",
                    [0.0, 0.0, 1.0, 0.0],
                    opencode_i18n::t!("rune.file.patchOmitted"),
                    open,
                ));
            }
            out = out.child(diff_el);
            if truncated {
                let open = can_open
                    .then(|| open_button::<S>(p, "open-full", opencode_i18n::t!("rune.file.openFull"), session, path));
                let note = opencode_i18n::t!(
                    "rune.file.truncated",
                    shown = format_bytes(shown.len()),
                    total = format_bytes(content.len()),
                );
                out = out.child(round_bottom(bar_strip(p, "fallback-truncated", [1.0, 0.0, 0.0, 0.0], note, open)));
            }
            out
        }
        ScriptFileFallback::Loading => {
            round_bottom(status_strip(p, "fallback-loading", opencode_i18n::t!("rune.file.loading"), None))
        }
        ScriptFileFallback::Unloaded => {
            let load = load_button::<S>(p, "load-file", opencode_i18n::t!("rune.file.load"), session, path);
            round_bottom(status_strip(p, "fallback-unloaded", opencode_i18n::t!("rune.file.notLoaded"), Some(load)))
        }
        ScriptFileFallback::Binary(size) => {
            let open = can_open.then(|| open_button::<S>(p, "open-file", opencode_i18n::t!("rune.file.open"), session, path));
            round_bottom(status_strip(
                p,
                "fallback-binary",
                opencode_i18n::t!("rune.file.binary", size = size),
                open,
            ))
        }
        ScriptFileFallback::Image => {
            let open = can_open.then(|| open_button::<S>(p, "open-file", opencode_i18n::t!("rune.file.open"), session, path));
            round_bottom(status_strip(p, "fallback-image", opencode_i18n::t!("rune.file.image"), open))
        }
        ScriptFileFallback::Pdf => {
            let open = can_open.then(|| open_button::<S>(p, "open-file", opencode_i18n::t!("rune.file.open"), session, path));
            round_bottom(status_strip(p, "fallback-pdf", opencode_i18n::t!("rune.file.pdf"), open))
        }
        ScriptFileFallback::Missing => {
            let retry = load_button::<S>(p, "retry-file", opencode_i18n::t!("rune.send.retry"), session, path);
            round_bottom(status_strip(
                p,
                "fallback-missing",
                opencode_i18n::t!("rune.files.link.notFound"),
                Some(retry),
            ))
        }
        ScriptFileFallback::Failed => {
            let retry = load_button::<S>(p, "retry-file", opencode_i18n::t!("rune.send.retry"), session, path);
            round_bottom(status_strip(
                p,
                "fallback-failed",
                opencode_i18n::t!("rune.file.readFailed", path = super::file_name(path)),
                Some(retry),
            ))
        }
    }
}

fn slice_inline_preview(content: &str) -> (&str, bool) {
    if content.len() > MAX_MINIFIED_BYTES {
        let probe_end = content.floor_char_boundary(MAX_MINIFIED_BYTES);
        if !content[..probe_end].contains('\n') {
            return (&content[..probe_end], true);
        }
    }
    if content.len() <= MAX_INLINE_BYTES {
        return (content, false);
    }
    let cap = content.floor_char_boundary(MAX_INLINE_BYTES);
    let cut = content[..cap]
        .rfind('\n')
        .filter(|&nl| nl >= cap / 2)
        .map_or(cap, |nl| nl + 1);
    (&content[..cut], true)
}

fn format_bytes(bytes: usize) -> String {
    const KB: usize = 1024;
    const MB: usize = 1024 * 1024;
    if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{} KB", bytes.div_ceil(KB))
    } else {
        format!("{bytes} B")
    }
}

fn status_strip(p: &Pal, key: &'static str, msg: impl Into<String>, action: Option<El>) -> El {
    let mut r = row()
        .key(key)
        .w_full()
        .min_h(32.0)
        .px(12.0)
        .py(6.0)
        .gap(12.0)
        .center_y()
        .fill(p.code_bg)
        .child(text(msg.into()).key("msg").font(UI.lh(19.5)).color(p.muted).shrink().min_w(0.0));
    if let Some(act) = action {
        r = r.child(rune::spacer()).child(act);
    }
    r
}

fn bar_strip(
    p: &Pal,
    key: &'static str,
    sides: [f32; 4],
    msg: impl Into<String>,
    action: Option<El>,
) -> El {
    let mut r = row()
        .key(key)
        .w_full()
        .min_h(32.0)
        .px(12.0)
        .py(6.0)
        .gap(12.0)
        .center_y()
        .fill(p.layer1)
        .border_sides(sides, p.border)
        .child(text(msg.into()).key("msg").font(UI.lh(19.5)).color(p.muted).shrink().min_w(0.0));
    if let Some(act) = action {
        r = r.child(rune::spacer()).child(act);
    }
    r
}

fn action_button<S: TimelineHost>(
    p: &Pal,
    key: &'static str,
    label: impl Into<String>,
    on_press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let label = label.into();
    text(label.clone())
        .key(key)
        .role("button")
        .label(label)
        .font(UI_MED.lh(19.5))
        .color(p.accent)
        .radius(4.0)
        .focus_default(p)
        .on_press(on_press)
}

fn open_button<S: TimelineHost>(
    p: &Pal,
    key: &'static str,
    label: &'static str,
    session: &str,
    path: &str,
) -> El {
    let (session, path) = (session.to_owned(), path.to_owned());
    action_button(p, key, label, move |s: &mut S, tx: &mut Tx| {
        tx.instant();
        s.open_script_file(&session, &path, tx);
    })
}

fn load_button<S: TimelineHost>(
    p: &Pal,
    key: &'static str,
    label: impl Into<String>,
    session: &str,
    path: &str,
) -> El {
    let (session, path) = (session.to_owned(), path.to_owned());
    action_button(p, key, label, move |s: &mut S, tx: &mut Tx| {
        tx.instant();
        s.load_script_file(&session, &path);
    })
}