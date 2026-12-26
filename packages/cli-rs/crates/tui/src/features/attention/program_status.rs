//! OSC 7501 publishes a root summary and records for pending sessions. Clear the root before releasing the terminal.

use std::collections::HashSet;

use opencode_api::generated::SessionInfoOutcome;
use opencode_tui_ui::program_status::{self, Pending, PendingState};
use opentui::native::ProgramKind;

use crate::prelude::*;
use crate::tabs::Attention;

pub use opencode_tui_ui::program_status::Sent;

/// Send changed status records.
pub fn sync(tui: &Tui) {
    let pending = pending(tui);
    program_status::sync(&mut tui.attention.program.borrow_mut(), &pending, |record| {
        tui.app.set_program_status(record.status())
    });
}

pub fn clear(tui: &Tui) {
    program_status::clear(&mut tui.attention.program.borrow_mut(), |record| {
        tui.app.set_program_status(record.status())
    });
}

/// Only the viewed root and still-open tabs visited in this terminal contribute to OSC 7501.
fn pending(tui: &Tui) -> Vec<Pending> {
    let viewed = match &*tui.route() {
        Route::Session { id } if id.0 != "dummy" => tui.tabs.current(tui),
        _ => None,
    };
    local_sessions(tui.tabs.open_ids(tui), viewed, &mut tui.tabs.program_sessions.borrow_mut())
        .into_iter()
        .filter_map(|id| {
            let status = tui.tabs.status(tui, &id);
            let state = match status.attention {
                Some(Attention::Permission) => PendingState::Blocked {
                    kind: ProgramKind::Permission,
                    message: "Permission needs input".to_owned(),
                },
                Some(Attention::Question) => {
                    PendingState::Blocked { kind: ProgramKind::Question, message: "Input needs response".to_owned() }
                }
                None if status.busy => PendingState::Working,
                None if status.unread.is_some() => unread_result(tui, &id)?,
                None => return None,
            };
            Some(Pending { title: title(tui, &id), id, state })
        })
        .collect()
}

fn local_sessions(mut open: Vec<String>, viewed: Option<String>, visits: &mut HashSet<String>) -> Vec<String> {
    let previous = std::mem::take(visits);
    open.retain(|id| previous.contains(id) || Some(id) == viewed.as_ref());
    open.extend(viewed);
    open.retain(|id| visits.insert(id.clone()));
    open
}

/// Prefer the stored session title; fall back to its timestamp.
fn title(tui: &Tui, id: &str) -> Option<String> {
    tui.data.read(|state| {
        let info = state.session(&SessionID(id.to_owned()))?;
        Some(info.title.clone().unwrap_or_else(|| crate::dialogs::session_list::title(info)))
    })
}

/// A running job can wake its owner again. An interrupted session is idle, not a completed result.
fn unread_result(tui: &Tui, id: &str) -> Option<PendingState> {
    if !tui.settings.experiment("terminal-results")
        || (!tui.tabs.blurred() && tui.tabs.current(tui).as_deref() == Some(id))
    {
        return None;
    }
    tui.data.read(|state| {
        let id = SessionID(id.to_owned());
        let outcome = state.session(&id)?.outcome.as_ref()?;
        if !state.jobs(&id).is_empty() {
            return None;
        }
        match outcome {
            SessionInfoOutcome::Succeeded => Some(PendingState::Done),
            SessionInfoOutcome::Failed => Some(PendingState::Error),
            SessionInfoOutcome::Interrupted | SessionInfoOutcome::Unknown(_) => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visits_are_local_and_expire_when_tabs_close() {
        let mut visits = HashSet::new();
        let mut sessions = |tabs: &[&str], viewed: Option<&str>| {
            local_sessions(tabs.iter().map(|id| id.to_string()).collect(), viewed.map(str::to_owned), &mut visits)
        };
        let open = &["a", "b", "other"];
        assert!(sessions(open, None).is_empty());
        assert_eq!(sessions(open, Some("a")), ["a"]);
        assert_eq!(sessions(open, Some("b")), ["a", "b"]);
        assert_eq!(sessions(&["b"], None), ["b"]);
        assert_eq!(sessions(open, None), ["b"]);
        assert_eq!(sessions(&[], Some("a")), ["a"]);
        assert!(sessions(&[], None).is_empty());
    }
}
