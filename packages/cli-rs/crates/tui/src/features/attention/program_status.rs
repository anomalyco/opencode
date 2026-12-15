//! OSC 7501 publishes a root summary and records for pending sessions. Clear the root before releasing the terminal.

use std::collections::HashSet;
use std::sync::LazyLock;

use indexmap::IndexMap;
use opencode_api::generated::SessionInfoOutcome;
use opentui::native::{ProgramKind, ProgramState, ProgramStatus};
use regex::Regex;

use crate::prelude::*;
use crate::tabs::Attention;

const APP: &str = "opencode";
const ROOT: &str = "";

#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub id: String,
    pub title: Option<String>,
    pub state: PendingState,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PendingState {
    Working,
    Done,
    Error,
    Blocked { kind: ProgramKind, message: String },
}

/// One record as it is sent, owning its text. `Clear` records carry only the ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub state: ProgramState,
    pub id: String,
    pub app: Option<&'static str>,
    pub title: Option<String>,
    pub message: Option<String>,
}

impl Record {
    fn clear(id: &str) -> Self {
        Self { state: ProgramState::Clear, id: id.to_owned(), app: None, title: None, message: None }
    }

    fn status(&self) -> ProgramStatus<'_> {
        ProgramStatus {
            state: self.state,
            id: &self.id,
            app: self.app.unwrap_or_default(),
            title: self.title.as_deref().unwrap_or_default(),
            message: self.message.as_deref().unwrap_or_default(),
            progress: None,
        }
    }
}

/// Terminal records by ID, in insertion order.
pub type Sent = IndexMap<String, Record>;

/// Send changed status records.
pub fn sync(tui: &Tui) {
    let reports = reports(&pending(tui));
    let mut sent = tui.attention.program.borrow_mut();
    update(&mut sent, &reports, |record| tui.app.set_program_status(record.status()));
}

pub fn clear(tui: &Tui) {
    let mut sent = tui.attention.program.borrow_mut();
    send(&mut sent, ROOT, Record::clear(ROOT), |record| tui.app.set_program_status(record.status()));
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

/// `createProgramStatus`'s effect: clears the records of sessions no longer pending, then sends each report that
/// differs from the one sent. `send` says whether the terminal took the record.
fn update(sent: &mut Sent, reports: &IndexMap<String, Record>, mut deliver: impl FnMut(&Record) -> bool) {
    let gone: Vec<String> =
        sent.keys().filter(|key| key.as_str() != ROOT && !reports.contains_key(*key)).cloned().collect();
    for key in gone {
        send(sent, &key, Record::clear(&key), &mut deliver);
    }
    for (key, record) in reports {
        if sent.get(key) != Some(record) {
            send(sent, key, record.clone(), &mut deliver);
        }
    }
}

fn send(sent: &mut Sent, key: &str, record: Record, deliver: impl FnOnce(&Record) -> bool) {
    if !deliver(&record) {
        return;
    }
    if record.state == ProgramState::Clear {
        sent.shift_remove(key);
        return;
    }
    sent.insert(key.to_owned(), record);
}

pub fn reports(sessions: &[Pending]) -> IndexMap<String, Record> {
    std::iter::once((ROOT.to_owned(), root(sessions)))
        .chain(sessions.iter().map(|session| {
            let id = record_id(&session.id);
            let record = record(session, &id);
            (id, record)
        }))
        .collect()
}

fn root(sessions: &[Pending]) -> Record {
    let blocked: Vec<&Pending> =
        sessions.iter().filter(|session| matches!(session.state, PendingState::Blocked { .. })).collect();
    let summary = |state, message: String| Record {
        state,
        id: ROOT.to_owned(),
        app: Some(APP),
        title: None,
        message: Some(message),
    };
    match blocked.as_slice() {
        [one] => return record(one, ROOT),
        [first, ..] => {
            let kind = |session: &Pending| match session.state {
                PendingState::Blocked { kind, .. } => Some(kind),
                _ => None,
            };
            let same = blocked.iter().all(|session| kind(session) == kind(first));
            return summary(
                ProgramState::Blocked(kind(first).filter(|_| same)),
                format!("{} sessions need input", blocked.len()),
            );
        }
        [] => {}
    }
    for (state, label) in
        [(PendingState::Working, "working"), (PendingState::Error, "failed"), (PendingState::Done, "done")]
    {
        let mut matching = sessions.iter().filter(|s| s.state == state);
        let Some(first) = matching.next() else { continue };
        let count = 1 + matching.count();
        let report = record(first, ROOT);
        if count == 1 {
            return report;
        }
        return summary(report.state, format!("{count} sessions {label}"));
    }
    Record { state: ProgramState::Idle, id: ROOT.to_owned(), app: Some(APP), title: None, message: None }
}

fn record(session: &Pending, id: &str) -> Record {
    let (state, message) = match &session.state {
        PendingState::Working => (ProgramState::Working, None),
        PendingState::Done => (ProgramState::Done, None),
        PendingState::Error => (ProgramState::Error, None),
        PendingState::Blocked { kind, message } => (ProgramState::Blocked(Some(*kind)), clip(Some(message), 2048)),
    };
    Record { state, id: id.to_owned(), app: Some(APP), title: clip(session.title.as_deref(), 192), message }
}

/// `recordID`: record IDs must be 1 to 32 bytes of `[A-Za-z0-9_.+-]`, but session IDs only need a `ses` prefix.
fn record_id(id: &str) -> String {
    let valid =
        (1..=32).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.+-".contains(&byte));
    if valid {
        return id.to_owned();
    }
    format!("ses_{}", &opencode_util::hash::sha256_hex(id.as_bytes())[..16])
}

/// `clip`: records reject control characters and oversized fields, so the text becomes one line within `bytes`,
/// cut with an ellipsis.
fn clip(input: Option<&str>, bytes: usize) -> Option<String> {
    static CONTROLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\x00-\x1f\x7f-\x{9f}]+").unwrap());
    static SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\x{feff}]+").unwrap());
    let text = CONTROLS.replace_all(input.unwrap_or_default(), " ");
    let text = SPACE.replace_all(&text, " ");
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if text.is_empty() {
        return None;
    }
    if text.len() <= bytes {
        return Some(text.to_owned());
    }
    // Leave room for the 3-byte ellipsis and drop a character the byte cut split.
    let cut = (0..=bytes - 3).rev().find(|&index| text.is_char_boundary(index)).unwrap_or(0);
    Some(format!("{}…", text[..cut].trim_end_matches('\u{fffd}')))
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

    fn working(id: &str, title: &str) -> Pending {
        Pending { id: id.to_owned(), title: Some(title.to_owned()), state: PendingState::Working }
    }

    fn blocked(id: &str, kind: ProgramKind) -> Pending {
        Pending {
            id: id.to_owned(),
            title: None,
            state: PendingState::Blocked { kind, message: "Permission needs input".to_owned() },
        }
    }

    fn summary(sessions: &[Pending]) -> (ProgramState, Option<String>, Option<String>) {
        let root = reports(sessions).shift_remove(ROOT).unwrap();
        assert_eq!(root.id, ROOT);
        (root.state, root.title, root.message)
    }

    #[test]
    fn the_root_summarizes_the_pending_sessions() {
        let need = |count| Some(format!("{count} sessions need input"));
        let permission = ProgramState::Blocked(Some(ProgramKind::Permission));
        let table = [
            (vec![], (ProgramState::Idle, None, None)),
            (vec![working("ses_a", "A")], (ProgramState::Working, Some("A".to_owned()), None)),
            (
                vec![working("ses_a", "A"), working("ses_b", "B")],
                (ProgramState::Working, None, Some("2 sessions working".to_owned())),
            ),
            (
                vec![working("ses_a", "A"), blocked("ses_b", ProgramKind::Permission)],
                (permission, None, Some("Permission needs input".to_owned())),
            ),
            (
                vec![blocked("ses_a", ProgramKind::Permission), blocked("ses_b", ProgramKind::Permission)],
                (permission, None, need(2)),
            ),
            (
                vec![
                    blocked("ses_a", ProgramKind::Permission),
                    blocked("ses_b", ProgramKind::Question),
                    working("ses_c", "C"),
                ],
                (ProgramState::Blocked(None), None, need(2)),
            ),
        ];
        for (sessions, expected) in table {
            assert_eq!(summary(&sessions), expected, "{sessions:?}");
        }
    }

    #[test]
    fn work_precedes_unread_results_and_errors_precede_successes() {
        let done = Pending { state: PendingState::Done, ..working("ses_a", "Build") };
        let failed = Pending { state: PendingState::Error, ..working("ses_b", "Lint") };
        let all = reports(&[done.clone(), failed.clone(), working("ses_c", "Test")]);
        assert_eq!(all[ROOT].state, ProgramState::Working);
        assert_eq!(all[ROOT].title.as_deref(), Some("Test"));
        assert_eq!(all["ses_a"].state, ProgramState::Done);
        assert_eq!(all["ses_b"].state, ProgramState::Error);
        assert_eq!(summary(&[done, failed]).0, ProgramState::Error);
    }

    #[test]
    fn each_session_has_its_own_record() {
        let all = reports(&[working("ses_a", "A"), blocked("bad id", ProgramKind::Question)]);
        let keys: Vec<&str> = all.keys().map(String::as_str).collect();
        assert_eq!(keys, ["", "ses_a", "ses_4b2d2ff66c98b2a1"]);
        assert_eq!(all["ses_a"].state, ProgramState::Working);
        assert_eq!(all["ses_a"].app, Some(APP));
        assert_eq!(all[2].id, "ses_4b2d2ff66c98b2a1");
        assert_eq!(all[2].message.as_deref(), Some("Permission needs input"));
    }

    #[test]
    fn ids_are_kept_when_valid() {
        let long = "s".repeat(33);
        let table = [
            ("ses_01JABCDEFGHJKMNPQRSTVWXYZ0", "ses_01JABCDEFGHJKMNPQRSTVWXYZ0"),
            ("a.b+c-d_e", "a.b+c-d_e"),
            ("", "ses_e3b0c44298fc1c14"),
            ("bad id", "ses_4b2d2ff66c98b2a1"),
            (long.as_str(), "ses_92e184bdc693d19f"),
        ];
        for (input, expected) in table {
            assert_eq!(record_id(input), expected, "{input:?}");
        }
    }

    #[test]
    fn text_is_one_line_within_the_byte_limit() {
        assert_eq!(clip(None, 10), None);
        assert_eq!(clip(Some(" \n\t "), 10), None);
        assert_eq!(clip(Some("a\x1b[31m\n\nb\u{a0} c"), 20).as_deref(), Some("a [31m b c"));
        assert_eq!(clip(Some("abcdefghij"), 10).as_deref(), Some("abcdefghij"));
        assert_eq!(clip(Some("abcdefghijk"), 10).as_deref(), Some("abcdefg…"));
        // "é" is two bytes: the cut at byte 6 splits the third one.
        assert_eq!(clip(Some("aéééééé"), 9).as_deref(), Some("aéé…"));
    }
}
