//! Desktop host adapter for `opencode-feature-timeline-extras::question`
//! (`features/timeline-extras`).
//!
//! `QUESTION`, `Dock`, `reply`, `face_transition`, and `O(1)` empty-pending predicates stay eager
//! in `app_bg.wasm`. All `<App as QuestionHost>` coercions (outside native-only stories) and
//! question dock keyboard/morph helpers sit behind `#[rune::split("session_overlays")]` in
//! `crate::todos::split`.

#![deny(unsafe_code)]

use opencode_feature_timeline_extras::question::QuestionHost;
pub use opencode_feature_timeline_extras::question::{Dock, reply};
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use opencode_feature_timeline_extras::question::{long, scene_replied_payload};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_kit::model::Pending;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::Key;
use rune::{KeyEvent, Transition, Tx};
use rune_knobs::Knobs;
use serde_json::Value;

use crate::App;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::todos::split::extras::QuestionOp;
use crate::todos::split;

pub(crate) static QUESTION: opencode_kernel::Slot<Dock> = opencode_kernel::Slot::new();

impl QuestionHost for App {
    fn question_dock(&self) -> &Dock {
        self.kernel.slots.get(&QUESTION)
    }

    fn question_dock_mut(&mut self) -> &mut Dock {
        self.kernel.slots.get_mut(&QUESTION)
    }

    fn knobs(&self) -> &Knobs {
        &self.diag.knobs
    }

    fn question_shown(&self) -> bool {
        session_view::dock::question::asking(self).is_some()
    }

    fn question_id(&self) -> Option<String> {
        session_view::dock::question::id(self)
    }

    fn question_takes_text(&self) -> bool {
        session_view::dock::question::takes_text(self)
    }

    fn question_type(&mut self, text: &str) {
        session_view::dock::question::type_text(self, text);
    }

    fn question_last(&mut self) {
        session_view::dock::question::go_last(self);
    }

    fn question_leave_field(&mut self) {
        session_view::dock::question::leave_field(self);
    }

    fn dock_morph(&mut self, tx: &mut Tx) {
        session_view::dock::morph(self, tx);
    }

    fn question_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        session_view::dock::question::key(self, ev, tx)
    }

    fn fixture_question(&self) -> Option<&Value> {
        Some(&self.fixture_run.fixture["question"])
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
fn has_pending_question(s: &App) -> bool {
    s.pending.iter().any(|p| matches!(p, Pending::Form { secret: None, .. }))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn active_question_id(s: &App) -> Option<String> {
    if !has_pending_question(s) {
        return None;
    }
    session_view::dock::question::id(s)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn is_question_busy(s: &App, form_id: &str) -> bool {
    s.kernel
        .slots
        .try_untracked(&crate::permission::PERMISSION_SENT)
        .is_some_and(|sent| sent.for_server(s.checkout.active_untracked()).busy(form_id))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn close_morph_unloaded(s: &mut App) {
    if let Some(d) = s.kernel.slots.try_untracked(&QUESTION) {
        d.clear_rendered();
    }
    if s.subagent_page().is_none() {
        s.composer.focused = true;
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn morph_unloaded(s: &mut App, tx: &mut Tx) {
    tx.animated();
    tx.follow_edge();
    let Some(req) = s.dock_request() else {
        close_morph_unloaded(s);
        return;
    };
    let is_form = matches!(req, Pending::Form { .. });
    let face_id = req.id().to_owned();
    s.composer.focused = false;
    if is_form {
        split::extras::queue_question_morph(s, &face_id, tx);
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn question_key_unloaded(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !has_pending_question(s) {
        return false;
    }
    let Some(form) = session_view::dock::question::asking(s) else {
        return false;
    };
    let focused = tx.focused();
    let in_dock = focused.is_none_or(|k| k.starts_with("q-") || k.starts_with("question"))
        || (!s.composer.focused && focused == Some("composer"));
    if !in_dock {
        return false;
    }
    if ev.mods.alt || (ev.mods.cmd && ev.key != Key::Enter) {
        return false;
    }
    let bare_escape = ev.key == Key::Escape
        && !ev.mods.shift
        && !ev.mods.ctrl
        && !ev.mods.alt
        && !ev.mods.cmd;
    let editing_here = focused == Some("q-input")
        || s.kernel
            .slots
            .try_untracked(&QUESTION)
            .is_some_and(|d| d.focused_field(&form.id, &form.fields).is_some());
    if bare_escape && !editing_here && !is_question_busy(s, &form.id) {
        split::extras::clear_pending_question(s, &form.id);
        s.dismiss_form(&form.id);
        if s.dock_face_str().is_none() {
            close_morph_unloaded(s);
        }
        return true;
    }
    split::extras::queue_question_key(s, &form.id, ev, tx)
}

impl App {
    pub fn question_shown(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().q_shown)(self)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.q_shown)(self)
            } else if !has_pending_question(self) {
                false
            } else {
                let shown = session_view::dock::question::asking(self).is_some();
                if shown {
                    split::extras::schedule_bg_load(self);
                }
                shown
            }
        }
    }

    pub fn question_id(&self) -> Option<String> {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().q_id)(self)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.q_id)(self)
            } else {
                let id = active_question_id(self);
                if id.is_some() {
                    split::extras::schedule_bg_load(self);
                }
                id
            }
        }
    }

    pub fn question_takes_text(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().q_takes_text)(self)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.q_takes_text)(self)
            } else if !has_pending_question(self) {
                false
            } else if let Some(form) = session_view::dock::question::asking(self) {
                split::extras::schedule_bg_load(self);
                self.kernel
                    .slots
                    .get(&QUESTION)
                    .focused_field(&form.id, &form.fields)
                    .is_some()
            } else {
                false
            }
        }
    }

    pub fn question_type(&mut self, text: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().q_type_text)(self, text);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.q_type_text)(self, text);
            } else if let Some(form_id) = active_question_id(self) {
                split::extras::queue_question_op(self, &form_id, QuestionOp::Type(text.to_owned()));
            }
        }
    }

    pub fn question_last(&mut self) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().q_go_last)(self);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.q_go_last)(self);
            } else if let Some(form_id) = active_question_id(self) {
                split::extras::queue_question_op(self, &form_id, QuestionOp::GoLast);
            }
        }
    }

    pub fn question_leave_field(&mut self) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().q_leave_field)(self);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.q_leave_field)(self);
            } else if let Some(form_id) = active_question_id(self) {
                split::extras::queue_question_op(self, &form_id, QuestionOp::LeaveField);
            }
        }
    }

    pub fn morph(&mut self, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().q_morph)(self, tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.q_morph)(self, tx);
            } else {
                morph_unloaded(self, tx);
            }
        }
    }

    pub fn question_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().q_key)(self, ev, tx)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.q_key)(self, ev, tx)
            } else {
                question_key_unloaded(self, ev, tx)
            }
        }
    }
}

pub fn face_transition(s: &App) -> Transition {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (split::eager_module().q_face_transition)(s)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(s) {
            (m.q_face_transition)(s)
        } else {
            session_view::dock::face_transition(&s.diag.knobs)
        }
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod story {
    use rune::Play;

    use super::{long, scene_replied_payload};
    use crate::stories::{Trigger, emit, replay};
    use crate::App;

    const MULTILINE_CUSTOM: &str = "Use a fake clock for the main backoff loop so unit tests stay fast and deterministic on every CI runner.\n\nKeep one slow integration test on real timers so regressions in OS sleep/wake scheduling still surface before release.";

    rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
        ("question", |s| {
            crate::open_scene(s);
            s.finish_stream();
            let q = s.fixture_run.fixture["question"].clone();
            s.apply_event("form.created", &q);
        }),
        ("question-composer", |s| {
            crate::open_scene(s);
            s.finish_stream();
            let q = s.fixture_run.fixture["question"].clone();
            s.apply_event("form.created", &q);
        }),
        ("question-composer-multiline", |s| {
            crate::open_scene(s);
            s.finish_stream();
            let q = s.fixture_run.fixture["question"].clone();
            s.apply_event("form.created", &q);
            s.question_type(MULTILINE_CUSTOM);
        }),
        ("question-composer-many", |s| {
            crate::open_scene(s);
            s.finish_stream();
            let mut q = s.fixture_run.fixture["question"].clone();
            let fields: Vec<serde_json::Value> = (0..38)
                .map(|i| {
                    serde_json::json!({
                        "key": format!("q{i}"),
                        "type": "string",
                        "title": format!("Item {}", i + 1),
                        "description": format!("Approve updating item {} of 38 in the migration batch?", i + 1),
                        "custom": true,
                        "options": [
                            { "value": "Approve", "label": "Approve", "description": "Apply this change as proposed." },
                            { "value": "Reject", "label": "Reject", "description": "Skip this item and leave it unchanged." }
                        ],
                    })
                })
                .collect();
            q["fields"] = serde_json::Value::Array(fields);
            s.apply_event("form.created", &q);
        }),
        // Answered elsewhere at 1.5 s, asked again at 2.5 s: the morph both ways.
        ("question-morph", |s| {
            crate::open_scene(s);
            s.finish_stream();
            let q = s.fixture_run.fixture["question"].clone();
            s.apply_event("form.created", &q);
            let replied = scene_replied_payload(&q);
            *s.fixture_run.playback = [(1.5, "form.replied".into(), replied), (2.5, "form.created".into(), q)].into();
        }),
        ("question-long", |s| {
            crate::open_scene(s);
            s.finish_stream();
            let q = long::form(s);
            s.apply_event("form.created", &q);
        }),
    ]);

    rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
        crate::stories::Story::session("Question dock/Long question", LONG_KEYS),
    ]);

    const LONG_KEYS: &[Trigger] = &[
        replay(long_open),
        Trigger {
            key: 'w',
            label: "Walk the answers with ↓ and ↑",
            run: |s, tx| {
                tx.clear();
                long_walk(s, tx);
            },
        },
    ];

    fn long_open(s: &mut App, tx: &mut Play<App>) {
        s.finish_stream();
        tx.after(0.3, |s, tx| {
            let q = long::form(s);
            emit(s, "form.created", q, tx);
        });
        tx.after(1.2, long_walk);
    }

    fn long_walk(_: &mut App, tx: &mut Play<App>) {
        tx.after(0.0, long_down);
    }

    fn long_down(s: &mut App, tx: &mut Play<App>) {
        if !long::step_down(s, tx) {
            tx.after(long::WALK_BEAT_S * 2.0, long_up);
        } else {
            tx.after(long::WALK_BEAT_S, long_down);
        }
    }

    fn long_up(s: &mut App, tx: &mut Play<App>) {
        if long::step_up(s, tx) {
            tx.after(long::WALK_BEAT_S, long_up);
        }
    }
}
