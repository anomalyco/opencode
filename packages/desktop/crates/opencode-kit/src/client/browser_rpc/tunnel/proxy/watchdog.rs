//! The deadline watchdog: shuts down and aborts clients whose pre-auth head or post-EOF drain expired.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use rune_core::time::Instant;

use super::{SharedProxy, abort_and_shutdown, lock};

pub(super) fn watchdog_loop(shared: Arc<Mutex<SharedProxy>>, cv: Arc<Condvar>) {
    let mut g = lock(&shared);
    while g.state.admits() {
        let now = Instant::now();
        let (mut kill_streams, mut kill_aborts, mut next_deadline) = (Vec::new(), Vec::new(), None);
        let SharedProxy { unauth_clients, auth_clients, .. } = &mut *g;
        for c in unauth_clients.values_mut().chain(auth_clients.values_mut()) {
            let Some(deadline) = c.deadline.filter(|_| !c.expired) else { continue };
            if deadline <= now {
                c.expired = true;
                if let Ok(s) = c.stream.try_clone() { kill_streams.push(s); }
                kill_aborts.extend(c.aborts.iter().cloned());
            } else {
                next_deadline = Some(next_deadline.map_or(deadline, |cur: Instant| cur.min(deadline)));
            }
        }
        if !kill_streams.is_empty() || !kill_aborts.is_empty() {
            drop(g);
            abort_and_shutdown(kill_aborts, kill_streams);
            g = lock(&shared);
            continue;
        }
        g = match next_deadline {
            Some(at) => cv.wait_timeout(g, at.saturating_duration_since(Instant::now()).max(Duration::from_millis(5))).unwrap_or_else(PoisonError::into_inner).0,
            None => cv.wait(g).unwrap_or_else(PoisonError::into_inner),
        };
    }
}
