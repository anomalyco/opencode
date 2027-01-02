//! A /btw tab is another view of a real session. The plugin owns the strip,
//! history and onboarding; the regular session stack owns the conversation.
use std::collections::HashMap;

use opencode_kernel::Slot;
use opencode_feature_annotations::quote::Pending;
use opencode_kit::model::{ModelRef, Pending as Request};
use opencode_kit::prompt::Prompt;
use rune::{El, TextEdit, Tracked, Tx, col, spacer, text};
use session_view::composer;
use opencode_pickers::{self as pickers, Effort, PickerHost, Selection};

use crate::App;
use crate::palette::Pal;

pub(crate) static THREADS: Slot<Threads> = Slot::new();

#[derive(Default)]
pub(crate) struct Threads(HashMap<String, Thread>);

enum Thread {
    Opening,
    Failed(String),
    Open { selection: Selection, edit: Box<TextEdit>, phase: Phase },
}

enum Phase {
    Ready,
    Submitting,
}

enum Write {
    Sending { words: String, quotes: Vec<Pending> },
    Switching(ModelRef),
    Stopping,
}

pub(crate) fn contains(s: &App, id: &str) -> bool {
    s.kernel.slots.try_untracked(&THREADS).is_some_and(|threads| threads.0.contains_key(id))
}

/// Whether `id` is an open thread whose tab is on screen, so its composer can take a quote. A
/// narrow window has no view for one, and a New tab page is drawn over its pane's active tab.
pub(crate) fn takes_quotes(s: &App, id: &str) -> bool {
    if s.narrow() || !matches!(s.kernel.slots.get(&THREADS).0.get(id), Some(Thread::Open { .. })) { return false; }
    let key = crate::panels::panel_key("btw", id);
    s.side_tab_visible(&key) && s.panel_session_id().is_some_and(|root| {
        s.session_side(root).is_some_and(|side| {
            let pane = crate::panels::tabs::session_tab_pane(&side.tab_state.tabs, &key);
            s.shown_new_tab(root, pane, Some(&key)).is_none()
        })
    })
}

pub(crate) fn refresh(s: &App, id: &str) {
    if contains(s, id) { s.kernel.slots.touch(&THREADS); }
}

pub(crate) fn keep(s: &App, ids: &mut Vec<String>) {
    if let Some(threads) = s.kernel.slots.try_untracked(&THREADS) {
        ids.extend(threads.0.keys().cloned());
    }
}

pub(crate) fn close(s: &mut App, id: &str, tx: &mut Tx) {
    if s.pickers().target.as_ref().is_some_and(|target| target.scope == id) {
        s.close_picker_with(pickers::menu::CloseReason::Replaced, tx);
    }
    s.kernel.slots.get_mut(&THREADS).0.remove(id);
    if has_quotes(s, id) { s.kernel.slots.get_mut(&crate::quote::QUOTE).take_thread(id); }
}

fn open(s: &mut App, parent: String, id: String) {
    if contains(s, &id) { return; }
    s.kernel.slots.get_mut(&THREADS).0.insert(id.clone(), Thread::Opening);
    s.job_async(move |srv| async move {
        let result = srv.get(&format!("/api/experimental/session/{id}/side/metadata")).await;
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let Some(slot) = s.kernel.slots.get_mut(&THREADS).0.get_mut(&id) else { return };
            let info = match result {
                Ok(v) if v["data"]["mainSessionID"] == parent => v,
                Ok(_) => {
                    *slot = Thread::Failed(opencode_i18n::t!("common.requestFailed").to_owned());
                    return;
                }
                Err(err) => {
                    *slot = Thread::Failed(err.to_string());
                    return;
                }
            };
            let data = &info["data"];
            *slot = Thread::Open {
                selection: Selection {
                    model: ModelRef::parse(&data["model"]),
                    agent: data["agent"].as_str().unwrap_or_default().to_owned(),
                    effort: Effort::Chosen,
                },
                edit: Box::new(TextEdit::new("")),
                phase: Phase::Ready,
            };
            s.open_page(&id, tx);
            s.read_requests(&id);
            s.reread_inbox(&id);
        }) as crate::jobs::Apply
    });
}

pub(crate) fn selected(s: &mut App, id: &str, model: &ModelRef) {
    if contains(s, id)
        && let Some(Thread::Open { selection, .. }) = s.kernel.slots.get_mut(&THREADS).0.get_mut(id)
    {
        selection.model.clone_from(model);
    }
}

pub(crate) fn switch(s: &mut App, id: &str, model: ModelRef) {
    write(s, id, Write::Switching(model));
}

fn editor<'a>(s: &'a mut App, id: &str) -> Option<&'a mut TextEdit> {
    match s.kernel.slots.get_mut(&THREADS).0.get_mut(id)? {
        Thread::Open { edit, .. } => Some(edit),
        _ => None,
    }
}

fn has_quotes(s: &App, id: &str) -> bool {
    s.kernel.slots.get(&crate::quote::QUOTE).thread_items(id).next().is_some()
}

fn submit(s: &mut App, id: &str, stop: bool, tx: &mut Tx) {
    if stop {
        write(s, id, Write::Stopping);
        return;
    }
    let quoted = has_quotes(s, id);
    let Some(edit) = editor(s, id) else { return };
    if edit.text.trim().is_empty() && !quoted { return; }
    let words = edit.text.clone();
    write(s, id, Write::Sending { words, quotes: Vec::new() });
    tx.scroll_to_y(format!("scroll-{id}"), f32::MAX);
    tx.focus(format!("prompt-{id}"), false);
}

fn write(s: &mut App, id: &str, mut action: Write) {
    if !s.can_write() { return; }
    let Some(Thread::Open { phase, edit, .. }) = s.kernel.slots.get_mut(&THREADS).0.get_mut(id) else { return };
    if !matches!(phase, Phase::Ready) { return; }
    if matches!(action, Write::Sending { .. }) { edit.replace_text(""); }
    *phase = Phase::Submitting;
    if let Write::Sending { quotes, .. } = &mut action && has_quotes(s, id) {
        *quotes = s.kernel.slots.get_mut(&crate::quote::QUOTE).take_thread(id);
    }
    let id = id.to_owned();
    s.job_async(move |srv| async move {
        let result = match &action {
            Write::Sending { words, quotes } => {
                let comments: Vec<_> = quotes.iter().map(|q| q.comment.clone()).collect();
                let text = opencode_kit::quote::model_text(words, &comments);
                srv.send(&id, &Prompt { text, display_text: Some(words.clone()), comments, ..Prompt::default() }).await.map(|_| ())
            }
            Write::Switching(model) => srv.switch_model(&id, model).await,
            Write::Stopping => srv.stop(&id).await.map(|_| ()),
        };
        Box::new(move |s: &mut App, _: &mut Tx| {
            let Some(Thread::Open { phase, edit, selection, .. }) = s.kernel.slots.get_mut(&THREADS).0.get_mut(&id) else { return };
            *phase = Phase::Ready;
            match result {
                Ok(()) => {
                    if let Write::Switching(model) = action { selection.model = model; }
                }
                Err(err) => {
                    if let Write::Sending { words, quotes } = action {
                        edit.replace_text(&format!("{words}{}", edit.text));
                        if !quotes.is_empty() { s.kernel.slots.get_mut(&crate::quote::QUOTE).restore_thread(&id, quotes); }
                    }
                    crate::status_toast::failed_wire(s, opencode_i18n::t!("common.requestFailed"), &err);
                }
            }
        }) as crate::jobs::Apply
    });
}

pub(crate) fn view(s: &App, p: &Pal, parent: &str, id: &str, width: f32, tip: El) -> El {
    let body = col().key(format!("thread-{id}")).w_full().h_full().fill(p.bg_base);
    let threads = s.kernel.slots.get(&THREADS);
    let Some(thread) = threads.0.get(id) else {
        let (parent, id) = (parent.to_owned(), id.to_owned());
        s.later(Box::new(move |s, _| open(s, parent, id)));
        return body;
    };
    let Thread::Open { selection, edit, phase, .. } = thread else {
        if let Thread::Failed(reason) = thread {
            let id = id.to_owned();
            return body.padding(16.0).child(text(reason.clone()).color(p.muted).wrap())
                .child(crate::widgets::button(opencode_i18n::t!("common.retry"), rune_kit::ButtonVariant::Neutral)
                    .build(&crate::palette::kit(p)).on_press(move |s: &mut App, tx: &mut Tx| close(s, &id, tx)));
        }
        return body;
    };

    let transcript = Tracked::untracked(&s.transcripts).get(id);
    let timeline = session_view::read_only(s, p, id, transcript);
    let mut dock = col().w_full().center().px(session_view::style::DOCK_SIDE).pb(session_view::style::DOCK_SIDE);
    let mut permissions = s.pending.iter().filter(|req| req.session() == id && matches!(req, Request::Permission { .. }));
    if let Some(req) = permissions.next() {
        dock = dock.children(session_view::dock::permission::card(s, p, req.clone(), 1 + permissions.count(), None).unwrap_or_default());
    } else {
        let mut toolbar = vec![text("/btw").font(composer::PROMPT).color(p.faint).pl(8.0)];
        toolbar.extend(pickers::view::embedded(s, p, id, selection, width < 520.0));
        toolbar.push(spacer().min_w(0.0));
        let card = composer::embedded(s, p, id, composer::Embedded {
            edit, access: editor, submit, toolbar,
            quotes: crate::quote::cards::thread_chips(s, p, id),
            submitting: matches!(phase, Phase::Submitting),
            busy: s.session_busy(id),
            placeholder: crate::plugin_host::sources::builtin_message("btw", opencode_i18n::locale().id(), "thread.followUp")
                .unwrap_or(opencode_i18n::t!("ui.promptInput.label")).to_owned(),
        });
        dock = dock.child(tip).child(card);
    }
    body.child(timeline).child(dock)
}
