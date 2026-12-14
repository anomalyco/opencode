//! Reply-path checks are reads: discovering a path during a view starts work, but isn't a
//! reason to run the view again. Only an answer that turns plain code into a link is one.
//! The same store holds a reply's media checks (`media.rs`), asked with their own resolver.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, channel};

use rune::Waker;
use rune::time::Instant;
use rustc_hash::FxHashMap;

use super::{FOUND_FOR, MISSING_FOR, ReplyMatch};

enum Check {
    Checking { attempt: u64, prev: Option<ReplyMatch> },
    Answer { result: Option<ReplyMatch>, at: Instant },
}

/// Keep checks for the bounded working set. Check results are hints, not authorization to
/// open a path: a click resolves the link again on the current server.
const MAX_SESSIONS: usize = 32;
const MAX_CODES: usize = 1024;
const MAX_KEY_BYTES: usize = 256 * 1024;

struct Paths {
    base: String,
    directory: String,
    home: String,
    entries: FxHashMap<String, Check>,
    bytes: usize,
    used: u64,
    rev: u64,
}

impl Paths {
    fn new(base: &str, directory: &str, home: &str, serial: u64) -> Self {
        Self {
            base: base.into(),
            directory: directory.into(),
            home: home.into(),
            entries: FxHashMap::default(),
            bytes: 0,
            used: serial,
            rev: serial,
        }
    }

    fn expire(&mut self, now: Instant) {
        self.entries.retain(|key, c| {
            // A retained row may still be drawing a link. Keep its last positive answer
            // until revalidation says the link is gone, including when this cache is full.
            let expired = matches!(c, Check::Answer { result: None, at } if now.duration_since(*at) >= MISSING_FOR);
            if expired {
                self.bytes -= key.len();
            }
            !expired
        });
    }
}

struct Answer {
    sid: String,
    attempt: u64,
    entries: Vec<(String, Option<ReplyMatch>)>,
}

fn reply_match_bytes(m: &Option<ReplyMatch>) -> usize {
    match m {
        Some(ReplyMatch::Substituted(s)) => s.capacity(),
        Some(ReplyMatch::Exact { .. } | ReplyMatch::Picker) | None => 0,
    }
}

fn answer_bytes(a: &Answer) -> usize {
    let base = a
        .sid
        .capacity()
        .saturating_add(a.entries.capacity().saturating_mul(std::mem::size_of::<(String, Option<ReplyMatch>)>()));
    a.entries.iter().fold(base, |acc, (code, res)| {
        acc.saturating_add(code.capacity()).saturating_add(reply_match_bytes(res))
    })
}

pub(crate) struct Replies {
    sessions: RefCell<FxHashMap<String, Paths>>,
    attempt: Cell<u64>,
    out: Sender<Answer>,
    answers: Receiver<Answer>,
    /// Buffered channel answers observed during read-only inspection so `estimated_bytes` counts
    /// queued worker replies without dropping them before `land`.
    queued: RefCell<VecDeque<Answer>>,
}

impl Default for Replies {
    fn default() -> Self {
        let (out, answers) = channel();
        Self {
            sessions: Default::default(),
            attempt: Cell::new(0),
            out,
            answers,
            queued: RefCell::new(VecDeque::new()),
        }
    }
}

impl Replies {
    pub(crate) fn retain(&self, keep: impl Fn(&str) -> bool) {
        self.sessions.borrow_mut().retain(|sid, _| keep(sid));
    }

    pub(crate) fn version(&self, sid: &str) -> u64 {
        self.sessions.borrow().get(sid).map_or(0, |p| p.rev)
    }

    /// The answers known for `codes`, starting a check of the rest on a worker. `base`,
    /// `directory` and `home` are what the answers hold for: another of any starts the session
    /// over. `resolver` builds what answers one code, and runs only when there is one to ask.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read<R: Fn(&str) -> Option<ReplyMatch> + Send + 'static>(
        &self,
        sid: &str,
        codes: Vec<String>,
        base: &str,
        directory: impl FnOnce() -> String,
        home: &str,
        wake: Option<&Waker>,
        resolver: impl FnOnce() -> R,
    ) -> Option<Vec<(String, ReplyMatch)>> {
        let now = Instant::now();
        let attempt = self.attempt.get().wrapping_add(1);
        self.attempt.set(attempt);
        let mut ask = Vec::new();
        let mut found = Vec::new();
        let mut sessions = self.sessions.borrow_mut();
        let directory = directory();
        let paths = if let Some(existing) = sessions.get_mut(sid) {
            if existing.base != base || existing.directory != directory || existing.home != home {
                *existing = Paths::new(base, &directory, home, attempt);
            }
            existing
        } else {
            if sessions.len() >= MAX_SESSIONS
                && let Some(old) = sessions.iter().min_by_key(|(_, p)| p.used).map(|(k, _)| k.clone())
            {
                sessions.remove(&old);
            }
            sessions
                .entry(sid.to_owned())
                .or_insert_with(|| Paths::new(base, &directory, home, attempt))
        };
        paths.used = attempt;
        if paths.entries.len() >= MAX_CODES || paths.bytes >= MAX_KEY_BYTES {
            paths.expire(now);
        }
        for code in codes {
            match paths.entries.get_mut(&code) {
                Some(Check::Checking { prev, .. }) => {
                    if let Some(hit) = prev {
                        found.push((code, hit.clone()));
                    }
                }
                Some(Check::Answer { result, at })
                    if now.duration_since(*at) < if result.is_some() { FOUND_FOR } else { MISSING_FOR } =>
                {
                    if let Some(hit) = result {
                        found.push((code, hit.clone()));
                    }
                }
                Some(slot) => {
                    let prev = match slot {
                        Check::Answer { result, .. } => result.take(),
                        Check::Checking { .. } => None,
                    };
                    if let Some(hit) = &prev {
                        found.push((code.clone(), hit.clone()));
                    }
                    *slot = Check::Checking { attempt, prev };
                    ask.push(code);
                }
                None => {
                    if paths.entries.len() >= MAX_CODES || code.len() > MAX_KEY_BYTES - paths.bytes {
                        continue;
                    }
                    paths.bytes += code.len();
                    paths.entries.insert(code.clone(), Check::Checking { attempt, prev: None });
                    ask.push(code);
                }
            }
        }
        if !ask.is_empty() {
            let (out, wake, resolve, session) = (self.out.clone(), wake.cloned(), resolver(), sid.to_owned());
            let started = rune::task::spawn("reply-code-links", move || {
                let entries = ask
                    .into_iter()
                    .map(|code| {
                        let result = resolve(&code);
                        (code, result)
                    })
                    .collect();
                if out.send(Answer { sid: session, attempt, entries }).is_ok()
                    && let Some(wake) = wake
                {
                    wake();
                }
            });
            if started.is_err() {
                paths.entries.retain(|key, c| {
                    let failed = matches!(c, Check::Checking { attempt: a, .. } if *a == attempt);
                    if !failed {
                        return true;
                    }
                    if let Check::Checking { prev: Some(hit), .. } = c {
                        *c = Check::Answer { result: Some(hit.clone()), at: now };
                        return true;
                    }
                    paths.bytes -= key.len();
                    false
                });
            }
        }
        (!found.is_empty()).then_some(found)
    }

    /// Approximate heap bytes retained by cached reply/media path checks and any queued worker
    /// answers awaiting `land()`.
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = 0usize;
        if let Ok(sessions) = self.sessions.try_borrow() {
            total = total.saturating_add(
                sessions
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, Paths)>() + 1),
            );
            for (sid, paths) in sessions.iter() {
                total = total
                    .saturating_add(sid.capacity())
                    .saturating_add(paths.base.capacity())
                    .saturating_add(paths.directory.capacity())
                    .saturating_add(paths.home.capacity())
                    .saturating_add(
                        paths
                            .entries
                            .capacity()
                            .saturating_mul(std::mem::size_of::<(String, Check)>() + 1),
                    );
                for (code, check) in &paths.entries {
                    let match_bytes = match check {
                        Check::Checking { prev, .. } => reply_match_bytes(prev),
                        Check::Answer { result, .. } => reply_match_bytes(result),
                    };
                    total = total.saturating_add(code.capacity()).saturating_add(match_bytes);
                }
            }
        }
        if let Ok(mut queued) = self.queued.try_borrow_mut() {
            queued.extend(self.answers.try_iter());
            total = total.saturating_add(queued.capacity().saturating_mul(std::mem::size_of::<Answer>()));
            for ans in queued.iter() {
                total = total.saturating_add(answer_bytes(ans));
            }
        }
        total
    }

    pub(crate) fn land(&self, shown: Option<&str>) -> bool {
        let mut changed = false;
        loop {
            let next = self
                .queued
                .borrow_mut()
                .pop_front()
                .or_else(|| self.answers.try_recv().ok());
            let Some(answer) = next else { break };
            let mut sessions = self.sessions.borrow_mut();
            let Some(paths) = sessions.get_mut(&answer.sid) else { continue };
            let mut links = false;
            let now = Instant::now();
            for (code, result) in answer.entries {
                let Some(state) = paths.entries.get_mut(&code) else { continue };
                let Check::Checking { attempt, prev } = state else { continue };
                if *attempt != answer.attempt {
                    continue;
                }
                // A recheck never clears the old link while the answer is on its way. Only
                // a different answer (existence or resolved target) changes what a row draws.
                links |= result != *prev;
                *state = Check::Answer { result, at: now };
            }
            if links {
                paths.rev = paths.rev.wrapping_add(1);
                changed |= shown == Some(&answer.sid);
            }
        }
        changed
    }
}
