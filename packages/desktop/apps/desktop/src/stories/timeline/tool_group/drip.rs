//! The Long tool group story's simultaneous-drip variant: a 40-tool group opens at the pinned
//! end while the live reply below it keeps streaming, so the settle's no-growth prepend and the
//! drip's own growth land on the same poll without one snapping the other, then finish cleanly
//! through `LandingOwner` (`Working -> Copy`).

use opencode_kit::model::{Assistant, Message, Part, ToolStatus};
use rune::Play;
use serde_json::json;

use crate::App;

/// Ends `session` with a running turn whose 40 tools fold into the long group, whose text keeps
/// arriving across the staged open's settle, and whose turn finishes once the words land.
pub(super) fn open(s: &mut App, tx: &mut Play<App>, session: &str) {
    let Some(t) = s.transcripts.get_mut(session) else { return };
    let lead = "The watchdog and the backoff hold up so far. ";
    let parts: Vec<Part> = (0..super::TOOLS).map(|k| super::live_tool_part(k, ToolStatus::Completed)).collect();
    t.messages.push(Message::User { id: "msg_zzfold0".into(), text: "Look through the reconnect code again before you merge.".into() });
    t.messages.push(Message::Assistant(Assistant { id: "msg_zzfold1".into(), completed: None.into(), parts: parts.into(), ..Default::default() }));
    s.running.insert(session.to_owned());
    let id = session.to_owned();
    crate::stories::emit(s, "session.text.started", json!({ "sessionID": id, "assistantMessageID": "msg_zzfold1", "ordinal": 0 }), tx);
    // `session.text.started` mounts the row empty, so the lead is its first delta rather than a
    // text part that event would overwrite.
    crate::stories::emit(s, "session.text.delta", json!({ "sessionID": id, "assistantMessageID": "msg_zzfold1", "ordinal": 0, "delta": lead }), tx);
    // The group opens at 0.6 s and settles about 0.64 s later; these deltas straddle that frame.
    tx.after(0.6, |s, tx| super::flip(s, tx));
    let words = "The retry loop still waits out the full window on a half-open socket, so a long sleep never reaches the reader.";
    let chunks: Vec<&str> = words.split_inclusive(' ').collect();
    let end = 1.14 + chunks.len() as f64 * 0.045 + 0.05;
    for (k, w) in chunks.into_iter().enumerate() {
        let sid = id.clone();
        let delta = w.to_owned();
        tx.after(1.14 + k as f64 * 0.045, move |s, tx| {
            crate::stories::emit(s, "session.text.delta", json!({ "sessionID": sid, "assistantMessageID": "msg_zzfold1", "ordinal": 0, "delta": delta }), tx);
        });
    }
    let full = format!("{lead}{words}");
    let sid_end = id.clone();
    tx.after(end, move |s, tx| {
        crate::stories::emit(s, "session.text.ended", json!({ "sessionID": sid_end, "assistantMessageID": "msg_zzfold1", "ordinal": 0, "text": full }), tx);
    });
    tx.after(end + 0.05, move |s, tx| {
        crate::stories::emit(s, "session.step.ended", json!({ "sessionID": id, "assistantMessageID": "msg_zzfold1", "finish": "stop" }), tx);
        crate::stories::emit(s, "session.execution.succeeded", json!({ "sessionID": id }), tx);
    });
}
