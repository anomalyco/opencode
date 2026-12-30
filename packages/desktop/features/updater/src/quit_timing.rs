//! Best-effort `<updates>/parent-quit-timing.json` emitted only during an updater handoff quit.
//!
//! Normal runtime and plain quits exit after a single `handoff_quit()` atomic load with zero
//! clock reads, mutex locks, allocations, or filesystem writes.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::Path;
use std::sync::Mutex;

use rune::time::{Instant, SystemTime, UNIX_EPOCH};
use serde_json::{Map, Value};

const FILE_NAME: &str = "parent-quit-timing.json";
const MARK_START: &str = "quit.start";
const MARK_END: &str = "quit.end";

struct Session {
    origin: Instant,
    entered_realtime_us: u64,
    marks: BTreeMap<&'static str, u64>,
}

enum State {
    Idle,
    Recording(Session),
    Flushed,
}

enum Event {
    Begin {
        origin: Instant,
        entered_realtime_us: u64,
    },
    Mark {
        phase: &'static str,
        at: Instant,
        overwrite: bool,
    },
    Flush {
        at: Instant,
    },
}

struct Snapshot {
    entered_realtime_us: u64,
    marks: BTreeMap<&'static str, u64>,
}

enum Effect {
    None,
    Write(Snapshot),
}

static STATE: Mutex<State> = Mutex::new(State::Idle);

fn step(state: &mut State, event: Event) -> Effect {
    match event {
        Event::Begin {
            origin,
            entered_realtime_us,
        } => {
            if matches!(state, State::Idle) {
                let mut marks = BTreeMap::new();
                marks.insert(MARK_START, 0);
                *state = State::Recording(Session {
                    origin,
                    entered_realtime_us,
                    marks,
                });
            }
            Effect::None
        }
        Event::Mark {
            phase,
            at,
            overwrite,
        } => {
            if let State::Recording(session) = state {
                let delta_us = delta_micros(session.origin, at);
                if overwrite {
                    session.marks.insert(phase, delta_us);
                } else {
                    session.marks.entry(phase).or_insert(delta_us);
                }
            }
            Effect::None
        }
        Event::Flush { at } => {
            if !matches!(state, State::Recording(_)) {
                return Effect::None;
            }
            match std::mem::replace(state, State::Flushed) {
                State::Recording(mut session) => {
                    session
                        .marks
                        .insert(MARK_END, delta_micros(session.origin, at));
                    Effect::Write(Snapshot {
                        entered_realtime_us: session.entered_realtime_us,
                        marks: session.marks,
                    })
                }
                State::Idle | State::Flushed => Effect::None,
            }
        }
    }
}

fn delta_micros(origin: Instant, at: Instant) -> u64 {
    u64::try_from(at.saturating_duration_since(origin).as_micros()).unwrap_or(u64::MAX)
}

#[allow(clippy::disallowed_methods)]
fn now_epoch_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_micros()).ok())
        .unwrap_or(0)
}

fn encode_json(pid: u32, version: &str, snapshot: &Snapshot) -> Option<Vec<u8>> {
    let mut marks = Map::new();
    for (&phase, &delta_us) in &snapshot.marks {
        marks.insert(phase.to_owned(), Value::from(delta_us));
    }
    let mut root = Map::new();
    root.insert("pid".to_owned(), Value::from(pid));
    root.insert("version".to_owned(), Value::from(version));
    root.insert(
        "entered_realtime_us".to_owned(),
        Value::from(snapshot.entered_realtime_us),
    );
    root.insert("marks_delta_us".to_owned(), Value::Object(marks));
    let mut bytes = serde_json::to_vec_pretty(&Value::Object(root)).ok()?;
    bytes.push(b'\n');
    Some(bytes)
}

fn write_atomic_nosync(dir: &Path, pid: u32, entered_realtime_us: u64, bytes: &[u8]) {
    if net_trust::sidecar::is_reparse_or_symlink(dir) || std::fs::create_dir_all(dir).is_err() {
        return;
    }
    if net_trust::sidecar::is_reparse_or_symlink(dir) {
        return;
    }
    let path = dir.join(FILE_NAME);
    if net_trust::sidecar::is_reparse_or_symlink(&path) {
        return;
    }
    let tmp = dir.join(format!(".{FILE_NAME}.tmp-{pid}-{entered_realtime_us}"));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let Ok(mut file) = opts.open(&tmp) else {
        return;
    };
    let wrote = file.write_all(bytes).is_ok();
    drop(file);
    if !wrote || std::fs::rename(&tmp, &path).is_err() {
        std::fs::remove_file(&tmp).ok();
    }
}

fn record(phase: &'static str, overwrite: bool) {
    if !crate::handoff_quit() {
        return;
    }
    let at = rune::time::now();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Effect::None = step(
        &mut state,
        Event::Mark {
            phase,
            at,
            overwrite,
        },
    ) else {
        return;
    };
}

/// Anchors `quit.start` immediately before latching `handoff_quit()` and requesting app exit.
pub(crate) fn begin() {
    let origin = rune::time::now();
    let entered_realtime_us = now_epoch_us();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Effect::None = step(
        &mut state,
        Event::Begin {
            origin,
            entered_realtime_us,
        },
    ) else {
        return;
    };
}

/// Records or updates a handoff-quit phase delta in microseconds (no-op unless `handoff_quit()`).
#[inline]
pub fn mark(phase: &'static str) {
    record(phase, true);
}

/// Records a handoff-quit phase delta only on its first occurrence (no-op unless `handoff_quit()`).
#[inline]
pub fn mark_once(phase: &'static str) {
    record(phase, false);
}

/// Records `quit.end` and writes `<updates>/parent-quit-timing.json` best-effort (no-op unless
/// `handoff_quit()`).
pub fn flush() {
    if !crate::handoff_quit() {
        return;
    }
    let at = rune::time::now();
    let effect = {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        step(&mut state, Event::Flush { at })
    };
    let Effect::Write(snapshot) = effect else {
        return;
    };
    let Some(dir) = crate::updates_dir() else {
        return;
    };
    let pid = std::process::id();
    let Some(bytes) = encode_json(pid, crate::build_version(), &snapshot) else {
        return;
    };
    write_atomic_nosync(&dir, pid, snapshot.entered_realtime_us, &bytes);
}
