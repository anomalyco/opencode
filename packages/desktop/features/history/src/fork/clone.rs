use rune::Tx;

use super::machine::{Boundary, Event, Surface};
use super::{ForkHost, is_root_session, step_fork};

/// Forks `session` whole from a session menu and opens the new session, leaving the original
/// untouched. Unlike timeline forks, cloning a session does not require its route to be open and
/// is not cancelled when the route changes.
pub fn clone_session(host: &mut dyn ForkHost, session: &str, tx: &mut Tx) -> bool {
    if !is_root_session(host, session) {
        return false;
    }
    let event = Event::Requested {
        surface: Surface::Clone,
        session: session.to_owned(),
        boundary: Boundary::Full,
        now: host.clock(),
    };
    step_fork(host, event, tx)
}
