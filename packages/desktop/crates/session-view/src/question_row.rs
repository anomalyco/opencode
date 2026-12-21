//! A question call in the timeline, as Desktop's `session-ui/src/tools/tool-renderer.tsx`
//! ("question") shows it. Answered, a "Questions  N answered" disclosure that starts open and
//! lists each question over its answer, multiple picks joined with commas and typed answers as
//! typed, everything wrapping. Dismissed, a quiet "Questions dismissed" at the right. Failed
//! another way, the error. While the dock asks, nothing: the dock is the question.

use opencode_kit::model::{ToolPayload, ToolStatus};
use opencode_ui::virtual_key::with_u64_key;
use rune::{El, col, row, text};
use serde_json::Value;

use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{UI, UI_MED, arrow, readable};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod split_bridge;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub use split_bridge::{
    QuestionRowLoadState, has_deferred, has_request, install_split_hooks, register_host,
    set_load_state, take_deferred, take_requests,
};

/// Each question's text, and its answer once the call has them (`None` before).
pub fn answers(input: &Value, metadata: &Value) -> (Vec<String>, Option<Vec<String>>) {
    let questions: Vec<String> = input["questions"].as_array().into_iter().flatten().filter_map(|q| q["question"].as_str().map(str::to_owned)).collect();
    let got: Vec<Vec<String>> = metadata["answers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>())
        .collect();
    if got.is_empty() {
        return (questions, None);
    }
    let answers = (0..questions.len()).map(|i| got.get(i).map(|a| a.join(", ")).filter(|a| !a.is_empty()).unwrap_or_else(|| opencode_i18n::t!("ui.question.answer.none").into())).collect();
    (questions, Some(answers))
}

/// The error a failed call shows, without its "Error: " prefix.
fn error(status: &ToolStatus, payload: &ToolPayload) -> Option<String> {
    let e = payload.summary().error().filter(|_| *status == ToolStatus::Error)?;
    Some(e.replace("Error: ", "").trim().to_owned()).filter(|e| !e.is_empty())
}

mod ops {
    use rune::El;
    use rune_knobs::Knobs;

    use crate::TimelineHost;
    use crate::palette::Pal;
    use crate::tools::Call;

    pub(super) trait QuestionOps: 'static {
        fn is_open(&self, key: &str, default: bool) -> bool;
        fn is_shutting(&self, key: &str) -> bool;
        fn default_open(&self, call: &Call<'_>) -> bool;
        fn error_card(&self, p: &Pal, session: &str, call: &Call<'_>) -> El;
        fn knobs(&self) -> &Knobs;
        fn bind_toggle(&self, trigger: El, key: String, hold: String) -> El;
    }

    const _: Option<&dyn QuestionOps> = None;

    impl<S: TimelineHost> QuestionOps for S {
        fn is_open(&self, key: &str, default: bool) -> bool { crate::disclosure::is_open(self, key, default) }
        fn is_shutting(&self, key: &str) -> bool { crate::disclosure::is_shutting(self, key) }
        fn default_open(&self, call: &Call<'_>) -> bool { crate::tools::default_open(self, call) }
        fn error_card(&self, p: &Pal, session: &str, call: &Call<'_>) -> El { crate::tools::error::card(self, p, session, call) }
        fn knobs(&self) -> &Knobs { <S as TimelineHost>::knobs(self) }
        fn bind_toggle(&self, trigger: El, key: String, hold: String) -> El {
            trigger.on_press(crate::disclosure::set::<S>(key, true, hold))
        }
    }
}

#[inline(never)]
fn is_open_inner(s: &dyn ops::QuestionOps, id: &str, status: &ToolStatus, payload: &ToolPayload) -> bool {
    match error(status, payload) {
        Some(e) if e.contains("dismissed this question") => false,
        Some(_) => {
            let call = crate::tools::Call::from_payload(id, "question", status, payload);
            s.is_open(&crate::tools::key(id), s.default_open(&call))
        }
        None => cached_answers(payload).1.is_some() && s.is_open(&format!("question-{id}"), true),
    }
}

/// Whether the question row renders an expanded body below its 28 pt header line.
#[inline]
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn is_open<S: TimelineHost>(s: &S, id: &str, status: &ToolStatus, payload: &ToolPayload) -> bool {
    split_bridge::question_is_open(s, id, status, payload)
}

/// Whether the question row renders an expanded body below its 28 pt header line.
#[inline]
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn is_open<S: TimelineHost>(s: &S, id: &str, status: &ToolStatus, payload: &ToolPayload) -> bool {
    is_open_impl(s, id, status, payload)
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(crate) fn is_open_impl<S: TimelineHost>(s: &S, id: &str, status: &ToolStatus, payload: &ToolPayload) -> bool {
    is_open_inner(s, id, status, payload)
}

#[inline(never)]
fn view_inner(s: &dyn ops::QuestionOps, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
    let key = format!("question-{id}");
    match error(status, payload) {
        Some(e) if e.contains("dismissed this question") => row()
            .key(key)
            .w_full()
            .h(28.0)
            .center_y()
            .justify_end()
            .child(text(opencode_i18n::t!("ui.messagePart.questions.dismissed")).key("dismissed").font(UI).color(p.faint)),
        // Failed another way: the tool error card every other tool's failure shows.
        Some(_) => col().key(key).w_full().child(s.error_card(p, session, &crate::tools::Call::from_payload(id, "question", status, payload))),
        None => answered(s, p, &key, payload),
    }
}

#[inline]
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn view<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
    split_bridge::question_view(s, p, session, id, status, payload)
}

#[inline]
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub fn view<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
    view_impl(s, p, session, id, status, payload)
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(crate) fn view_impl<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, status: &ToolStatus, payload: &ToolPayload) -> El {
    view_inner(s, p, session, id, status, payload)
}

fn cached_answers(payload: &ToolPayload) -> std::rc::Rc<(Vec<String>, Option<Vec<String>>)> {
    type Qa = std::rc::Rc<(Vec<String>, Option<Vec<String>>)>;
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::VecDeque<((u64, u64), Qa)>> =
            const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    }
    let key = (payload.summary().input.input_hash, payload.summary().metadata_hash);
    crate::tools::fifo_cache(&CACHE, 16, |k| *k == key, || {
        (key, std::rc::Rc::new(answers(&payload.input(), &payload.metadata())))
    })
}

#[inline(never)]
fn answered(s: &dyn ops::QuestionOps, p: &Pal, key: &str, payload: &ToolPayload) -> El {
    let qa = cached_answers(payload);
    let (questions, answers) = (&qa.0, &qa.1);
    let n = questions.len();
    let subtitle = match (answers, n) {
        (_, 0) => String::new(),
        (Some(_), n) => opencode_i18n::t!("ui.question.subtitle.answered", count = n),
        (None, n) => format!("{n} {}", opencode_i18n::plural_text(opencode_i18n::plural_key!("ui.common.question"), n as u64)),
    };
    // Answered, it starts open: `expanded` holds it while the reader shuts it.
    let open = answers.is_some() && s.is_open(key, true);
    // Shutting, the answers stay mounted under the row's clip while it folds.
    let shutting = answers.is_some() && s.is_shutting(key);
    let mut trigger = row()
        .key("trigger")
        .role("button")
        .label(format!("{} {subtitle}", opencode_i18n::t!("ui.tool.questions")).trim().to_owned())
        .expanded(open)
        .h(28.0)
        .gap(8.0)
        .center_y()
        .child(text(opencode_i18n::t!("ui.tool.questions")).key("title").font(UI_MED).color(p.text));
    if !subtitle.is_empty() {
        trigger = trigger.child(text(subtitle).key("subtitle").font(UI).color(p.muted));
    }
    if answers.is_some() {
        let a = arrow(p, open);
        // The arrow fades in and out over 0.15 s ease (`collapsible.css:27-44`); pointer cursor
        // matches `basic-tool.css:11`.
        let btn = trigger
            .self_start()
            .radius(4.0)
            .focus_default(p)
            .hover_group_focus()
            .hover_motion(crate::style::HOVER_FADE, crate::style::HOVER_FADE);
        trigger = s
            .bind_toggle(btn, key.to_owned(), format!("{key}/trigger"))
            .child(if open || crate::style::hover_none() { a } else { a.group_opacity(0.0, 1.0) });
    }
    let mut c = col().key(key.to_owned()).w_full().child(trigger);
    if let (true, Some(answers)) = (open || shutting, answers) {
        let items = questions.iter().zip(answers).enumerate().map(|(i, (q, a))| {
            with_u64_key("qa-", i as u64, |k| col().key(k))
                .w_full()
                .gap(2.0)
                .child(readable(p, text(q.clone()).key("q").dir(rune::Direction::Auto).font(UI.lh(20.0)).color(p.muted).wrap().w_full()))
                .child(readable(p, text(a.clone()).key("a").dir(rune::Direction::Auto).font(UI.lh(20.0)).color(p.text).wrap_anywhere().w_full()))
        });
        // 8 under the header; 4 under the last answer, whose 20 pt line ends 2 under its words,
        // so the words end 6 over the row's foot as a closed header's do (`rhythm::block_edges`).
        let answers = crate::disclosure::reveal(s.knobs(), col().key("answers").w_full().pl(12.0).pt(8.0).pb(4.0).gap(12.0).children(items));
        // Shutting, the answers' height drops now so the row springs at once, while they stay
        // painted under its clip until the fold lands.
        c = c.child(crate::disclosure::body_slot(answers, shutting));
    }
    c
}

