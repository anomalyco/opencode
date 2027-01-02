//! Approximate heap byte accounting for [`Working`] (`"app.timeline.fx"`).

use super::Working;
use super::handoff::Handoff;
use super::steady::Steady;

impl Working {
    /// Approximate heap bytes owned by `Working` (`since`, `session_transitions`, `shown`,
    /// `last_activity`, `handoff`, and `steady`).
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .since
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<f64>() + 1)
            .saturating_add(
                self.session_transitions
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<u64>() + 1),
            );
        for k in self.since.keys() {
            total = total.saturating_add(k.capacity());
        }
        for k in self.session_transitions.keys() {
            total = total.saturating_add(k.capacity());
        }
        if let Some((s, _)) = &self.shown {
            total = total.saturating_add(s.capacity());
        }
        if let Some((s, _)) = &self.last_activity {
            total = total.saturating_add(s.capacity());
        }
        match &self.handoff {
            Handoff::Idle => {}
            Handoff::Active { session, run_key } | Handoff::Settled { session, run_key } => {
                total = total.saturating_add(session.capacity()).saturating_add(run_key.capacity());
            }
            Handoff::Settling { owner, .. } => {
                total = total
                    .saturating_add(owner.session.capacity())
                    .saturating_add(owner.run_key.capacity())
                    .saturating_add(owner.reply_id.capacity())
                    .saturating_add(owner.row_key.capacity());
            }
        }
        if let Ok(steady) = self.steady.try_borrow() {
            match &*steady {
                Steady::Idle => {}
                Steady::Showing { session, heading, .. }
                | Steady::Settling { session, heading, .. } => {
                    total = total
                        .saturating_add(session.capacity())
                        .saturating_add(heading.as_ref().map_or(0, String::capacity));
                }
            }
        }
        total.saturating_add(self.shell_wait.bytes()).saturating_add(self.landings.bytes()).saturating_add(self.fades.activity_bytes())
    }
}
