//! Debounced save scheduler for `plugin.terminal`: the newest snapshot per server waits in
//! `PENDING` behind an explicit [`SavePhase`] state machine (1 s structural, 60–300 s title-only),
//! a saver thread writes it, and [`flush`] lands everything on window close or app quit.

use std::time::Duration;

use super::Snapshot;

const SAVE_DELAY: Duration = Duration::from_millis(1000);
/// Delay and minimum gap for passive OSC title-only saves so shells/spinners updating their
/// window title repeatedly do not re-capture and rewrite 2,000-row VT buffers continuously
/// (structural changes still save in 1 s, and window close / app quit flush immediately).
const TITLE_SAVE_DELAY: Duration = Duration::from_secs(60);
const TITLE_SAVE_COOLDOWN: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SaveUrgency { Normal, Title }

#[derive(Clone, Copy, PartialEq, Eq)]
struct Armed { urgency: SaveUrgency, generation: u64 }

/// Explicit persistence scheduler state machine (replaces `timer`/`in_flight`/`flush_requested`).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SavePhase {
    #[default]
    Idle,
    Armed(Armed),
    Flushing,
    Writing { full: bool, upgrade: bool, next: Option<Armed> },
}

enum SaveEvent {
    Queued { urgency: SaveUrgency, now: rune::time::Instant },
    SpawnFailed(u64),
    Begin { expected: Option<u64>, has_snapshots: bool },
    CheckUpgrade,
    Finish { wrote_any: bool, now: rune::time::Instant },
    Flush { has_snapshots: bool },
    #[cfg(not(target_arch = "wasm32"))]
    FlushSpawnFailed,
}

enum SaveEffect { None, SpawnTimer(Duration, u64), Write(bool), Upgrade, SpawnFlush }

struct PendingSaves {
    snapshots: Vec<Snapshot>,
    phase: SavePhase,
    next_gen: u64,
    last_write: Option<rune::time::Instant>,
}

impl PendingSaves {
    const fn new() -> Self { Self { snapshots: Vec::new(), phase: SavePhase::Idle, next_gen: 0, last_write: None } }

    fn step(&mut self, event: SaveEvent) -> SaveEffect {
        match event {
            SaveEvent::Queued { urgency, now } => {
                let cur = match self.phase {
                    SavePhase::Idle => None,
                    SavePhase::Armed(a) => Some(a),
                    SavePhase::Writing { next, .. } => next,
                    SavePhase::Flushing => return SaveEffect::None,
                };
                let delay = match (cur, urgency) {
                    (Some(Armed { urgency: SaveUrgency::Normal, .. }), _)
                    | (Some(Armed { urgency: SaveUrgency::Title, .. }), SaveUrgency::Title) => return SaveEffect::None,
                    (_, SaveUrgency::Normal) => SAVE_DELAY,
                    (None, SaveUrgency::Title) => self
                        .last_write
                        .map_or(TITLE_SAVE_DELAY, |at| (at + TITLE_SAVE_COOLDOWN).saturating_duration_since(now).max(TITLE_SAVE_DELAY)),
                };
                self.next_gen = self.next_gen.wrapping_add(1);
                let armed = Armed { urgency, generation: self.next_gen };
                match &mut self.phase {
                    SavePhase::Writing { next, .. } => *next = Some(armed),
                    phase => *phase = SavePhase::Armed(armed),
                }
                SaveEffect::SpawnTimer(delay, armed.generation)
            }
            SaveEvent::SpawnFailed(g) => {
                match &mut self.phase {
                    SavePhase::Armed(a) if a.generation == g => self.phase = SavePhase::Idle,
                    SavePhase::Writing { next, .. } if next.is_some_and(|a| a.generation == g) => *next = None,
                    _ => {}
                }
                SaveEffect::None
            }
            SaveEvent::Begin { expected, has_snapshots } => {
                if let Some(want) = expected
                    && !matches!(self.phase, SavePhase::Armed(a) if a.generation == want)
                {
                    return SaveEffect::None;
                }
                if !has_snapshots {
                    self.phase = SavePhase::Idle;
                    return SaveEffect::None;
                }
                let full = expected.is_none();
                self.phase = SavePhase::Writing { full, upgrade: false, next: None };
                SaveEffect::Write(full)
            }
            SaveEvent::CheckUpgrade => match &mut self.phase {
                SavePhase::Writing { full: false, upgrade, .. } if *upgrade => {
                    *upgrade = false;
                    SaveEffect::Upgrade
                }
                _ => SaveEffect::None,
            },
            SaveEvent::Finish { wrote_any, now } => {
                if wrote_any { self.last_write = Some(now); }
                self.phase = match self.phase {
                    SavePhase::Writing { next: Some(a), .. } => SavePhase::Armed(a),
                    _ => SavePhase::Idle,
                };
                SaveEffect::None
            }
            SaveEvent::Flush { has_snapshots } => match self.phase {
                SavePhase::Idle if !has_snapshots => SaveEffect::None,
                SavePhase::Writing { full, .. } => {
                    self.phase = SavePhase::Writing { full, upgrade: !full, next: None };
                    SaveEffect::SpawnFlush
                }
                SavePhase::Idle | SavePhase::Armed(_) | SavePhase::Flushing => {
                    self.phase = SavePhase::Flushing;
                    SaveEffect::SpawnFlush
                }
            },
            #[cfg(not(target_arch = "wasm32"))]
            SaveEvent::FlushSpawnFailed => {
                if self.phase == SavePhase::Flushing { self.phase = SavePhase::Idle; }
                SaveEffect::None
            }
        }
    }
}

/// The newest snapshot of each server waiting to be written, and its debounce schedule. Structural
/// changes wait 1 s; passive OSC title updates coalesce over 60–300 s (close/quit flushes at once).
static PENDING: std::sync::Mutex<PendingSaves> = std::sync::Mutex::new(PendingSaves::new());
/// Held across a take and its writes, so an older capture never lands after a newer one.
static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn pending() -> std::sync::MutexGuard<'static, PendingSaves> {
    PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Approximate heap bytes retained by the queued `PENDING` save snapshots (0 while a save holds it).
pub(super) fn pending_estimated_bytes() -> usize {
    PENDING.try_lock().ok().map_or(0, |p| {
        p.snapshots
            .iter()
            .map(Snapshot::estimated_bytes)
            .fold(p.snapshots.capacity().saturating_mul(std::mem::size_of::<Snapshot>()), usize::saturating_add)
    })
}

pub(super) fn save(mut snapshot: Snapshot, urgency: SaveUrgency) {
    let effect = {
        let mut p = pending();
        let mut merged_urgency = urgency;
        p.snapshots.retain(|s| {
            if s.server == snapshot.server {
                if s.urgency == SaveUrgency::Normal { merged_urgency = SaveUrgency::Normal; }
                false
            } else {
                true
            }
        });
        snapshot.urgency = merged_urgency;
        p.snapshots.push(snapshot);
        p.step(SaveEvent::Queued { urgency: merged_urgency, now: rune::time::Instant::now() })
    };
    if let SaveEffect::SpawnTimer(delay, g) = effect
        // No task thread: the next save tries again, and a flush writes it.
        && rune::task::spawn_after("terminal-saves", delay, move || write_pending(Some(g))).is_err()
    {
        pending().step(SaveEvent::SpawnFailed(g));
    }
}

fn write_pending(expected: Option<u64>) {
    let _writing = WRITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (waiting, full_capture) = {
        let mut p = pending();
        let has_snapshots = !p.snapshots.is_empty();
        let SaveEffect::Write(full) = p.step(SaveEvent::Begin { expected, has_snapshots }) else { return };
        (std::mem::take(&mut p.snapshots), full)
    };
    let mut wrote_any = false;
    for snap in &waiting { wrote_any |= snap.write(full_capture); }
    // If `flush()` entered during a partial timer save, upgrade non-superseded snapshots before releasing `WRITING`.
    let upgrade = matches!(pending().step(SaveEvent::CheckUpgrade), SaveEffect::Upgrade);
    if upgrade {
        for snap in &waiting {
            let superseded = pending().snapshots.iter().any(|s| s.server == snap.server);
            if !superseded { wrote_any |= snap.write(true); }
        }
    }
    pending().step(SaveEvent::Finish { wrote_any, now: rune::time::Instant::now() });
}

/// A window closes or the app quits: the saves waiting (or currently in flight) land in storage
/// with full VT scrollback capture (up to a second), before the storage's own flush.
pub fn flush() {
    let should_flush = {
        let mut p = pending();
        let has_snapshots = !p.snapshots.is_empty();
        matches!(p.step(SaveEvent::Flush { has_snapshots }), SaveEffect::SpawnFlush)
    };
    if !should_flush { return; }
    #[cfg(target_arch = "wasm32")]
    write_pending(None);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (done, wait) = std::sync::mpsc::sync_channel(1);
        if rune::task::spawn("terminal-saves", move || { write_pending(None); done.send(()).ok(); }).is_ok() {
            wait.recv_timeout(Duration::from_secs(1)).ok();
        } else {
            pending().step(SaveEvent::FlushSpawnFailed);
        }
    }
}
