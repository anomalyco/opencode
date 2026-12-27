//! A session's title edited in place, as Desktop's tab rename machine runs it
//! (`shell/titlebar/tab-rename-machine.ts`): `Arming` makes the title editable while focus
//! settles (the closing menu or the double-click still move it, so a blur then doesn't end the
//! edit), `Editing` ends on Enter, Escape or a blur. A changed title saves; while saves overlap
//! only the latest decides, and one that fails or takes longer than 15 s puts back the title the
//! server last accepted (`confirmed`) and says so.

use opencode_kit::client::Write;
use opencode_kit::servers::ServerKey;
use rune::machine::{Attempt, Effects, Seq};
use rune::{TextEdit, Tx, WakeKey};

use crate::generate_title::sync_wake;
use crate::host::{Offered, SessionMenuHost, on_server};
use crate::{Spot, Target};

/// `TAB_RENAME_SAVE_TIMEOUT_MS`.
pub const SAVE_TIMEOUT: f64 = 15.0;

/// Unique even ASCII `WakeKey` (`b"smnu_rnl"`, LSB `0`) for inline session-rename save timeouts.
const SMENU_RENAME_WAKE_KEY: WakeKey = WakeKey::new(0x736d_6e75_5f72_6e6c);

/// What a failed save has to say, which decides who shows its one toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// Nothing: no answer in time, or a failure that came without words.
    Unsaid,
    /// The write never left this machine.
    NotSent,
    /// The build may not send: ours only, so it says so in our words.
    ReadOnly,
    /// The server refused, in its words: `session_write_replied` shows them.
    Refused,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Edit {
    #[default]
    Idle,
    /// The field shows; it hasn't had focus yet.
    Arming { target: Target, initial: String },
    Editing { target: Target, initial: String },
}

/// Boxed payload for [`Save::Saving`].
#[derive(Clone, Debug, PartialEq)]
pub struct SavingTitle {
    pub attempt: Attempt,
    pub session: String,
    pub server: ServerKey,
    pub optimistic: String,
    pub confirmed: String,
    pub due: f64,
}

/// The title's save (`TabRenameSave`, `8 B` on 64-bit via `NonNull` niche).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Save {
    #[default]
    Idle,
    Saving(Box<SavingTitle>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Save>() == 8);

pub enum Event<'a> {
    /// `edit.start`: `title` is the title now.
    Start { target: Target, title: String },
    /// The field has focus (`edit.armed`).
    Armed,
    /// The field lost focus after it had it.
    Blurred { draft: &'a str, now: f64 },
    /// Enter (`edit.submit`).
    Submit { draft: &'a str, now: f64 },
    /// Escape (`edit.cancel`).
    Cancel,
    /// `server` answered a save of `session` to `title`.
    Replied { session: &'a str, server: &'a ServerKey, title: &'a str, ok: bool, current: Option<&'a str> },
    Tick { now: f64, current: Option<&'a str> },
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    /// The field opens on `title`, all of it selected, and takes focus.
    Arm(String),
    /// The field goes.
    Disarm,
    /// Show `title` for `session` on `server` now (`session.remember`).
    Remember { session: String, server: ServerKey, title: String },
    /// Send the save to `server` (`save.start`).
    Save { session: String, server: ServerKey, title: String },
    WakeAt(f64),
    Failed,
}

pub fn step(seq: &mut Seq, edit: &mut Edit, save: &mut Save, event: Event<'_>) -> Effects<Effect> {
    match event {
        // A rename already open keeps its title, its draft and its blur handling.
        Event::Start { target, title } => {
            if *edit != Edit::Idle {
                return Effects::none();
            }
            *edit = Edit::Arming { target, initial: title.clone() };
            Effects::one(Effect::Arm(title))
        }
        Event::Armed => {
            if let Edit::Arming { target, initial } = std::mem::take(edit) {
                *edit = Edit::Editing { target, initial };
            }
            Effects::none()
        }
        Event::Cancel => close(edit),
        Event::Blurred { draft, now } => match edit {
            Edit::Editing { target, .. } if target.spot == Spot::Row => close(edit),
            Edit::Editing { .. } => commit(seq, edit, save, draft, now),
            _ => Effects::none(),
        },
        Event::Submit { draft, now } => commit(seq, edit, save, draft, now),
        Event::Replied { session, server, title, ok, current } => match save {
            Save::Saving(st) if st.session == session && st.server == *server && st.optimistic == title => {
                let restore = failed(save, ok, current);
                *save = Save::Idle;
                restore
            }
            _ => Effects::none(),
        },
        Event::Tick { now, current } => match save {
            Save::Saving(st) if now + 1e-9 >= st.due => {
                let restore = failed(save, false, current);
                *save = Save::Idle;
                restore
            }
            _ => Effects::none(),
        },
    }
}

fn close(edit: &mut Edit) -> Effects<Effect> {
    if *edit == Edit::Idle {
        return Effects::none();
    }
    *edit = Edit::Idle;
    Effects::one(Effect::Disarm)
}

/// Ends the edit, saving a changed title that isn't empty.
fn commit(seq: &mut Seq, edit: &mut Edit, save: &mut Save, draft: &str, now: f64) -> Effects<Effect> {
    let (Edit::Arming { target, initial } | Edit::Editing { target, initial }) = std::mem::take(edit) else {
        return Effects::none();
    };
    let next = draft.trim();
    if next.is_empty() || next == initial {
        return Effects::one(Effect::Disarm);
    }
    // An overlapping save keeps the last title the server accepted, never the previous optimistic one.
    let confirmed = match save {
        Save::Saving(st) if st.session == target.id && st.server == target.server => st.confirmed.clone(),
        _ => initial,
    };
    let due = now + SAVE_TIMEOUT;
    *save = Save::Saving(Box::new(SavingTitle {
        attempt: seq.next(),
        session: target.id.clone(),
        server: target.server.clone(),
        optimistic: next.to_owned(),
        confirmed,
        due,
    }));
    Effects::Many(vec![
        Effect::Disarm,
        Effect::Remember { session: target.id.clone(), server: target.server.clone(), title: next.to_owned() },
        Effect::Save { session: target.id, server: target.server, title: next.to_owned() },
        Effect::WakeAt(due),
    ])
}

/// A failed or timed-out latest save puts back the accepted title, unless the server pushed
/// another meanwhile.
fn failed(save: &Save, ok: bool, current: Option<&str>) -> Effects<Effect> {
    let Save::Saving(st) = save else {
        return Effects::none();
    };
    if ok {
        return Effects::none();
    }
    let restore = (current == Some(st.optimistic.as_str())).then(|| Effect::Remember {
        session: st.session.clone(),
        server: st.server.clone(),
        title: st.confirmed.clone(),
    });
    match restore {
        Some(r) => Effects::two(r, Effect::Failed),
        None => Effects::one(Effect::Failed),
    }
}

/// Starts editing `t`'s title in place, all of it selected; one open elsewhere ends first.
pub fn begin_rename(host: &mut dyn SessionMenuHost, t: &Target) {
    if host.menus().generating(&t.server, &t.id) {
        return;
    }
    let Some(title) = on_server(host, &t.server, |h| h.session(&t.id).map(|i| i.title.to_string())).flatten() else {
        return;
    };
    finish_rename(host, true);
    dispatch(host, Event::Start { target: t.clone(), title }, Why::Unsaid);
}

/// Ends the edit: with `save`, a changed, non-empty title is sent. Nothing when none is open.
pub fn finish_rename(host: &mut dyn SessionMenuHost, save: bool) {
    if host.menus().renaming().is_none() {
        return;
    }
    let draft = host.menus().edit.text.clone();
    let now = host.clock();
    let event = if save { Event::Submit { draft: &draft, now } } else { Event::Cancel };
    dispatch(host, event, Why::Unsaid);
}

/// Runs `event` through the rename machine and carries out what it asks. `why` is what a
/// failure in `event` has to say.
pub(crate) fn dispatch(host: &mut dyn SessionMenuHost, event: Event<'_>, why: Why) {
    let waiting = match &host.menus().save {
        Save::Saving(st) => Some((st.session.clone(), st.optimistic.clone())),
        _ => None,
    };
    let effects = {
        let m = host.menus_mut();
        step(&mut m.seq, &mut m.rename, &mut m.save, event)
    };
    for effect in effects {
        match effect {
            Effect::Arm(title) => {
                let mut edit = TextEdit::new(title);
                // The caret sits at the start, so a long title shows from its first word.
                edit.anchor = edit.text.len();
                edit.focus = 0;
                edit.focused = true;
                host.menus_mut().edit = edit;
                host.on_rename_focus_taken();
            }
            Effect::Disarm => host.menus_mut().edit.focused = false,
            Effect::Remember { session, server, title } => {
                let _ = on_server(host, &server, |h| {
                    if h.session(&session).is_some() {
                        if let Some(sessions) = h.sessions_mut()
                            && let Some(info) = sessions.iter_mut().find(|s| s.id == session)
                        {
                            info.title = Box::from(title.as_str());
                        }
                        h.on_session_renamed(&server, &session, &title);
                        h.save_tabs();
                    }
                });
            }
            Effect::Save { session, server, title } => {
                // A story's write goes nowhere and a build that can't write sends none: each
                // answers at once.
                // The write says nothing itself when it can't go: this machine's one toast does.
                let (offered, current) = on_server(host, &server, |h| {
                    let offered = h.write_server_quiet(Write::Rename { session: session.clone(), title: title.clone() });
                    (offered, h.session(&session).map(|i| i.title.clone()))
                })
                .unwrap_or((Offered::NoWriter, None));
                let sent = offered == Offered::Sent;
                if host.stage_active() || !sent {
                    let why = match offered {
                        Offered::Sent => why,
                        Offered::NoWriter => Why::NotSent,
                        Offered::ReadOnly => Why::ReadOnly,
                    };
                    return dispatch(
                        host,
                        Event::Replied { session: &session, server: &server, title: &title, ok: sent, current: current.as_deref() },
                        why,
                    );
                }
            }
            // `poll_rename` keeps the save's deadline.
            Effect::WakeAt(_) => {}
            // One toast for a failed save, Desktop's (`tab-rename-machine.ts:274-283`,
            // `tab-nav.tsx:354-357`: `common.requestFailed`, the error's words under it).
            Effect::Failed => match why {
                // No answer in time: no words under it (`tab-rename-machine.ts:282`).
                Why::Unsaid => {
                    host.menus_mut().gave_up = waiting.clone();
                    host.toast_fail(opencode_i18n::t!("common.requestFailed"), "");
                }
                // Not sent: Desktop takes the description from `error.message`
                // (`tab-nav.tsx:354-357`); ours has a real cause, no connection to a server.
                Why::NotSent => host.toast_fail(opencode_i18n::t!("common.requestFailed"), opencode_i18n::t!("rune.send.disconnected")),
                // A read-only build is ours alone: it says what any write says there.
                Why::ReadOnly => host.toast_fail(opencode_i18n::t!("rune.send.nothingSent"), opencode_i18n::t!("rune.jobs.readOnly")),
                Why::Refused => {}
            },
        }
    }
}

/// Desktop's rename from a dialog or a palette command: the trimmed title, unless it's empty
/// or the same, goes to `session.update`. The list and the tab show it at once; the server's
/// event confirms it.
pub fn rename_session(host: &mut dyn SessionMenuHost, id: &str, title: &str) -> bool {
    let title = title.trim();
    let Some(current) = host.session(id).map(|s| &*s.title) else {
        return false;
    };
    if title.is_empty() || title == current {
        return false;
    }
    if let Some(sessions) = host.sessions_mut()
        && let Some(info) = sessions.iter_mut().find(|s| s.id == id)
    {
        info.title = Box::from(title);
    }
    let server = host.active_server();
    host.on_session_renamed(&server, id, title);
    host.save_tabs();
    host.write_server(Write::Rename { session: id.to_owned(), title: title.to_owned() });
    true
}

/// The field's focus and the save's deadline: focus arms the edit, and losing it afterwards
/// is a click away (Home's row cancels, the tab and the header save, as Desktop's blur
/// handlers do).
pub fn poll_rename(host: &mut dyn SessionMenuHost, now: f64, tx: &mut Tx) -> bool {
    let gen_changed = crate::generate_title::poll(host, now, tx);
    let before = host.menus().renaming();
    let focused = host.menus().edit.focused;
    let arming = matches!(host.menus().rename, Edit::Arming { .. });
    let editing = matches!(host.menus().rename, Edit::Editing { .. });
    if arming && focused {
        dispatch(host, Event::Armed, Why::Unsaid);
    } else if editing && !focused {
        let draft = host.menus().edit.text.clone();
        dispatch(host, Event::Blurred { draft: &draft, now }, Why::Unsaid);
    }
    if let Save::Saving(st) = &host.menus().save {
        let (session, server, due) = (st.session.clone(), st.server.clone(), st.due);
        // Only the deadline needs the title: another server is checked out just for it.
        if now + 1e-9 >= due {
            let title = on_server(host, &server, |h| h.session(&session).map(|i| i.title.clone())).flatten();
            dispatch(host, Event::Tick { now, current: title.as_deref() }, Why::Unsaid);
        }
    }
    let menus = host.menus();
    let save_due = match &menus.save {
        Save::Saving(st) if now.is_finite() => Some(st.due),
        Save::Saving(_) | Save::Idle => None,
    };
    sync_wake(&menus.generating.rename_armed_wake, SMENU_RENAME_WAKE_KEY, save_due, tx);
    let dialog = crate::rename_dialog::poll(host, now, tx);
    gen_changed || before != host.menus().renaming() || dialog
}
