//! Export-time heap byte estimator for [`Live`] subagent row tracking.

use std::collections::VecDeque;

use super::{Live, LiveRun, Log, PollFastState, RunOutcome};

#[inline]
fn hash_table_bytes<K, V>(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    let raw = cap
        .saturating_mul(8)
        .saturating_add(6)
        .saturating_div(7)
        .max(4);
    raw.checked_next_power_of_two()
        .unwrap_or(raw)
        .saturating_mul(size_of::<(K, V)>().saturating_add(1))
        .saturating_add(16)
}

#[inline]
fn pair_bytes(key: &(String, String)) -> usize {
    key.0.capacity().saturating_add(key.1.capacity())
}

impl Live {
    /// Approximate heap bytes owned by this window's live subagent step logs, start/end
    /// timestamps, run states, call timestamps, and steady-state poll cache.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = hash_table_bytes::<(String, String), Log>(self.steps.capacity())
            .saturating_add(hash_table_bytes::<(String, String), i64>(self.began.capacity()))
            .saturating_add(hash_table_bytes::<(String, String), LiveRun>(self.runs.capacity()))
            .saturating_add(hash_table_bytes::<(String, String), VecDeque<(i64, bool)>>(
                self.ends.capacity(),
            ))
            .saturating_add(hash_table_bytes::<(String, String), i64>(self.called.capacity()));
        for (key, log) in &self.steps {
            total = total.saturating_add(pair_bytes(key)).saturating_add(
                log.list
                    .capacity()
                    .saturating_mul(size_of::<(i64, String)>()),
            );
            for (_, text) in &log.list {
                total = total.saturating_add(text.capacity());
            }
        }
        for key in self.began.keys() {
            total = total.saturating_add(pair_bytes(key));
        }
        for (key, run) in &self.runs {
            total = total.saturating_add(pair_bytes(key));
            if let LiveRun::Ended {
                outcome: RunOutcome::Failed { error: Some(err) },
                ..
            } = run
            {
                total = total.saturating_add(err.capacity());
            }
        }
        for (key, times) in &self.ends {
            total = total
                .saturating_add(pair_bytes(key))
                .saturating_add(times.capacity().saturating_mul(size_of::<(i64, bool)>()));
        }
        for key in self.called.keys() {
            total = total.saturating_add(pair_bytes(key));
        }
        if let Ok(scope) = self.active_scope.try_borrow() {
            total = total.saturating_add(scope.capacity());
        }
        if let Ok(cache) = self.poll_cache.try_borrow()
            && let Some(state) = cache.as_ref()
        {
            match state {
                PollFastState::Armed {
                    scope,
                    active_sid,
                    witness,
                    ..
                } => {
                    total = total
                        .saturating_add(scope.capacity())
                        .saturating_add(active_sid.capacity())
                        .saturating_add(witness.capacity());
                }
                PollFastState::Quiet { scope, active_sid, .. } => {
                    total = total
                        .saturating_add(scope.capacity())
                        .saturating_add(active_sid.capacity());
                }
            }
        }
        total
    }
}
