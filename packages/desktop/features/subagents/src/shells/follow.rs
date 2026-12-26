//! The timeline's shell consoles following their shells, as Desktop's shell tool does
//! (`tool-renderer.tsx` `Output`, `shell-output.ts`): while a shell call's console shows and its
//! result doesn't carry the shell's final output (`tools::shell_follow`), its output is read from
//! the server, each second while the shell runs and once more when it stops (`tail`).
//! What was read stays for the last 32 shells, so a console shown again carries on from its
//! cursor, and a shell the server no longer knows is never asked for again. Each showing is a
//! generation of its own, so a read the previous one started lands nowhere.

use std::collections::HashMap;

use super::tail::{self, Page, Tail, TailEffect, TailEvent, Text};

/// Shells whose read output stays once their console is gone (`remember(outputs, …, 32)`).
const KEPT: usize = 32;
const INDEX_THRESHOLD: usize = 16;

/// One shell's follower.
#[derive(Clone, Debug, PartialEq)]
enum Entry {
    /// Its console shows: the follower runs, in its generation.
    Shown { generation: u64, directory: String, tail: Tail, rev: u64 },
    /// Its console is gone; what was read, and whether it was read to the end once the shell stopped.
    Kept { text: Text, complete: bool, rev: u64 },
    /// The server no longer knows the shell; retains any previously read output within the `KEPT`
    /// LRU budget and clears `text.output` to `0 B` once evicted while keeping the tombstone.
    Missing { text: Text, rev: u64 },
}

/// A read or wait the caller runs for shell `id`'s follower in `generation`.
#[derive(Clone, Debug, PartialEq)]
pub struct Effect {
    pub scope: String,
    pub id: String,
    pub generation: u64,
    pub directory: String,
    pub effect: TailEffect,
}

#[derive(Default)]
pub struct Followers {
    /// Least recently shown first, keyed by `(scope, id)`.
    entries: Vec<((String, String), Entry)>,
    active_scope: String,
    issued: u64,
    /// Moves whenever any output read changes.
    version: u64,
    /// Monotonic per-entry revision counter so evicted and re-inserted shells never collide.
    next_entry_rev: u64,
}

impl Followers {
    /// Changes whenever any shell's output read does.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The server scope last synchronized with [`Self::sync`], used by [`Self::output`].
    pub fn active_scope(&self) -> &str {
        &self.active_scope
    }

    /// Whether any follower entry (shown, kept, or missing tombstone) is retained.
    pub(super) fn has_entries(&self) -> bool {
        !self.entries.is_empty()
    }

    /// The output read from shell `id` on the active server scope, if any.
    pub fn output(&self, id: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|((s, k), _)| s.as_str() == self.active_scope.as_str() && k == id)
            .map(|(_, e)| match e {
                Entry::Shown { tail, .. } => tail.text().output.as_str(),
                Entry::Kept { text, .. } | Entry::Missing { text, .. } => text.output.as_str(),
            })
    }

    /// Monotonic revision of shell `id`'s output on the active server scope for O(1) stamping.
    pub fn output_rev(&self, id: &str) -> Option<u64> {
        self.entries
            .iter()
            .find(|((s, k), _)| s.as_str() == self.active_scope.as_str() && k == id)
            .map(|(_, e)| match e {
                Entry::Shown { rev, .. } | Entry::Kept { rev, .. } | Entry::Missing { rev, .. } => *rev,
            })
    }

    /// Approximate Rust-heap bytes owned by tracked shell followers and kept output tails.
    pub fn heap_bytes(&self) -> usize {
        let mut total = self
            .entries
            .capacity()
            .saturating_mul(size_of::<((String, String), Entry)>())
            .saturating_add(self.active_scope.capacity());
        for ((scope, id), entry) in &self.entries {
            total = total.saturating_add(scope.capacity()).saturating_add(id.capacity());
            match entry {
                Entry::Shown { directory, tail, .. } => {
                    total = total
                        .saturating_add(directory.capacity())
                        .saturating_add(tail.text().output.capacity());
                }
                Entry::Kept { text, .. } | Entry::Missing { text, .. } => {
                    total = total.saturating_add(text.output.capacity());
                }
            }
        }
        total
    }

    /// Whether any shell's output is followed: with none and none to show, `sync` does nothing.
    pub fn shows_any(&self) -> bool {
        self.entries.iter().any(|(_, e)| matches!(e, Entry::Shown { .. }))
    }

    /// The consoles showing now on `scope`, each `(shell, directory, running)`: new ones start
    /// following, gone or other-server ones stop, and a shell that started or stopped running
    /// tells its follower.
    pub fn sync(&mut self, scope: &str, shown: &[(String, String, bool)]) -> Vec<Effect> {
        if self.active_scope != scope {
            self.active_scope.clear();
            self.active_scope.push_str(scope);
            if !self.entries.is_empty() {
                self.version += 1;
            }
        }
        let mut out = Vec::new();
        let shown_last: Option<HashMap<&str, usize>> = (shown.len() > INDEX_THRESHOLD)
            .then(|| shown.iter().enumerate().map(|(i, (s, ..))| (s.as_str(), i)).collect());
        for ((entry_scope, id), entry) in &mut self.entries {
            if let Entry::Shown { tail, rev, .. } = entry
                && (entry_scope.as_str() != scope
                    || match &shown_last {
                        Some(map) => !map.contains_key(id.as_str()),
                        None => !shown.iter().any(|(s, ..)| s.as_str() == id.as_str()),
                    })
            {
                let rev = *rev;
                let complete = matches!(tail, Tail::Complete { .. });
                let missing = matches!(tail, Tail::Missing { .. });
                let mut text = match tail {
                    Tail::Reading { text, .. }
                    | Tail::Waiting { text, .. }
                    | Tail::Complete { text }
                    | Tail::Failed { text }
                    | Tail::Missing { text } => std::mem::take(text),
                };
                text.output.shrink_to_fit();
                *entry = if missing { Entry::Missing { text, rev } } else { Entry::Kept { text, complete, rev } };
            }
        }
        if let Some(last) = shown_last {
            let mut taken: HashMap<String, Entry> = HashMap::new();
            self.entries.retain_mut(|((s, k), e)| {
                if s.as_str() == scope && last.contains_key(k.as_str()) {
                    let prev = std::mem::replace(e, Entry::Missing { text: Text::default(), rev: 0 });
                    taken.insert(std::mem::take(k), prev);
                    return false;
                }
                true
            });
            for (i, (id, directory, running)) in shown.iter().enumerate() {
                let entry = self.advance_shown(scope, id, directory, *running, taken.remove(id.as_str()), &mut out);
                if last.get(id.as_str()).is_some_and(|&at| at > i) {
                    taken.insert(id.clone(), entry);
                } else {
                    self.entries.push(((scope.to_owned(), id.clone()), entry));
                }
            }
        } else if !shown.is_empty() {
            let mut slots: [Option<Entry>; INDEX_THRESHOLD] = [const { None }; INDEX_THRESHOLD];
            self.entries.retain_mut(|((s, k), e)| {
                if s.as_str() == scope
                    && let Some(slot) = shown.iter().position(|(id, ..)| id.as_str() == k.as_str())
                {
                    slots[slot] = Some(std::mem::replace(e, Entry::Missing { text: Text::default(), rev: 0 }));
                    return false;
                }
                true
            });
            for (i, (id, directory, running)) in shown.iter().enumerate() {
                let slot = shown.iter().position(|(s, ..)| s == id).unwrap_or(i);
                let entry = self.advance_shown(scope, id, directory, *running, slots[slot].take(), &mut out);
                if shown[i + 1..].iter().any(|(s, ..)| s == id) {
                    slots[slot] = Some(entry);
                } else {
                    self.entries.push(((scope.to_owned(), id.clone()), entry));
                }
            }
        }
        // Keep at most 32 off-screen tails (`Entry::Kept` + nonempty `Entry::Missing`), oldest
        // first: drop excess `Kept` entries and clear excess `Missing` output buffers to 0 B while
        // keeping the missing tombstone so 404 shells are never re-fetched.
        let mut over = self
            .entries
            .iter()
            .filter(|(_, e)| {
                matches!(e, Entry::Kept { .. })
                    || matches!(e, Entry::Missing { text, .. } if !text.output.is_empty())
            })
            .count()
            .saturating_sub(KEPT);
        if over > 0 {
            let next_rev = &mut self.next_entry_rev;
            self.entries.retain_mut(|(_, e)| {
                if over == 0 {
                    return true;
                }
                match e {
                    Entry::Kept { .. } => {
                        over -= 1;
                        false
                    }
                    Entry::Missing { text, rev } if !text.output.is_empty() => {
                        over -= 1;
                        text.output = String::new();
                        *next_rev = next_rev.wrapping_add(1);
                        *rev = *next_rev;
                        true
                    }
                    Entry::Shown { .. } | Entry::Missing { .. } => true,
                }
            });
            self.version += 1;
            if self.entries.capacity() > self.entries.len().saturating_mul(2).saturating_add(16) {
                self.entries.shrink_to(self.entries.len().saturating_add(8));
            }
        }
        out
    }

    fn advance_shown(
        &mut self,
        scope: &str,
        id: &str,
        directory: &str,
        running: bool,
        entry: Option<Entry>,
        out: &mut Vec<Effect>,
    ) -> Entry {
        let (entry, effects) = match entry {
            Some(Entry::Shown { generation, directory, tail, rev }) => {
                let (tail, effects) = tail::step(tail, TailEvent::Running(running));
                (Entry::Shown { generation, directory, tail, rev }, effects.into_iter().map(|e| (generation, e)).collect())
            }
            Some(Entry::Missing { text, rev }) => (Entry::Missing { text, rev }, Vec::new()),
            kept => {
                self.issued += 1;
                self.version += 1;
                let (tail, effects, rev) = match kept {
                    Some(Entry::Kept { text, complete, rev }) => {
                        let (tail, effects) = tail::resume(text, complete, running);
                        (tail, effects, rev)
                    }
                    _ => {
                        let (tail, effects) = tail::start(running);
                        self.next_entry_rev = self.next_entry_rev.wrapping_add(1);
                        (tail, effects, self.next_entry_rev)
                    }
                };
                (
                    Entry::Shown { generation: self.issued, directory: directory.to_owned(), tail, rev },
                    effects.into_iter().map(|e| (self.issued, e)).collect(),
                )
            }
        };
        out.extend(effects.into_iter().map(|(generation, effect)| Effect {
            scope: scope.to_owned(),
            id: id.to_owned(),
            generation,
            directory: directory.to_owned(),
            effect,
        }));
        entry
    }

    /// A read of shell `id` in `generation` landed: a page, `Err(true)` for a shell the server
    /// doesn't know, `Err(false)` for a failure.
    pub fn landed(&mut self, scope: &str, id: &str, generation: u64, attempt: u64, page: Result<Page, bool>) -> Vec<Effect> {
        let event = match page {
            Ok(page) => TailEvent::Read { attempt, page },
            Err(true) => TailEvent::ReadMissing { attempt },
            Err(false) => TailEvent::ReadFailed { attempt },
        };
        self.tell(scope, id, generation, event)
    }

    /// A wait of shell `id`'s follower on `scope` in `generation` ended.
    pub fn elapsed(&mut self, scope: &str, id: &str, generation: u64, attempt: u64) -> Vec<Effect> {
        self.tell(scope, id, generation, TailEvent::WaitElapsed { attempt })
    }

    fn tell(&mut self, scope: &str, id: &str, generation: u64, event: TailEvent) -> Vec<Effect> {
        let Some((_, Entry::Shown { generation: g, directory, tail, rev })) =
            self.entries.iter_mut().find(|((s, k), _)| s.as_str() == scope && k == id)
        else {
            return Vec::new();
        };
        if *g != generation {
            return Vec::new();
        }
        let before = tail.text().cursor;
        let appended = matches!(
            (&*tail, &event),
            (Tail::Reading { attempt, .. }, TailEvent::Read { attempt: a, page })
                if a == attempt && !page.output.is_empty()
        );
        let (next, effects) = tail::step(std::mem::replace(tail, Tail::Complete { text: Text::default() }), event);
        if next.text().cursor != before || appended {
            self.version += 1;
            self.next_entry_rev = self.next_entry_rev.wrapping_add(1);
            *rev = self.next_entry_rev;
        }
        *tail = next;
        effects
            .into_iter()
            .map(|effect| Effect { scope: scope.to_owned(), id: id.to_owned(), generation, directory: directory.clone(), effect })
            .collect()
    }
}
