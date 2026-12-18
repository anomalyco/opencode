//! Reply-path checks are reads: discovering a path during a view starts work, but isn't a
//! reason to run the view again. Only an answer that turns plain code into a link is one.
//! The same store holds a reply's media checks (`media.rs`), asked with their own resolver.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use opencode_kit::async_task::spawn_async;
use opencode_kit::client::Server;
use rune::Waker;
use rune::time::Instant;
use rustc_hash::{FxHashMap, FxHashSet};

use super::resolve::{MAX_MISSING_PARENTS, MissingParents, ResolveOutcome};
use super::syntax::{file_link, is_absolute_link, strip_parent_prefix};
use super::{FAILED_FOR, FOUND_FOR, MISSING_FOR, MISSING_LOCATION_FOR, MediaProbe, ReplyMatch};

pub(super) enum Resolver {
    Reply { server: Server, dir: String, home: String },
    Media { server: Option<Server>, dir: String, probes: Vec<(String, MediaProbe)> },
}

impl Resolver {
    async fn resolve(&self, code: &str, missing: &mut MissingParents) -> ResolveOutcome {
        match self {
            Self::Reply { server, dir, home } => {
                super::resolve::resolve_reply_path(server, dir, home, code, missing).await
            }
            Self::Media { server, dir, probes } => {
                let Some((_, probe)) = probes.iter().find(|(k, _)| k == code) else {
                    return ResolveOutcome::Missing;
                };
                // Where the file lies is the probe's own; a reply's links alone tell inside from out.
                probe.resolve(server.as_ref(), dir, missing).await
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MissKind {
    Missing,
    Failed,
}

fn answer_ttl(result: &Option<ReplyMatch>, miss: MissKind) -> Duration {
    if result.is_some() {
        FOUND_FOR
    } else if miss == MissKind::Failed {
        FAILED_FOR
    } else {
        MISSING_FOR
    }
}

enum Check {
    Checking { attempt: u64, prev: Option<ReplyMatch> },
    Answer { result: Option<ReplyMatch>, miss: MissKind, at: Option<Instant> },
}

/// Keep checks for the bounded working set. Check results are hints, not authorization to
/// open a path: a click resolves the link again on the current server.
const MAX_SESSIONS: usize = 32;
const MAX_CODES: usize = 1024;
const MAX_KEY_BYTES: usize = 256 * 1024;
const MAX_RECENT_CREATED: usize = 64;

struct Paths {
    base: String,
    directory: String,
    home: String,
    entries: FxHashMap<String, Check>,
    missing_parents: FxHashMap<String, Instant>,
    recent_created: Vec<(u64, String)>,
    missing_location_at: Option<Instant>,
    generation: u64,
    neg_gen: u64,
    full_neg_gen: u64,
    file_neg_gen: u64,
    bytes: usize,
    used: u64,
    rev: u64,
    dirty: bool,
}

impl Paths {
    fn new(base: &str, directory: &str, home: &str, serial: u64) -> Self {
        Self {
            base: base.into(),
            directory: directory.into(),
            home: home.into(),
            entries: FxHashMap::default(),
            missing_parents: FxHashMap::default(),
            recent_created: Vec::new(),
            missing_location_at: None,
            generation: serial,
            neg_gen: 0,
            full_neg_gen: 0,
            file_neg_gen: 0,
            bytes: 0,
            used: serial,
            rev: serial,
            dirty: false,
        }
    }

    fn has_checking(&self) -> bool {
        self.entries.values().any(|c| matches!(c, Check::Checking { .. }))
    }

    fn clear_recent_created(&mut self) {
        if !self.recent_created.is_empty() || self.recent_created.capacity() > 0 {
            self.recent_created.clear();
            self.recent_created.shrink_to(0);
        }
    }

    fn record_created_file(&mut self, rel_cmp: &str) {
        self.file_neg_gen = self.file_neg_gen.wrapping_add(1);
        if self.recent_created.len() >= MAX_RECENT_CREATED {
            self.clear_recent_created();
            self.full_neg_gen = self.full_neg_gen.wrapping_add(1);
            return;
        }
        self.recent_created.push((self.file_neg_gen, rel_cmp.to_owned()));
    }

    fn created_since(&self, since: u64, parent: &str) -> bool {
        self.recent_created.iter().any(|(g, rel_cmp)| *g > since && parent_matches_created(parent, rel_cmp))
    }

    fn prune_missing_parents(&mut self, now: Instant) {
        self.missing_parents.retain(|key, at| {
            let keep = now.duration_since(*at) < MISSING_FOR;
            if !keep {
                self.bytes = self.bytes.saturating_sub(key.len());
            }
            keep
        });
    }

    fn expire(&mut self, now: Instant) {
        if self.missing_location_at.is_some_and(|at| now.duration_since(at) >= MISSING_LOCATION_FOR) {
            self.missing_location_at = None;
        }
        self.prune_missing_parents(now);
        self.entries.retain(|key, c| {
            // A retained row may still be drawing a link. Keep its last positive answer
            // until revalidation says the link is gone, including when this cache is full.
            let expired = matches!(
                c,
                Check::Answer { result: None, miss, at }
                    if (*at).is_none_or(|t| now.duration_since(t) >= answer_ttl(&None, *miss))
            );
            if expired {
                self.bytes = self.bytes.saturating_sub(key.len());
            }
            !expired
        });
    }

    fn reset_negative(
        &mut self,
        clear_entry: impl Fn(&str, &str, &str) -> bool,
        clear_parent: impl Fn(&str) -> bool,
    ) -> bool {
        let (dir, home) = (self.directory.as_str(), self.home.as_str());
        let mut changed = self.missing_location_at.take().is_some();
        self.missing_parents.retain(|key, _| {
            if clear_parent(key) {
                self.bytes = self.bytes.saturating_sub(key.len());
                changed = true;
                false
            } else {
                true
            }
        });
        let mut matched_checking = false;
        self.entries.retain(|key, c| match c {
            Check::Answer { result: None, .. } if clear_entry(key, dir, home) => {
                self.bytes = self.bytes.saturating_sub(key.len());
                changed = true;
                false
            }
            Check::Checking { .. } if !changed && !matched_checking => {
                matched_checking = clear_entry(key, dir, home);
                true
            }
            _ => true,
        });
        if changed {
            self.rev = self.rev.wrapping_add(1);
            self.dirty = true;
        }
        if changed || matched_checking {
            self.neg_gen = self.neg_gen.wrapping_add(1);
        }
        changed
    }
}

type AnswerEntry = (String, Option<ReplyMatch>, MissKind);

struct Answer {
    sid: String,
    attempt: u64,
    generation: u64,
    neg_gen: u64,
    full_neg_gen: u64,
    file_neg_gen: u64,
    entries: Vec<AnswerEntry>,
    missing_parents: Vec<String>,
    missing_location: bool,
    queued_bytes: usize,
}

fn reply_match_bytes(m: &Option<ReplyMatch>) -> usize {
    match m {
        Some(ReplyMatch::Substituted(s)) => s.capacity(),
        Some(ReplyMatch::Exact { .. } | ReplyMatch::Picker) | None => 0,
    }
}

fn answer_bytes(sid: &str, entries: &Vec<AnswerEntry>, missing_parents: &Vec<String>) -> usize {
    let base = std::mem::size_of::<Answer>()
        .saturating_add(sid.len())
        .saturating_add(entries.capacity().saturating_mul(std::mem::size_of::<AnswerEntry>()))
        .saturating_add(missing_parents.capacity().saturating_mul(std::mem::size_of::<String>()));
    let with_entries = entries.iter().fold(base, |acc, (code, res, _)| {
        acc.saturating_add(code.capacity()).saturating_add(reply_match_bytes(res))
    });
    missing_parents.iter().fold(with_entries, |acc, p| acc.saturating_add(p.capacity()))
}

struct CreatedPath<'a> {
    rel_cmp: &'a str,
    rel: &'a str,
    file: &'a str,
    fold: bool,
}

fn parent_matches_created(parent: &str, rel_cmp: &str) -> bool {
    rel_cmp == parent || rel_cmp.strip_prefix(parent).is_some_and(|r| r.starts_with('/'))
}

fn normalize_slashes(s: &str) -> Cow<'_, str> {
    if s.contains('\\') { Cow::Owned(s.replace('\\', "/")) } else { Cow::Borrowed(s) }
}

fn expand_tilde<'a>(norm: &'a str, home: &str) -> Option<Cow<'a, str>> {
    let Some(rest) = norm.strip_prefix("~/").or((norm == "~").then_some("")) else {
        return Some(Cow::Borrowed(norm));
    };
    if home.is_empty() {
        return None;
    }
    let home_norm = normalize_slashes(home);
    let base = home_norm.trim_end_matches('/');
    let expanded = if rest.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{rest}")
    };
    if expanded.is_empty()
        || expanded.starts_with('~')
        || expanded.starts_with("//")
        || browser_policy::is_raw_unc_href(&expanded)
        || (!is_absolute_link(&expanded) && opencode_kit::path::is_absolute(&expanded))
    {
        return None;
    }
    Some(Cow::Owned(expanded))
}

fn code_may_match_created(code: &str, created: &CreatedPath<'_>, directory: &str, home: &str) -> bool {
    let (raw, _) = file_link(code);
    let trimmed = normalize_slashes(&raw);
    let norm = trimmed.trim_end_matches('/');
    if norm.is_empty() {
        return false;
    }
    if norm.starts_with("~/") || norm == "~" || is_absolute_link(norm) {
        let Some(target) = expand_tilde(norm, home) else {
            return false;
        };
        if opencode_kit::path::is_absolute(created.file) {
            return opencode_kit::path::contains(&target, created.file);
        }
        if opencode_kit::path::is_absolute(directory) {
            let abs = opencode_kit::path::absolute(directory, created.rel);
            return opencode_kit::path::contains(&target, &abs);
        }
        return false;
    }
    let stripped = strip_parent_prefix(norm);
    let matches_norm = |n: &str| {
        !n.is_empty()
            && (created.rel_cmp == n
                || created.rel_cmp.strip_prefix(n).is_some_and(|r| r.starts_with('/'))
                || created.rel_cmp.strip_suffix(n).is_some_and(|l| l.ends_with('/')))
    };
    if created.fold && stripped.bytes().any(|b| b.is_ascii_uppercase()) {
        matches_norm(&stripped.to_ascii_lowercase())
    } else {
        matches_norm(stripped)
    }
}

pub(crate) struct Replies {
    sessions: RefCell<FxHashMap<String, Paths>>,
    attempt: Cell<u64>,
    out: Sender<Answer>,
    answers: Receiver<Answer>,
    /// Exact byte count of worker `Answer` payloads currently queued in `answers`, allowing
    /// `estimated_bytes` to remain strictly read-only without draining the channel.
    queued_bytes: Arc<AtomicUsize>,
}

impl Default for Replies {
    fn default() -> Self {
        let (out, answers) = channel();
        Self {
            sessions: Default::default(),
            attempt: Cell::new(0),
            out,
            answers,
            queued_bytes: Arc::new(AtomicUsize::new(0)),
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

    /// Drops negative cache entries for sessions on `server_base` (and optionally matching `dir`).
    /// Returns `true` when `shown` had at least one negative entry removed.
    pub(crate) fn clear_negative(
        &self,
        server_base: Option<&str>,
        dir: Option<&str>,
        shown: Option<&str>,
    ) -> bool {
        let mut shown_changed = false;
        let mut sessions = self.sessions.borrow_mut();
        for (sid, paths) in sessions.iter_mut() {
            if let Some(base) = server_base
                && crate::watch::normalize_server_base(&paths.base) != base
            {
                continue;
            }
            if let Some(target) = dir
                && (paths.directory.is_empty()
                    || !(opencode_kit::path::contains(&paths.directory, target)
                        && opencode_kit::path::contains(target, &paths.directory)))
            {
                continue;
            }
            paths.full_neg_gen = paths.full_neg_gen.wrapping_add(1);
            paths.clear_recent_created();
            if paths.reset_negative(|_, _, _| true, |_| true) && shown == Some(sid.as_str()) {
                shown_changed = true;
            }
        }
        shown_changed
    }

    /// Drops matching negative cache entries when `file` may have been created inside a session's
    /// workspace, leaving unrelated missing-parent caches warm. Returns `true` when `shown` had at
    /// least one negative entry removed.
    pub(crate) fn clear_negative_for_file(
        &self,
        server_base: Option<&str>,
        file: &str,
        shown: Option<&str>,
    ) -> bool {
        let mut shown_changed = false;
        let mut sessions = self.sessions.borrow_mut();
        for (sid, paths) in sessions.iter_mut() {
            if let Some(base) = server_base
                && crate::watch::normalize_server_base(&paths.base) != base
            {
                continue;
            }
            if paths.directory.is_empty() {
                continue;
            }
            let Some(rel) = crate::data::relative_path(file, &paths.directory) else {
                continue;
            };
            if rel == ".git" || rel.starts_with(".git/") {
                continue;
            }
            let fold = opencode_kit::path::windows(&paths.directory);
            let rel_cmp: Cow<'_, str> =
                if fold { Cow::Owned(rel.to_ascii_lowercase()) } else { Cow::Borrowed(&rel) };
            let created = CreatedPath { rel_cmp: &rel_cmp, rel: &rel, file, fold };
            if paths.reset_negative(
                |code, dir, home| code_may_match_created(code, &created, dir, home),
                |parent| parent_matches_created(parent, &rel_cmp),
            ) && shown == Some(sid.as_str())
            {
                shown_changed = true;
            }
            if paths.has_checking() {
                paths.record_created_file(&rel_cmp);
            }
        }
        shown_changed
    }

    /// The answers known for `codes`, starting a check of the rest on a worker. `base`,
    /// `directory` and `home` are what the answers hold for: another of any starts the session
    /// over. `resolver` builds what answers one code, and runs only when there is one to ask.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read(
        &self,
        sid: &str,
        codes: Vec<String>,
        base: &str,
        directory: impl FnOnce() -> String,
        home: &str,
        wake: Option<&Waker>,
        resolver: impl FnOnce(&str) -> Resolver,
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
        paths.dirty = false;
        if paths.entries.len() >= MAX_CODES || paths.bytes >= MAX_KEY_BYTES {
            paths.expire(now);
        }
        let location_missing = paths.missing_location_at.is_some_and(|at| {
            now.duration_since(at) < MISSING_LOCATION_FOR
        });
        if !location_missing {
            paths.missing_location_at = None;
        }
        for code in codes {
            match paths.entries.get_mut(&code) {
                Some(Check::Checking { prev, .. }) => {
                    if let Some(hit) = prev {
                        found.push((code, hit.clone()));
                    }
                }
                Some(Check::Answer { result, miss, at: Some(at) })
                    if now.duration_since(*at) < answer_ttl(result, *miss) =>
                {
                    if let Some(hit) = result {
                        found.push((code, hit.clone()));
                    }
                }
                Some(Check::Answer { result, .. }) if location_missing => {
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
                None if location_missing => {}
                None => {
                    if paths.entries.len() >= MAX_CODES || code.len() > MAX_KEY_BYTES.saturating_sub(paths.bytes) {
                        continue;
                    }
                    paths.bytes += code.len();
                    paths.entries.insert(code.clone(), Check::Checking { attempt, prev: None });
                    ask.push(code);
                }
            }
        }
        if !ask.is_empty() {
            if !paths.missing_parents.is_empty() {
                paths.prune_missing_parents(now);
            }
            let seeded: FxHashSet<String> = paths.missing_parents.keys().cloned().collect();
            let (generation, neg_gen, full_neg_gen, file_neg_gen) =
                (paths.generation, paths.neg_gen, paths.full_neg_gen, paths.file_neg_gen);
            let (out, queued_bytes, wake, resolve, session) = (
                self.out.clone(),
                Arc::clone(&self.queued_bytes),
                wake.cloned(),
                resolver(&paths.directory),
                sid.to_owned(),
            );
            let started = spawn_async("reply-code-links", async move {
                let mut guard = ReplyGuard {
                    out,
                    queued_bytes,
                    wake,
                    sid: session,
                    attempt,
                    generation,
                    neg_gen,
                    full_neg_gen,
                    file_neg_gen,
                    entries: ask.into_iter().map(|code| (code, None, MissKind::Failed)).collect(),
                    missing_parents: Vec::new(),
                    missing_location: false,
                    done: false,
                };
                let mut missing = MissingParents::seeded(seeded);
                for idx in 0..guard.entries.len() {
                    match resolve.resolve(guard.entries[idx].0.as_str(), &mut missing).await {
                        ResolveOutcome::Found(hit) => {
                            guard.entries[idx].1 = Some(hit);
                            guard.entries[idx].2 = MissKind::Missing;
                        }
                        ResolveOutcome::Missing => {
                            guard.entries[idx].1 = None;
                            guard.entries[idx].2 = MissKind::Missing;
                        }
                        ResolveOutcome::Failed => {
                            guard.entries[idx].1 = None;
                            guard.entries[idx].2 = MissKind::Failed;
                        }
                        ResolveOutcome::MissingLocation => {
                            guard.missing_location = true;
                            for rest in &mut guard.entries[idx..] {
                                rest.1 = None;
                                rest.2 = MissKind::Missing;
                            }
                            break;
                        }
                    }
                }
                guard.missing_parents = missing.into_added();
                guard.finish();
            });
            if started.is_err() {
                paths.entries.retain(|key, c| {
                    let failed = matches!(c, Check::Checking { attempt: a, .. } if *a == attempt);
                    if !failed {
                        return true;
                    }
                    if let Check::Checking { prev: Some(hit), .. } = c {
                        *c = Check::Answer { result: Some(hit.clone()), miss: MissKind::Failed, at: Some(now) };
                        return true;
                    }
                    paths.bytes = paths.bytes.saturating_sub(key.len());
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
                total = total.saturating_add(
                    paths
                        .missing_parents
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(String, Instant)>() + 1),
                );
                for key in paths.missing_parents.keys() {
                    total = total.saturating_add(key.capacity());
                }
                total = total.saturating_add(
                    paths.recent_created.capacity().saturating_mul(std::mem::size_of::<(u64, String)>()),
                );
                for (_, key) in &paths.recent_created {
                    total = total.saturating_add(key.capacity());
                }
                for (code, check) in &paths.entries {
                    let match_bytes = match check {
                        Check::Checking { prev, .. } => reply_match_bytes(prev),
                        Check::Answer { result, .. } => reply_match_bytes(result),
                    };
                    total = total.saturating_add(code.capacity()).saturating_add(match_bytes);
                }
            }
        }
        total.saturating_add(self.queued_bytes.load(Ordering::Relaxed))
    }

    pub(crate) fn land(&self, shown: Option<&str>) -> bool {
        let mut changed = false;
        for answer in self.answers.try_iter() {
            self.queued_bytes.fetch_sub(answer.queued_bytes, Ordering::Relaxed);
            let mut sessions = self.sessions.borrow_mut();
            let Some(paths) = sessions.get_mut(&answer.sid) else { continue };
            if paths.generation != answer.generation {
                continue;
            }
            let now = Instant::now();
            let neg_fresh = paths.neg_gen == answer.neg_gen;
            if paths.full_neg_gen == answer.full_neg_gen {
                if neg_fresh && paths.file_neg_gen == answer.file_neg_gen && answer.missing_location {
                    paths.missing_location_at = Some(now);
                }
                for parent in answer.missing_parents {
                    if paths.file_neg_gen != answer.file_neg_gen
                        && paths.created_since(answer.file_neg_gen, &parent)
                    {
                        continue;
                    }
                    if let Some(at) = paths.missing_parents.get_mut(&parent) {
                        *at = now;
                    } else if paths.missing_parents.len() < MAX_MISSING_PARENTS
                        && parent.len() <= MAX_KEY_BYTES.saturating_sub(paths.bytes)
                    {
                        paths.bytes += parent.len();
                        paths.missing_parents.insert(parent, now);
                    }
                }
            }
            let mut links = false;
            for (code, result, miss) in answer.entries {
                if !neg_fresh && result.is_none() {
                    let remove = match paths.entries.get_mut(&code) {
                        Some(state) => match state {
                            Check::Checking { attempt, prev } if *attempt == answer.attempt => {
                                if let Some(hit) = prev.take() {
                                    // Preserve a previously valid link across a negative
                                    // invalidation; `at: None` marks it stale for revalidation.
                                    *state = Check::Answer {
                                        result: Some(hit),
                                        miss: MissKind::Failed,
                                        at: None,
                                    };
                                    links = true;
                                    false
                                } else {
                                    true
                                }
                            }
                            _ => false,
                        },
                        None => false,
                    };
                    if remove && paths.entries.remove(&code).is_some() {
                        paths.bytes = paths.bytes.saturating_sub(code.len());
                        links = true;
                    }
                    continue;
                }
                let Some(state) = paths.entries.get_mut(&code) else { continue };
                let Check::Checking { attempt, prev } = state else { continue };
                if *attempt != answer.attempt {
                    continue;
                }
                // A recheck never clears the old link while the answer is on its way. Only
                // a different answer (existence or resolved target) changes what a row draws.
                links |= result != *prev;
                let miss = if neg_fresh { miss } else { MissKind::Failed };
                *state = Check::Answer { result, miss, at: Some(now) };
            }
            if !paths.recent_created.is_empty() && !paths.has_checking() {
                paths.clear_recent_created();
            }
            if links {
                paths.rev = paths.rev.wrapping_add(1);
                if shown == Some(answer.sid.as_str()) {
                    paths.dirty = false;
                    changed = true;
                }
            }
        }
        if let Some(sid) = shown
            && let Some(paths) = self.sessions.borrow_mut().get_mut(sid)
            && paths.dirty
        {
            paths.dirty = false;
            changed = true;
        }
        changed
    }
}

/// Delivers resolved (or `None`-filled fallback) [`Answer`] entries on drop so a worker unwind
/// never leaves [`Replies`] entries wedged in [`Check::Checking`].
struct ReplyGuard {
    out: Sender<Answer>,
    queued_bytes: Arc<AtomicUsize>,
    wake: Option<Waker>,
    sid: String,
    attempt: u64,
    generation: u64,
    neg_gen: u64,
    full_neg_gen: u64,
    file_neg_gen: u64,
    entries: Vec<AnswerEntry>,
    missing_parents: Vec<String>,
    missing_location: bool,
    done: bool,
}

impl ReplyGuard {
    fn deliver(&mut self) {
        self.done = true;
        let sid = std::mem::take(&mut self.sid);
        let entries = std::mem::take(&mut self.entries);
        let missing_parents = std::mem::take(&mut self.missing_parents);
        let bytes = answer_bytes(&sid, &entries, &missing_parents);
        self.queued_bytes.fetch_add(bytes, Ordering::Release);
        if self
            .out
            .send(Answer {
                sid,
                attempt: self.attempt,
                generation: self.generation,
                neg_gen: self.neg_gen,
                full_neg_gen: self.full_neg_gen,
                file_neg_gen: self.file_neg_gen,
                entries,
                missing_parents,
                missing_location: self.missing_location,
                queued_bytes: bytes,
            })
            .is_ok()
        {
            if let Some(wake) = self.wake.take() {
                wake();
            }
        } else {
            self.queued_bytes.fetch_sub(bytes, Ordering::Relaxed);
        }
    }

    fn finish(mut self) {
        self.deliver();
    }
}

impl Drop for ReplyGuard {
    fn drop(&mut self) {
        if !self.done {
            self.deliver();
        }
    }
}
