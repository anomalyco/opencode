//! Non-generic body of [`super::Replies::read`], outlined so callers with distinct `directory`
//! and `resolver` closures share one compiled worker-dispatch path.

use std::collections::HashSet;
use std::sync::Arc;

use opencode_kit::async_task::spawn_async;
use rune::Waker;
use rune::time::Instant;

use super::super::resolve::{MissingParents, ResolveOutcome};
use super::super::{MISSING_LOCATION_FOR, ReplyMatch};
use super::{
    Check, MAX_CODES, MAX_KEY_BYTES, MAX_SESSIONS, MissKind, Paths, Replies, ReplyGuard, Resolver,
    answer_ttl,
};

pub(super) type DirectoryFn<'a> = dyn FnMut() -> String + 'a;
pub(super) type ResolverFn<'a> = dyn FnMut(&str) -> Option<Resolver> + 'a;

pub(super) struct ReadTarget<'a> {
    pub(super) sid: &'a str,
    pub(super) base: &'a str,
    pub(super) home: &'a str,
    pub(super) wake: Option<&'a Waker>,
}

impl Replies {
    #[inline(never)]
    pub(super) fn read_dyn(
        &self,
        target: ReadTarget<'_>,
        codes: Vec<String>,
        directory: &mut DirectoryFn<'_>,
        resolver: &mut ResolverFn<'_>,
    ) -> Option<Vec<(String, ReplyMatch)>> {
        let ReadTarget { sid, base, home, wake } = target;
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
            let seeded: HashSet<String> = paths.missing_parents.keys().cloned().collect();
            let (generation, neg_gen, full_neg_gen, file_neg_gen) =
                (paths.generation, paths.neg_gen, paths.full_neg_gen, paths.file_neg_gen);
            let (out, queued_bytes, wake, resolve, session) = (
                self.out.clone(),
                Arc::clone(&self.queued_bytes),
                wake.cloned(),
                resolver(&paths.directory),
                sid.to_owned(),
            );
            let started_ok = if let Some(resolve) = resolve {
                spawn_async("reply-code-links", async move {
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
                })
                .is_ok()
            } else {
                false
            };
            if !started_ok {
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
}
