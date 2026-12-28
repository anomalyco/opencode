//! Export-time Rust-heap byte accounting for [`Shells`].

use opencode_kit::model::JobTracker;

use super::{CachedStamp, Due, FollowableEntry, Shell, Shells};
use crate::activity::Panel;

fn shell_bytes(sh: &Shell) -> usize {
    sh.id
        .capacity()
        .saturating_add(sh.session.capacity())
        .saturating_add(sh.call.capacity())
        .saturating_add(sh.command.capacity())
        .saturating_add(sh.directory.capacity())
}

fn vec_strings_bytes(v: &Vec<String>) -> usize {
    v.capacity()
        .saturating_mul(size_of::<String>())
        .saturating_add(v.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
}

fn stamp_bytes<V>(stamp: Option<&CachedStamp<V>>) -> usize {
    stamp.map_or(0, |s| {
        s.scope.capacity().saturating_add(s.session.as_ref().map_or(0, String::capacity))
    })
}

impl Shells {
    /// Approximate Rust-heap bytes owned by background shells, followers, job trackers, timers,
    /// and shell scan caches.
    pub fn heap_bytes(&self) -> usize {
        let mut total = self
            .follow
            .heap_bytes()
            .saturating_add(self.running.capacity().saturating_mul(size_of::<Shell>()))
            .saturating_add(self.running.iter().fold(0usize, |a, sh| a.saturating_add(shell_bytes(sh))))
            .saturating_add(vec_strings_bytes(&self.running_scopes))
            .saturating_add(self.listed.capacity().saturating_mul(size_of::<(String, String)>() + 1))
            .saturating_add(self.listed.iter().fold(0usize, |a, (s, d)| a.saturating_add(s.capacity()).saturating_add(d.capacity())))
            .saturating_add(self.activity.panel_scope.capacity())
            .saturating_add(self.activity.stopping.len().saturating_mul(size_of::<(String, u64)>()))
            .saturating_add(self.activity.stopping.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())))
            .saturating_add(self.activity.stopping_entries.len().saturating_mul(size_of::<(u64, (String, String))>()))
            .saturating_add(self.activity.stopping_entries.values().fold(0usize, |a, (s, k)| a.saturating_add(s.capacity()).saturating_add(k.capacity())))
            .saturating_add(self.activity.armed.as_ref().map_or(0, |(k, _)| k.capacity()))
            .saturating_add(vec_strings_bytes(&self.work.subagents))
            .saturating_add(vec_strings_bytes(&self.work.jobs))
            .saturating_add(vec_strings_bytes(&self.work.shells))
            .saturating_add(self.timers.capacity().saturating_mul(size_of::<(i64, Due)>()));

        for (_, due) in &self.timers {
            match due {
                Due::TailWait { scope, .. } => {
                    total = total.saturating_add(scope.capacity());
                }
                Due::FollowWait { scope, id, .. } => {
                    total = total.saturating_add(scope.capacity()).saturating_add(id.capacity());
                }
                Due::Machine { .. } => {}
            }
        }

        match &self.activity.panel {
            Panel::Shell { shell, tail, .. } => {
                total = total
                    .saturating_add(shell_bytes(shell))
                    .saturating_add(tail.text().output.capacity());
            }
            Panel::Script { script, code, .. } => {
                total = total
                    .saturating_add(script.id.capacity())
                    .saturating_add(script.session.capacity())
                    .saturating_add(script.label.capacity())
                    .saturating_add(code.capacity());
            }
            Panel::Closed | Panel::List => {}
        }

        for (scope, tracker) in &self.jobs {
            total = total
                .saturating_add(size_of::<(String, JobTracker)>())
                .saturating_add(scope.capacity())
                .saturating_add(tracker.heap_bytes());
        }

        if let Ok(cap) = self.capsule_track.try_borrow() {
            total = total.saturating_add(cap.heap_bytes());
        }

        if let Ok(followable) = self.followable.try_borrow() {
            total = total.saturating_add(followable.entries.capacity().saturating_mul(size_of::<FollowableEntry>()));
            for e in &followable.entries {
                total = total
                    .saturating_add(e.scope.capacity())
                    .saturating_add(e.session.capacity())
                    .saturating_add(e.first_id.as_ref().map_or(0, String::capacity))
                    .saturating_add(e.calls.capacity().saturating_mul(size_of::<(usize, usize)>()));
            }
        }

        if let Ok(ws) = self.work_stamp.try_borrow() {
            total = total.saturating_add(stamp_bytes(ws.as_ref()));
        }
        if let Ok(fs) = self.follow_stamp.try_borrow() {
            total = total.saturating_add(stamp_bytes(fs.as_ref()));
        }
        if let Ok(synced) = self.follow_synced.try_borrow()
            && let Some(s) = synced.as_ref()
        {
            total = total
                .saturating_add(s.scope.capacity())
                .saturating_add(s.shown.capacity().saturating_mul(size_of::<(String, String, bool)>()));
            for (id, dir, _) in &s.shown {
                total = total.saturating_add(id.capacity()).saturating_add(dir.capacity());
            }
        }

        total
    }
}