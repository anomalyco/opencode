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

impl Live {
    /// Approximate heap bytes owned by this window's live subagent step logs, start/end
    /// timestamps, run states, call timestamps, and steady-state poll cache.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = hash_table_bytes::<String, Log>(self.steps.capacity())
            .saturating_add(hash_table_bytes::<String, i64>(self.began.capacity()))
            .saturating_add(hash_table_bytes::<String, LiveRun>(self.runs.capacity()))
            .saturating_add(hash_table_bytes::<String, VecDeque<(i64, bool)>>(
                self.ends.capacity(),
            ))
            .saturating_add(hash_table_bytes::<String, i64>(self.called.capacity()));
        for (sid, log) in &self.steps {
            total = total.saturating_add(sid.capacity()).saturating_add(
                log.list
                    .capacity()
                    .saturating_mul(size_of::<(i64, String)>()),
            );
            for (_, text) in &log.list {
                total = total.saturating_add(text.capacity());
            }
        }
        for sid in self.began.keys() {
            total = total.saturating_add(sid.capacity());
        }
        for (sid, run) in &self.runs {
            total = total.saturating_add(sid.capacity());
            if let LiveRun::Ended {
                outcome: RunOutcome::Failed { error: Some(err) },
                ..
            } = run
            {
                total = total.saturating_add(err.capacity());
            }
        }
        for (sid, times) in &self.ends {
            total = total
                .saturating_add(sid.capacity())
                .saturating_add(times.capacity().saturating_mul(size_of::<(i64, bool)>()));
        }
        for call_id in self.called.keys() {
            total = total.saturating_add(call_id.capacity());
        }
        if let Ok(cache) = self.poll_cache.try_borrow()
            && let Some(state) = cache.as_ref()
        {
            match state {
                PollFastState::Armed {
                    active_sid,
                    witness,
                    ..
                } => {
                    total = total
                        .saturating_add(active_sid.capacity())
                        .saturating_add(witness.capacity());
                }
                PollFastState::Quiet { active_sid, .. } => {
                    total = total.saturating_add(active_sid.capacity());
                }
            }
        }
        total
    }
}
