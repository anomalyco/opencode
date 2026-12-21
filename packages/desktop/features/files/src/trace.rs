//! `--files-trace <file>`: one JSON line for each file read that lands while it's given: when
//! the change reached the app, when the read started and ended on its worker, how long the UI
//! thread took to swap the text in, and the first frame drawn after it with its update and
//! encode times, plus every frame drawn from the change on, so a late one shows. Times are µs
//! from the first line's process anchor. It records; it never passes or fails anything, and
//! without the flag every call is one check.

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Write;
#[cfg(not(target_arch = "wasm32"))]
use std::ops::ControlFlow;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::Sender;

use opencode_code_view::{CodeDocState, TraceHooks};
use rune::time::Instant;
#[cfg(not(target_arch = "wasm32"))]
use rustc_hash::FxHashMap;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Value, json};

#[cfg(not(target_arch = "wasm32"))]
static OUT: OnceLock<Option<(Sender<String>, Instant)>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn arg(name: &str) -> Option<String> {
    let a = rune::extra_args();
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1).cloned())
}

#[cfg(not(target_arch = "wasm32"))]
fn out() -> Option<&'static (Sender<String>, Instant)> {
    OUT.get_or_init(|| {
        let path = arg("--files-trace")?;
        let (sender, lines) = std::sync::mpsc::channel::<String>();
        // Written by a thread of its own: never a file write on the UI thread.
        rune::task::serve("files-trace", lines, move |line: String| {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                drop(writeln!(f, "{line}"));
            }
            ControlFlow::Continue(())
        })
        .ok()?;
        Some((sender, Instant::now()))
    })
    .as_ref()
}

#[cfg(not(target_arch = "wasm32"))]
struct Pending {
    line: Value,
    from: Instant,
    /// The code view's scroll key, to read where it shows after the swap.
    key: String,
}

#[cfg(not(target_arch = "wasm32"))]
fn key(sid: &str, path: &str) -> String {
    format!("file-code-{sid}-{path}-scroll")
}

/// Where the code view under `key` is scrolled: the first and last line its virtual list built
/// in its latest build (the lines on screen and the list's margin around them).
#[cfg(not(target_arch = "wasm32"))]
fn scroll(key: &str) -> Option<[u32; 2]> {
    VIEWS.with(|v| v.borrow().get(key).map(|&(_, first, last)| [first, last]))
}

/// Whether `--files-trace` records, so a view adds its calls only then.
#[cfg(not(target_arch = "wasm32"))]
pub fn on() -> bool {
    out().is_some()
}

/// A code view under `key` builds; the lines it builds next are this build's (`row`).
#[cfg(not(target_arch = "wasm32"))]
pub fn view() {
    if on() {
        BUILD.with(|b| b.set(b.get() + 1));
    }
}

/// The code view under `key` built line `n`.
#[cfg(not(target_arch = "wasm32"))]
pub fn row(key: &str, n: u32) {
    let build = BUILD.with(std::cell::Cell::get);
    VIEWS.with(|v| {
        let mut v = v.borrow_mut();
        let e = v.entry(key.to_owned()).or_insert((build, n, n));
        if e.0 != build {
            *e = (build, n, n);
        }
        e.1 = e.1.min(n);
        e.2 = e.2.max(n);
    });
}

/// Frame-trace hooks wired into [`opencode_code_view::CodeViewer::trace`].
pub fn hooks() -> TraceHooks {
    TraceHooks { on, view, row }
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// When each file's change reached the app, until its read lands.
    static CHANGED: RefCell<FxHashMap<(String, String), Instant>> = RefCell::new(FxHashMap::default());
    /// Landed reads waiting for the frame that shows them.
    static PENDING: RefCell<Vec<Pending>> = const { RefCell::new(Vec::new()) };
    /// Frames drawn since the oldest change still followed: (start, end, update ms, encode ms).
    static FRAMES: RefCell<Vec<(Instant, Instant, f64, f64)>> = const { RefCell::new(Vec::new()) };
    /// Each code view's lines built in its latest build: (build, first, last).
    static VIEWS: RefCell<FxHashMap<String, (u64, u32, u32)>> = RefCell::new(FxHashMap::default());
    static BUILD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Plugin VM calls run since the previous drawn frame (`--files-trace`).
    static PLUGIN: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}

/// Records one plugin VM call made during the current frame (`--files-trace`).
#[cfg(not(target_arch = "wasm32"))]
pub fn plugin(plugin: &str, kind: &str, name: &str, args: &str, us: u64) {
    if !on() {
        return;
    }
    PLUGIN.with(|l| {
        let mut l = l.borrow_mut();
        if l.len() < 128 {
            l.push(json!({ "plugin": plugin, "kind": kind, "name": name, "args": args, "us": us }));
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn us(origin: Instant, at: Instant) -> u64 {
    at.saturating_duration_since(origin).as_micros() as u64
}

/// A change to `path` reached the app (`filesystem.changed`).
#[cfg(not(target_arch = "wasm32"))]
pub fn changed(sid: &str, path: &str) {
    if out().is_none() {
        return;
    }
    CHANGED.with(|c| {
        c.borrow_mut().entry((sid.to_owned(), path.to_owned())).or_insert_with(Instant::now);
    });
}

/// A read landed and its text was swapped in, from `swap` until now.
#[cfg(not(target_arch = "wasm32"))]
pub fn landed(sid: &str, path: &str, attempt: u64, times: [Instant; 3], swap: Instant, doc: Option<&CodeDocState>) {
    let Some((_, origin)) = out() else { return };
    let end = Instant::now();
    let changed = CHANGED.with(|c| c.borrow_mut().remove(&(sid.to_owned(), path.to_owned())));
    // One scroll key serves both the `scroll_before` read and the pending line.
    let view_key = key(sid, path);
    let line = json!({
        "path": path,
        "attempt": attempt,
        "bytes": doc.map(|d| d.size_bytes()),
        "lines": doc.map(|d| d.line_count()),
        "doc": doc.map(|d| json!({
            "missing": d.content().is_missing(),
            "binary": d.content().is_binary(),
            "failed": d.content().is_failed(),
            "selection": d.selection().map(|s| [s.start, s.end]),
            "find": d.find_query(),
            "find_active": d.active_match_index(),
            "find_count": d.match_count(),
        })),
        "scroll_before": scroll(&view_key),
        "changed_us": changed.map(|t| us(*origin, t)),
        "read_start_us": us(*origin, times[0]),
        "read_bytes_us": us(*origin, times[1]),
        "read_ready_us": us(*origin, times[2]),
        "swap_start_us": us(*origin, swap),
        "swap_end_us": us(*origin, end),
        "swap_us": end.saturating_duration_since(swap).as_micros() as u64,
    });
    PENDING.with(|p| p.borrow_mut().push(Pending { line, from: changed.unwrap_or(times[0]), key: view_key }));
}

/// A read landed and wasn't shown: `why` (a failed refresh kept the text, or a newer read
/// follows).
#[cfg(not(target_arch = "wasm32"))]
pub fn kept(sid: &str, path: &str, attempt: u64, why: &str) {
    let Some((sender, origin)) = out() else { return };
    CHANGED.with(|c| c.borrow_mut().remove(&(sid.to_owned(), path.to_owned())));
    drop(sender.send(json!({ "path": path, "attempt": attempt, "kept": why, "at_us": us(*origin, Instant::now()) }).to_string()));
}

/// Review dispatched a diff read for `sid` at `revision`.
#[cfg(not(target_arch = "wasm32"))]
pub fn review_asked(sid: &str, revision: u64) {
    let Some((sender, origin)) = out() else { return };
    drop(sender.send(json!({ "review": "asked", "sid": sid, "revision": revision, "at_us": us(*origin, Instant::now()) }).to_string()));
}

/// Review landed a diff read for `sid` at `revision`, swapping on the UI thread since `swap`.
#[cfg(not(target_arch = "wasm32"))]
pub fn review_landed(sid: &str, revision: u64, swap: Instant, files: usize) {
    let Some((_, origin)) = out() else { return };
    let end = Instant::now();
    let line = json!({
        "review": "landed",
        "sid": sid,
        "revision": revision,
        "files": files,
        "swap_start_us": us(*origin, swap),
        "swap_end_us": us(*origin, end),
        "swap_us": end.saturating_duration_since(swap).as_micros() as u64,
    });
    PENDING.with(|p| p.borrow_mut().push(Pending { line, from: swap, key: String::new() }));
}

/// Each frame a window ran (`on_frame_encoded`): the first drawn one after a swap completes its
/// line.
#[cfg(not(target_arch = "wasm32"))]
pub fn frame(f: &rune::FrameEncoded) {
    let Some((sender, origin)) = out() else { return };
    if f.outcome() != rune::FrameOutcome::Drawn {
        return;
    }
    let plugin_calls = PLUGIN.with(|l| std::mem::take(&mut *l.borrow_mut()));
    let following = CHANGED.with(|c| !c.borrow().is_empty()) || PENDING.with(|p| !p.borrow().is_empty());
    if !following {
        FRAMES.with(|fr| fr.borrow_mut().clear());
        return;
    }
    let (update, encode) = (f.update_ms().unwrap_or(0.0), f.encode_ms().unwrap_or(0.0));
    FRAMES.with(|fr| {
        let mut fr = fr.borrow_mut();
        if fr.len() >= 4096 {
            fr.drain(..2048);
        }
        fr.push((f.started().unwrap_or(f.at()), f.at(), update, encode));
    });
    let pending: Vec<Pending> = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    for mut pending in pending {
        let frames: Vec<Value> = FRAMES.with(|fr| {
            fr.borrow()
                .iter()
                .filter(|(_, end, _, _)| *end >= pending.from)
                .map(|(start, end, u, e)| json!([us(*origin, *start), us(*origin, *end), u, e]))
                .collect()
        });
        pending.line["drawn_us"] = json!(us(*origin, f.at()));
        pending.line["drawn_update_ms"] = json!(update);
        pending.line["drawn_encode_ms"] = json!(encode);
        pending.line["frames"] = Value::Array(frames);
        pending.line["scroll_after"] = json!(scroll(&pending.key));
        pending.line["plugin"] = Value::Array(plugin_calls.clone());
        drop(sender.send(pending.line.to_string()));
    }
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn on() -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn view() {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn row(_key: &str, _n: u32) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn plugin(_plugin: &str, _kind: &str, _name: &str, _args: &str, _us: u64) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn changed(_sid: &str, _path: &str) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn landed(
    _sid: &str,
    _path: &str,
    _attempt: u64,
    _times: [Instant; 3],
    _swap: Instant,
    _doc: Option<&CodeDocState>,
) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn kept(_sid: &str, _path: &str, _attempt: u64, _why: &str) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn review_asked(_sid: &str, _revision: u64) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn review_landed(_sid: &str, _revision: u64, _swap: Instant, _files: usize) {}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn frame(_f: &rune::FrameEncoded) {}
