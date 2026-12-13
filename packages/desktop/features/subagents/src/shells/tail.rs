//! Following one shell's output, as Desktop's `shell-output-machine.ts` does: read from the
//! cursor, wait a second and read again while the shell runs (backing off after failures), and
//! read once more after it stops so its last output lands. A shell the server no longer knows
//! is missing. The caller runs the effects and feeds the results back.

/// Running output is read again this often (`SHELL_POLL_MS`), backing off to at most
/// `SHELL_MAX_BACKOFF_MS` after failures.
const POLL_MS: i64 = 1_000;
const MAX_BACKOFF_MS: i64 = 16_000;
/// Reads of a stopped shell that may fail before it counts as failed (`SHELL_EXITED_MAX_RETRIES`).
const EXITED_MAX_RETRIES: u32 = 3;
/// The output kept (`SHELL_OUTPUT_TAIL_BYTES`).
const TAIL_BYTES: usize = 64 * 1024;
/// Floor below which tail buffers do not shrink capacity after draining.
const TAIL_SHRINK_FLOOR: usize = 4096;

/// What has been read: the cursor the next read starts from and the output's last 64 KiB.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Text {
    pub cursor: u64,
    pub output: String,
}

/// A stop during a read owes one final read after that in-flight page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReadPhase {
    Live,
    Finishing,
    Final,
}

impl ReadPhase {
    fn begin(running: bool) -> Self { if running { Self::Live } else { Self::Final } }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tail {
    Reading { attempt: u64, text: Text, phase: ReadPhase, failures: u32 },
    Waiting { attempt: u64, text: Text, running: bool, failures: u32 },
    Complete { text: Text },
    Failed { text: Text },
    Missing { text: Text },
}

/// One page of output (`ShellOutputOutput.data`).
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    pub output: String,
    pub cursor: u64,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TailEvent {
    Running(bool),
    WaitElapsed { attempt: u64 },
    Read { attempt: u64, page: Page },
    ReadFailed { attempt: u64 },
    ReadMissing { attempt: u64 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum TailEffect {
    Read { attempt: u64, cursor: u64 },
    Wait { attempt: u64, ms: i64 },
}

impl Tail {
    pub fn text(&self) -> &Text {
        match self {
            Tail::Reading { text, .. } | Tail::Waiting { text, .. } | Tail::Complete { text } | Tail::Failed { text } | Tail::Missing { text } => text,
        }
    }
}

/// The follower of a shell just shown (`createShellFollowerState` with nothing cached).
pub fn start(running: bool) -> (Tail, Vec<TailEffect>) {
    (Tail::Reading { attempt: 1, text: Text::default(), phase: ReadPhase::begin(running), failures: 0 }, vec![TailEffect::Read { attempt: 1, cursor: 0 }])
}

/// The follower of a shell shown again with `text` read before (`createShellFollowerState` with
/// it cached): a shell read to its end and still stopped reads nothing; any other carries on
/// from the cursor.
pub fn resume(text: Text, complete: bool, running: bool) -> (Tail, Vec<TailEffect>) {
    if complete && !running {
        return (Tail::Complete { text }, Vec::new());
    }
    let cursor = text.cursor;
    (Tail::Reading { attempt: 1, text, phase: ReadPhase::begin(running), failures: 0 }, vec![TailEffect::Read { attempt: 1, cursor }])
}

/// `transitionShellFollower`.
pub fn step(state: Tail, event: TailEvent) -> (Tail, Vec<TailEffect>) {
    if matches!(state, Tail::Missing { .. }) {
        return (state, Vec::new());
    }
    match event {
        TailEvent::Running(running) => running_changed(state, running),
        TailEvent::WaitElapsed { attempt: a } => match state {
            Tail::Waiting { attempt, text, running, failures } if a == attempt => read(attempt, text, running, failures),
            other => (other, Vec::new()),
        },
        TailEvent::ReadMissing { attempt: a } => match state {
            Tail::Reading { attempt, text, .. } if a == attempt => (Tail::Missing { text }, Vec::new()),
            other => (other, Vec::new()),
        },
        TailEvent::ReadFailed { attempt: a } => match state {
            Tail::Reading { attempt, text, phase, failures } if a == attempt => {
                if phase == ReadPhase::Finishing { return read(attempt, text, false, 0); }
                let running = phase == ReadPhase::Live;
                let failures = failures + 1;
                if !running && failures > EXITED_MAX_RETRIES {
                    return (Tail::Failed { text }, Vec::new());
                }
                backoff(attempt, text, running, failures)
            }
            other => (other, Vec::new()),
        },
        TailEvent::Read { attempt: a, page } => match state {
            Tail::Reading { attempt, text, phase, .. } if a == attempt => {
                let advanced = page.cursor > text.cursor;
                let text = Text { cursor: text.cursor.max(page.cursor), output: append_tail(text.output, &page.output) };
                if phase == ReadPhase::Live {
                    let attempt = attempt + 1;
                    return (Tail::Waiting { attempt, text, running: true, failures: 0 }, vec![TailEffect::Wait { attempt, ms: POLL_MS }]);
                }
                // A read that started while the shell ran may have missed its last output, so it's read once more.
                if phase == ReadPhase::Finishing || (text.cursor < page.size && advanced) {
                    return read(attempt, text, false, 0);
                }
                (Tail::Complete { text }, Vec::new())
            }
            other => (other, Vec::new()),
        },
    }
}

fn running_changed(state: Tail, running: bool) -> (Tail, Vec<TailEffect>) {
    match state {
        Tail::Complete { text } | Tail::Failed { text } if running => read(0, text, true, 0),
        // The read in flight still counts; the next one decides whether the output is final.
        Tail::Reading { attempt, text, phase, .. } if (phase == ReadPhase::Live) != running => {
            let phase = if running { ReadPhase::Live } else { ReadPhase::Finishing };
            (Tail::Reading { attempt, text, phase, failures: 0 }, Vec::new())
        }
        Tail::Waiting { attempt, text, running: was, failures } if was != running => {
            if running {
                return (Tail::Waiting { attempt, text, running, failures }, Vec::new());
            }
            // Stopped between polls or during a backoff: read its final output now.
            read(attempt, text, false, 0)
        }
        other => (other, Vec::new()),
    }
}

fn read(attempt: u64, text: Text, running: bool, failures: u32) -> (Tail, Vec<TailEffect>) {
    let attempt = attempt + 1;
    let cursor = text.cursor;
    (Tail::Reading { attempt, text, phase: ReadPhase::begin(running), failures }, vec![TailEffect::Read { attempt, cursor }])
}

fn backoff(attempt: u64, text: Text, running: bool, failures: u32) -> (Tail, Vec<TailEffect>) {
    let attempt = attempt + 1;
    let ms = MAX_BACKOFF_MS.min(POLL_MS << (failures.saturating_sub(1)).min(8));
    (Tail::Waiting { attempt, text, running, failures }, vec![TailEffect::Wait { attempt, ms }])
}

fn append_tail(mut existing: String, incoming: &str) -> String {
    if incoming.len() >= TAIL_BYTES {
        let cut = incoming.ceil_char_boundary(incoming.len() - TAIL_BYTES);
        existing.clear();
        existing.push_str(&incoming[cut..]);
        trim_tail_capacity(&mut existing);
        return existing;
    }
    if !incoming.is_empty() {
        let keep_existing = TAIL_BYTES - incoming.len();
        if existing.len() > keep_existing {
            let cut = existing.ceil_char_boundary(existing.len() - keep_existing);
            existing.drain(..cut);
        }
        existing.push_str(incoming);
    }
    keep_tail(existing)
}

fn keep_tail(mut s: String) -> String {
    if s.len() > TAIL_BYTES {
        let cut = s.ceil_char_boundary(s.len() - TAIL_BYTES);
        s.drain(..cut);
    }
    trim_tail_capacity(&mut s);
    s
}

fn trim_tail_capacity(s: &mut String) {
    let floor = s.len().max(TAIL_SHRINK_FLOOR);
    if s.capacity() > floor.saturating_mul(2) {
        s.shrink_to(floor);
    }
}
