//! Desktop host adapter for `opencode-feature-timeline-extras::question`
//! (`features/timeline-extras`).

pub use opencode_feature_timeline_extras::question::*;

use rune::{KeyEvent, Transition, Tx};
use rune_knobs::Knobs;
use serde_json::Value;

use crate::App;

pub(crate) static QUESTION: opencode_kernel::Slot<Dock> = opencode_kernel::Slot::new();

impl QuestionHost for App {
    fn question_dock(&self) -> &Dock {
        self.kernel.slots.get(&QUESTION)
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
        session_view::dock::question_key(self, ev, tx)
    }

    fn fixture_question(&self) -> Option<&Value> {
        Some(&self.fixture_run.fixture["question"])
    }
}

impl App {
    pub fn question_shown(&self) -> bool {
        opencode_feature_timeline_extras::question::shown(self)
    }

    pub fn question_id(&self) -> Option<String> {
        opencode_feature_timeline_extras::question::id(self)
    }

    pub fn question_takes_text(&self) -> bool {
        opencode_feature_timeline_extras::question::takes_text(self)
    }

    pub fn question_type(&mut self, text: &str) {
        opencode_feature_timeline_extras::question::type_text(self, text);
    }

    pub fn question_last(&mut self) {
        opencode_feature_timeline_extras::question::go_last(self);
    }

    pub fn question_leave_field(&mut self) {
        opencode_feature_timeline_extras::question::leave_field(self);
    }

    pub fn morph(&mut self, tx: &mut Tx) {
        opencode_feature_timeline_extras::question::morph(self, tx);
    }

    pub fn question_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        opencode_feature_timeline_extras::question::key(self, ev, tx)
    }

    /// Whether the current route belongs to the active server peer (or is not a live session).
    pub(crate) fn on_active_peer(&self) -> bool {
        !matches!(
            &*self.route,
            crate::Route::Session { server, .. }
                if self.live()
                    && !crate::servers::runtime::same_peer_key(
                        server,
                        crate::servers::runtime::active(self),
                    )
        )
    }

    /// Moves focus onto the active dock (question or permission) or prompt composer when
    /// eligible. Skips a busy question form (whose dock handler would blur to nothing) and
    /// returns [`SessionEntryFocus::StageHeld`] while a story stage owns focus.
    pub(crate) fn focus_session_entry(
        &mut self,
        can_compose: bool,
        ring: bool,
        tx: &mut Tx,
    ) -> SessionEntryFocus {
        use session_view::dock::DockHost as _;

        let on_active = self.on_active_peer();
        let dock_req = on_active.then(|| self.dock_request()).flatten();
        let dock_shown = dock_req.is_some();
        let dock_busy_form = matches!(
            dock_req,
            Some(opencode_kit::model::Pending::Form { id, .. }) if self.dock_busy(id)
        );
        let eligible = crate::auto_focus_composer(tx)
            && (dock_shown || (can_compose && self.has_composer()));
        if self.fixture_run.stage.is_some() {
            if (!eligible || !can_compose || dock_shown)
                && rune::Tracked::untracked(&self.composer).focused
            {
                self.composer.focused = false;
            }
            if !eligible && tx.focused() == Some("prompt") {
                tx.blur();
            }
            return SessionEntryFocus::StageHeld;
        }
        if !eligible {
            return SessionEntryFocus::Skipped;
        }
        blur_competing_fields(self);
        if dock_shown {
            if dock_busy_form {
                return SessionEntryFocus::Skipped;
            }
            session_view::dock::focus(self, tx);
            return SessionEntryFocus::Focused;
        }

        if !rune::Tracked::untracked(&self.composer).focused {
            self.composer.focused = true;
        }
        if tx.focused() != Some("prompt") || ring != tx.focus_visible() {
            tx.focus("prompt", ring);
        }
        SessionEntryFocus::Focused
    }

    /// Moves focus onto the opened session or draft's active dock (question or permission) or
    /// prompt composer, leaving roving keyboard focus in a `tablist` untouched when requested.
    pub(crate) fn focus_opened_entry(&mut self, can_compose: bool, keep_tablist_focus: bool, tx: &mut Tx) {
        if keep_tablist_focus {
            if rune::Tracked::untracked(&self.composer).focused {
                self.composer.focused = false;
            }
            return;
        }
        if self.focus_session_entry(can_compose, tx.focus_visible(), tx) == SessionEntryFocus::Skipped {
            if rune::Tracked::untracked(&self.composer).focused {
                self.composer.focused = false;
            }
            if tx.focused() == Some("prompt") {
                tx.blur();
            }
        }
    }
}

/// Outcome of [`App::focus_session_entry`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionEntryFocus {
    Focused,
    StageHeld,
    Skipped,
}

fn blur_competing_fields(app: &mut App) {
    if rune::Tracked::untracked(&app.search).focused {
        app.search.focused = false;
    }
    if app.kernel.slots.untracked(&crate::find::FIND).input.focused {
        app.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
    }
    crate::panels::blur_side_focus(app);
    if app.kernel.slots.untracked(&crate::panels::SIDE).active_pane_focus
        != crate::panels::SessionPane::Side
    {
        app.kernel.slots.get_mut(&crate::panels::SIDE).active_pane_focus =
            crate::panels::SessionPane::Side;
    }
    crate::plugin_host::blur_fields(app);
}

pub fn face_transition(s: &App) -> Transition {
    opencode_feature_timeline_extras::question::face_transition(s)
}

/// Advances or submits an armed single-select confirmation beat once its 120 ms hold elapses.
pub fn poll_confirm(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    s.kernel
        .slots
        .try_untracked(&QUESTION)
        .is_some_and(|d| d.confirm_armed())
        && session_view::dock::question::poll(s, now, tx)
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

pub(crate) fn read_images(s: &mut App, target: session_view::dock::question::Target, handles: Vec<rune::FileHandle>) {
    use session_view::composer::attachments;
    if handles.is_empty() { return; }
    let Some(index) = target.begin(s) else { return };
    let deliver = s.deliverer();
    let ticket = target.clone();
    if let Err(err) = opencode_kit::async_task::spawn_async("question-images", async move {
        let result = async {
            let mut files = Vec::new();
            let mut budget = attachments::MAX_BYTES;
            for handle in handles {
                let name = handle.name().to_owned();
                let mime = attachments::native_mime(std::path::Path::new(&name))
                    .filter(|mime| mime.starts_with("image/"))
                    .ok_or_else(|| format!("Unsupported image: {name}. No files added."))?;
                let bytes = handle.read_range(0, budget + 1).await.map_err(|err| err.to_string())?;
                if bytes.len() > budget {
                    return Err(opencode_i18n::t!("desktop.picker.error.sizeLimit", limit = attachments::MAX_BYTES >> 20));
                }
                if !attachments::valid_image_bytes(mime, &bytes) {
                    return Err(format!("Invalid image: {name}. No files added."));
                }
                budget -= bytes.len();
                files.push(opencode_kit::model::Attachment { mime: mime.into(), name, bytes: bytes.into(), media: None });
            }
            Ok(files)
        }.await;
        deliver(Box::new(move |s, tx| ticket.finish(s, index, result, tx)));
    }) {
        s.deliverer()(Box::new(move |s, tx| target.finish(s, index, Err(err.to_string()), tx)));
    }
}
