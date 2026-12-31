//! The question dock: Desktop's `session-question-dock.tsx` and `question-keys.ts`. When the
//! open session waits on a question, the composer's surface morphs into it (`ComposerMorph`,
//! `spring-height.tsx`) on `docks.morph` (`dock::knobs`) and morphs back once answered or
//! dismissed with the composer draft intact.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use opencode_kit::model::{Field, FieldKind, Pending};
use rune::{Key, KeyEvent, KeyPlatform, TextEdit, Tx};
use serde_json::Value;

use super::{BoundRequest, DockHost, DockKind, RenderedDock, ops};

mod bytes;
pub(super) mod confirm;
mod shared;
mod composer;
mod composer_fold;

pub use confirm::CONFIRM_BEAT_SECS;

use shared::{
    answered_in, editing_key, ensure_dock, has_typed_text_in, initial_focus_for, option_value,
    pick_focus_in, place_for, place_in, problem_in, resting_option_in,
};

pub use composer_fold::{
    ActiveForm, Effect, Event, FoldPhase, HeaderPointer, InputModality, State, step,
};

/// Newly arrived questions ignore submit keys (`Enter`, `⌘↵` / `Ctrl+↵`, and single-choice `1–9`
/// picks that advance after the [`CONFIRM_BEAT_SECS`] confirmation beat) for 800 ms unless the
/// user first navigates or clicks inside the dock (`TYPING_PAUSE_MS`,
/// `packages/app/src/session/requests/session-question-dock-classic.tsx:30,395-425`).
pub const ARRIVAL_ENTER_GUARD_SECS: f64 = 0.8;

#[derive(Clone, Debug, Default, PartialEq)]
enum ArrivalGuard {
    #[default]
    Idle,
    Guarding { form: String, until: f64 },
    Ready { form: String },
}

enum ArrivalEvent<'a> {
    Shown { form: &'a str, now: f64 },
    Interacted(&'a str),
    SubmitKey { form: &'a str, now: f64 },
    Hidden,
    Forget(&'a str),
}

impl ArrivalGuard {
    fn step(&mut self, event: ArrivalEvent<'_>) -> bool {
        match event {
            ArrivalEvent::Shown { form, now } => {
                match self {
                    Self::Guarding { form: cur, until } if cur == form && now >= *until => *self = Self::Ready { form: form.to_owned() },
                    Self::Guarding { form: cur, .. } | Self::Ready { form: cur } if cur == form => {}
                    _ => *self = Self::Guarding { form: form.to_owned(), until: now + ARRIVAL_ENTER_GUARD_SECS },
                }
                false
            }
            ArrivalEvent::Interacted(form) => {
                *self = Self::Ready { form: form.to_owned() };
                false
            }
            ArrivalEvent::SubmitKey { form, now } => match self {
                Self::Guarding { form: cur, until } if cur == form && now < *until => false,
                _ => {
                    *self = Self::Ready { form: form.to_owned() };
                    true
                }
            },
            ArrivalEvent::Hidden => {
                *self = Self::Idle;
                false
            }
            ArrivalEvent::Forget(form) => {
                if matches!(self, Self::Guarding { form: cur, .. } | Self::Ready { form: cur } if cur == form) {
                    *self = Self::Idle;
                }
                false
            }
        }
    }
}

/// The question's face, composer-integrated (`opencode#66825`).
pub fn face<S: DockHost>(s: &S, p: &crate::palette::Pal) -> Option<Vec<rune::El>> {
    let Some(f) = asking(s) else {
        s.dock()
            .arrival_guard
            .borrow_mut()
            .step(ArrivalEvent::Hidden);
        return None;
    };
    s.dock()
        .arrival_guard
        .borrow_mut()
        .step(ArrivalEvent::Shown {
            form: &f.id,
            now: s.clock(),
        });
    let bound = BoundRequest::capture(s, &f.id, &f.session);
    s.dock().set_rendered(Some(RenderedDock { kind: DockKind::Question, bound: std::rc::Rc::clone(&bound) }));
    Some(composer::face(s, p, &f, bound))
}

/// Where a question waits while another session's question is the active one.
#[derive(Clone, Copy)]
struct Parked {
    tab: usize,
    fold: FoldPhase,
}

/// Active question UI [`State`], tab/highlight cursor, answers by `form/key`, and permission queue.
#[derive(Default)]
pub struct Dock {
    pub state: State,
    pub tab: usize,
    pub focus: usize,
    /// Steps of the other pending questions, by form. Never holds the active form.
    parked: HashMap<String, Parked>,
    pub picks: HashMap<String, Vec<String>>,
    pub typed: HashMap<String, TextEdit>,
    custom: HashSet<String>,
    pub permission: super::permission::QueueState,
    pub(super) permission_sync: RefCell<Option<super::permission::SettledSync>>,
    pub(super) confirm: confirm::ConfirmState,
    arrival_guard: RefCell<ArrivalGuard>,
    rendered: RefCell<Option<RenderedDock>>,
    rendered_region: Cell<Option<u64>>,
    rendered_epoch: Cell<u64>,
}

impl Dock {
    pub fn custom_on(&self, key: &str) -> bool {
        self.custom.contains(key)
    }

    /// Whether `form/field` is marked as the active custom answer without allocating a key.
    #[inline]
    pub(super) fn custom_on_field(&self, form: &str, field: &str) -> bool {
        !self.custom.is_empty()
            && self
                .custom
                .iter()
                .any(|k| k.strip_prefix(form).and_then(|rest| rest.strip_prefix('/')) == Some(field))
    }

    pub fn is_minimized(&self, form: &str) -> bool {
        let fold = self.state.for_form(form).map(|a| a.fold).or_else(|| self.parked.get(form).map(|p| p.fold));
        fold == Some(FoldPhase::Minimized)
    }

    /// Makes `form` the active question at `(tab, focus)`, parking the one it replaces so that
    /// switching back to its session restores its step and fold. No-op when already active.
    fn activate(&mut self, form: &str, (tab, focus): (usize, usize)) {
        if self.state.for_form(form).is_some() {
            return;
        }
        let fold = self.parked.remove(form).map_or_else(FoldPhase::default, |p| p.fold);
        if let State::Active(prev) = &self.state {
            let fold = if prev.fold == FoldPhase::Minimized { FoldPhase::Minimized } else { FoldPhase::default() };
            // The first step, unfolded, is where an unknown form opens anyway.
            if self.tab > 0 || fold == FoldPhase::Minimized {
                self.parked.insert(prev.form.clone(), Parked { tab: self.tab, fold });
            }
        }
        (self.tab, self.focus) = (tab, focus);
        step(&mut self.state, Event::Ensure { form, focus, fold });
    }

    /// Whether a single-select confirmation beat timer is currently armed.
    #[inline]
    pub fn confirm_armed(&self) -> bool {
        self.confirm.is_armed()
    }

    pub(crate) fn set_rendered(&self, next: Option<RenderedDock>) {
        if self.rendered.borrow().as_ref() != next.as_ref() {
            *self.rendered.borrow_mut() = next;
        }
    }

    pub(crate) fn rendered_for(&self, kind: DockKind) -> Option<std::rc::Rc<BoundRequest>> {
        self.rendered.borrow().as_ref().filter(|r| r.kind == kind).map(|r| std::rc::Rc::clone(&r.bound))
    }

    /// Clears the rendered dock record without mutating the enclosing slot's tracked version.
    pub fn clear_rendered(&self) {
        self.rendered_region.set(None);
        if self.rendered.borrow().is_some() {
            *self.rendered.borrow_mut() = None;
        }
    }

    /// Forces a cached dock region to rebuild when this window's rendered dock no longer matches
    /// `region` (e.g. after visiting Home/Draft/Settings or another tab's dock), and clears the
    /// record immediately when no dock should be shown.
    pub fn prepare_region(&self, region: Option<u64>) -> u64 {
        match region {
            Some(r) => {
                if self.rendered_region.get() != Some(r) {
                    self.rendered_epoch.set(self.rendered_epoch.get().wrapping_add(1));
                }
                self.rendered_epoch.get()
            }
            None => {
                self.clear_rendered();
                0
            }
        }
    }

    /// Records that the dock region closure for `region` just built its current face.
    pub fn mark_region_built(&self, region: Option<u64>) {
        self.rendered_region.set(region);
    }

    pub(super) fn note_interacted(&self, form: &str) {
        self.arrival_guard.borrow_mut().step(ArrivalEvent::Interacted(form));
    }

    pub(super) fn allow_submit_key(&self, form: &str, now: f64) -> bool {
        self.arrival_guard.borrow_mut().step(ArrivalEvent::SubmitKey { form, now })
    }

    pub fn forget(&mut self, form: &str) {
        let prefix = format!("{form}/");
        self.picks.retain(|k, _| !k.starts_with(&prefix));
        self.typed.retain(|k, _| !k.starts_with(&prefix));
        self.custom.retain(|k| !k.starts_with(&prefix));
        self.parked.remove(form);
        step(&mut self.state, Event::Forget(form));
        confirm::step(&mut self.confirm, confirm::ConfirmEvent::Forget(form));
        self.arrival_guard.get_mut().step(ArrivalEvent::Forget(form));
        if self.rendered.get_mut().as_ref().is_some_and(|r| r.bound.id == form) {
            *self.rendered.get_mut() = None;
            *self.rendered_region.get_mut() = None;
        }
        if matches!(&self.permission, super::permission::QueueState::Showing { request_id, .. } if request_id == form) {
            super::permission::step(&mut self.permission, super::permission::QueueEvent::Clear);
            *self.permission_sync.get_mut() = None;
        }
    }

    /// The live answer, borrowing the pending field's id. Avoid formatting a
    /// form/field key (or copying the form) on every microphone poll.
    pub fn focused_field<'a>(&self, form: &str, fields: &'a [Field]) -> Option<&'a str> {
        let active = self.state.for_form(form)?;
        if active.fold == FoldPhase::Minimized {
            return None;
        }
        let field = fields.get(self.tab)?.key.as_str();
        self.typed.iter().any(|(key, edit)| {
            edit.focused && key.strip_prefix(form).and_then(|k| k.strip_prefix('/')) == Some(field)
        }).then_some(field)
    }

    pub fn typed_mut(&mut self, form: &str, key: &str) -> &mut TextEdit {
        self.typed.entry(format!("{form}/{key}")).or_insert_with(|| TextEdit::new(""))
    }

    pub fn answer(&self, id: &str, fields: &[Field]) -> Option<Value> {
        let mut answer = serde_json::Map::new();
        for f in fields {
            let k = format!("{id}/{}", f.key);
            let typed = self.typed.get(&k).filter(|_| self.custom_on(&k)).map(|t| t.text.trim().to_owned()).filter(|t| !t.is_empty());
            let picks = self.picks.get(&k).cloned().unwrap_or_default();
            let v = match f.kind {
                FieldKind::Multi => {
                    let mut all = picks;
                    all.extend(typed);
                    (!all.is_empty()).then(|| Value::from(all))
                }
                FieldKind::Boolean => picks.first().map(|v| Value::Bool(v == "true")),
                FieldKind::Number => typed.and_then(|t| t.parse::<f64>().ok()).map(Value::from),
                FieldKind::Text => typed.or_else(|| picks.first().cloned()).map(Value::from),
            };
            match v {
                Some(v) => {
                    answer.insert(f.key.clone(), v);
                }
                None if f.required || fields.len() == 1 => return None,
                None => {}
            }
        }
        Some(Value::Object(answer))
    }
}

/// Treats an unselected `"timeline"` without a system screen reader as unfocused background so
/// question-dock keyboard handling and morph focus handoff match an empty-space click.
pub(in crate::dock) fn effective_focus(tx: &Tx) -> Option<&str> {
    match tx.focused() {
        Some("timeline")
            if !tx.system_screen_reader()
                && tx.text_selection().is_none()
                && tx.virtual_document_selection().is_none() =>
        {
            None
        }
        other => other,
    }
}

/// Intentional divergence from official (where `onKeyDown` is scoped to the dock DOM node): Rune's
/// `question_key` runs window-wide (`keys.rs:27`), so widgets outside the dock keep their own keys.
pub(super) fn focus_in_dock(focused: Option<&str>) -> bool {
    focused.is_none_or(|k| k.starts_with("q-") || k.starts_with("question"))
}

pub(super) fn focus_in_options(focused: Option<&str>) -> bool {
    matches!(focused, None | Some("q-custom" | "q-custom-mark")) || focused.is_some_and(|k| k.starts_with("q-opt-") || k.starts_with("q-options-"))
}

/// Element key taking focus when the dock opens (`land()`, `session-question-dock-classic.tsx:299-305`).
#[inline]
pub fn initial_focus<S: DockHost>(s: &S) -> String { initial_focus_ops(s) }

/// `question-custom-input` (`question-prompt.css:398-409`, `question-prompt-experimental.css`): 6 lines max.
pub(super) const FIELD_MAX_LINES: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enter {
    Submit,
    Select,
}

/// Desktop's `questionEnter` (`question-keys.ts:29-37`).
pub fn enter(ev: &KeyEvent) -> Option<Enter> {
    let m = ev.mods;
    if ev.key != Key::Enter || m.alt {
        return None;
    }
    if m.cmd || m.ctrl {
        return Some(Enter::Submit);
    }
    Some(if m.shift { Enter::Select } else { Enter::Submit })
}

/// `questionSubmitShortcuts` (`question-submit.ts:4-8`).
pub(super) fn submit_keys() -> Vec<String> {
    vec!["⏎".to_owned()]
}

pub fn rows(f: &Field) -> Vec<(String, String, String)> {
    if f.kind == FieldKind::Boolean {
        return vec![
            ("true".into(), opencode_i18n::t!("provider.connect.form.yes").into(), String::new()),
            ("false".into(), opencode_i18n::t!("provider.connect.form.no").into(), String::new()),
        ];
    }
    f.options.iter().map(|o| (o.value.clone(), if o.label.is_empty() { o.value.clone() } else { o.label.clone() }, o.description.clone())).collect()
}

pub(super) fn row_count(f: &Field) -> usize {
    if f.kind == FieldKind::Boolean {
        2
    } else {
        f.options.len()
    }
}

pub fn has_custom(f: &Field) -> bool {
    f.kind != FieldKind::Boolean && (f.custom || f.options.is_empty())
}

pub(super) fn field_prompt(f: &Field) -> &str {
    if f.description.is_empty() { &f.title } else { &f.description }
}

/// `questionProblem` (`packages/app/src/session/requests/question-machine.ts:21-25`, `opencode#67999`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Problem {
    Required,
    Min(usize),
    Max(usize),
}

pub(super) fn problem<S: DockHost>(s: &S, f: &Form, tab: usize) -> Option<Problem> { problem_in(s.dock(), f, tab) }

pub struct Form {
    pub id: String,
    pub session: String,
    pub fields: Vec<Field>,
}

impl Form {
    pub(super) fn key(&self, tab: usize) -> String {
        format!("{}/{}", self.id, self.fields[tab].key)
    }
    pub(super) fn multi(&self, tab: usize) -> bool {
        self.fields[tab].kind == FieldKind::Multi
    }
    pub(super) fn last(&self, tab: usize) -> bool {
        tab + 1 >= self.fields.len()
    }
}

#[inline(never)]
pub(super) fn with_asking_ops(s: &dyn ops::DockOps, f: &mut dyn FnMut(&str, &str, &[Field])) {
    let Some(active) = s.active_session_id() else { return };
    let (mut is_child, mut called) = (None, false);
    s.visit_dock_pending(active, &mut |p| {
        if let Pending::Form { id, session, fields, .. } = p
            && !fields.is_empty()
            && (!*is_child.get_or_insert_with(|| s.dock_parent(active).is_some())
                || ops::perm_under(s, session, active))
        {
            if !called {
                called = true;
                f(id, session, fields);
            }
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
}

#[inline(never)]
pub(super) fn initial_focus_ops(s: &dyn ops::DockOps) -> String {
    let mut out = None;
    with_asking_ops(s, &mut |id, _, fields| {
        out = Some(if s.dock().is_minimized(id) { "q-minimize".to_owned() } else { initial_focus_for(s.dock(), id, fields) });
    });
    out.unwrap_or_else(|| "q-opt-0".to_owned())
}

#[inline]
pub(super) fn with_asking<S: DockHost, R>(s: &S, f: impl FnOnce(&str, &str, &[Field]) -> R) -> Option<R> {
    let (mut f, mut out) = (Some(f), None);
    with_asking_ops(s, &mut |id, session, fields| { if let Some(f) = f.take() { out = Some(f(id, session, fields)); } });
    out
}

#[inline(never)]
pub(super) fn asking_ops(s: &dyn ops::DockOps) -> Option<Form> {
    let mut out = None;
    with_asking_ops(s, &mut |id, session, fields| {
        out = Some(Form { id: id.to_owned(), session: session.to_owned(), fields: fields.to_vec() });
    });
    out
}

#[inline]
pub fn asking<S: DockHost>(s: &S) -> Option<Form> { asking_ops(s) }

#[inline(never)]
fn asking_matches_ops(s: &dyn ops::DockOps, bound: &BoundRequest) -> bool {
    if !ops::bound_matches_context(bound, s) { return false; }
    let mut matched = false;
    with_asking_ops(s, &mut |id, session, _| matched = id == bound.id && session == bound.session);
    matched
}

#[inline]
pub(super) fn asking_matches<S: DockHost>(s: &S, bound: &BoundRequest) -> bool { asking_matches_ops(s, bound) }

#[inline(never)]
pub(super) fn asking_for_ops(s: &dyn ops::DockOps, bound: &BoundRequest) -> Option<Form> {
    if !ops::bound_matches_context(bound, s) { return None; }
    let mut out = None;
    with_asking_ops(s, &mut |id, session, fields| {
        if id == bound.id && session == bound.session {
            out = Some(Form { id: id.to_owned(), session: session.to_owned(), fields: fields.to_vec() });
        }
    });
    out
}

#[inline]
pub(super) fn asking_for<S: DockHost>(s: &S, bound: &BoundRequest) -> Option<Form> { asking_for_ops(s, bound) }

#[inline(never)]
pub(super) fn id_ops(s: &dyn ops::DockOps) -> Option<String> {
    let mut out = None;
    with_asking_ops(s, &mut |id, _, _| out = Some(id.to_owned()));
    out
}

#[inline]
pub fn id<S: DockHost>(s: &S) -> Option<String> { id_ops(s) }

#[inline(never)]
pub(super) fn has_asking_ops(s: &dyn ops::DockOps) -> bool {
    let mut found = false;
    with_asking_ops(s, &mut |_, _, _| found = true);
    found
}

pub(super) fn place<S: DockHost>(s: &S, f: &Form) -> (usize, usize) { place_in(s.dock(), f) }

pub(super) fn dock<'a, S: DockHost>(s: &'a mut S, f: &Form) -> &'a mut Dock { ensure_dock(s.dock_mut(), f) }

pub(super) fn busy<S: DockHost>(s: &S, f: &Form) -> bool { s.dock_busy(&f.id) }

pub(super) fn editing<S: DockHost>(s: &S, f: &Form, tab: usize) -> bool { editing_key(s.dock(), &f.id, &f.fields[tab].key) }

#[inline]
pub(super) fn ensure_dock_mut<'a>(d: &'a mut Dock, f: &Form) -> &'a mut Dock { ensure_dock(d, f) }
#[inline]
pub(super) fn place_dock(d: &Dock, f: &Form) -> (usize, usize) { place_in(d, f) }
#[inline]
pub(super) fn place_for_dock(d: &Dock, form_id: &str, fields: &[Field]) -> (usize, usize) { place_for(d, form_id, fields) }
#[inline]
pub(super) fn editing_key_dock(d: &Dock, form_id: &str, field_key: &str) -> bool { editing_key(d, form_id, field_key) }
#[inline]
pub(super) fn has_typed_text_dock(d: &Dock, f: &Form, tab: usize, trimmed: bool) -> bool { has_typed_text_in(d, f, tab, trimmed) }
#[inline]
pub(super) fn resting_option_dock(d: &Dock, f: &Form, tab: usize) -> usize { resting_option_in(d, f, tab) }
#[inline]
pub(super) fn pick_focus_dock(d: &Dock, f: &Form, tab: usize) -> usize { pick_focus_in(d, f, tab) }
#[inline]
pub(super) fn option_value_dock(f: &Form, tab: usize, i: usize) -> Option<String> { option_value(f, tab, i) }
#[inline]
pub(super) fn land_dock(s: &mut dyn ops::DockOps, f: &Form, tab: usize, tx: &mut Tx) { composer::land_ops(s, f, tab, tx); }
#[inline]
pub(super) fn set_modality_host<S: DockHost>(s: &mut S, f: &Form, m: InputModality) { shared::set_modality(s, f, m); }

#[inline(never)]
fn takes_text_ops(s: &dyn ops::DockOps) -> bool {
    let mut out = false;
    with_asking_ops(s, &mut |id, _, fields| {
        let d = s.dock();
        let (tab, _) = place_for(d, id, fields);
        out = editing_key(d, id, &fields[tab].key);
    });
    out
}

#[inline]
pub fn takes_text<S: DockHost>(s: &S) -> bool { takes_text_ops(s) }

fn active_input_ops(s: &dyn ops::DockOps) -> Option<(Form, usize)> {
    let f = asking_ops(s)?;
    s.dock().focused_field(&f.id, &f.fields)?;
    (!s.dock_busy(&f.id)).then_some((f, s.dock().tab))
}

#[inline(never)]
fn can_insert_text_ops(s: &dyn ops::DockOps) -> bool {
    let mut out = false;
    with_asking_ops(s, &mut |id, _, fields| out = s.dock().focused_field(id, fields).is_some() && !s.dock_busy(id));
    out
}

#[inline]
pub fn can_insert_text<S: DockHost>(s: &S) -> bool { can_insert_text_ops(s) }

#[inline(never)]
fn active_input_mut_ops(s: &mut dyn ops::DockOps) -> Option<&mut TextEdit> {
    let (f, tab) = active_input_ops(s)?;
    Some(prepare_input_in(s.dock_mut(), &f, tab))
}

/// Focused custom-answer field marked active for external insertion (`packages/app/src/session/requests/question-machine.ts:204-209`).
#[inline]
pub fn active_input_mut<S: DockHost>(s: &mut S) -> Option<&mut TextEdit> { active_input_mut_ops(s) }

#[inline(never)]
fn answer_input_mut_ops<'a>(s: &'a mut dyn ops::DockOps, form: &str, field: &str) -> Option<&'a mut TextEdit> {
    let f = asking_ops(s)?;
    if f.id != form || s.dock_busy(&f.id) { return None; }
    let tab = f.fields.iter().position(|item| item.key == field && has_custom(item))?;
    Some(prepare_input_in(s.dock_mut(), &f, tab))
}

/// Finish a delayed insertion into the original answer, even after the user changed tabs.
#[inline]
pub fn answer_input_mut<'a, S: DockHost>(s: &'a mut S, form: &str, field: &str) -> Option<&'a mut TextEdit> { answer_input_mut_ops(s, form, field) }

#[inline(never)]
fn prepare_input_in<'a>(d: &'a mut Dock, f: &Form, tab: usize) -> &'a mut TextEdit {
    let k = f.key(tab);
    let clear_kept = !d.custom_on(&k) && has_typed_text_in(d, f, tab, false);
    let focused = d.focused_field(&f.id, &f.fields) == Some(f.fields[tab].key.as_str());
    if clear_kept {
        let e = d.typed_mut(&f.id, &f.fields[tab].key);
        *e = TextEdit::new("");
        e.focused = focused;
    }
    if focused { mark_custom_active(d, &k, f.multi(tab)); } else { mark_custom(d, &k, f.multi(tab)); }
    d.typed_mut(&f.id, &f.fields[tab].key)
}

pub(super) fn mark_custom_active(d: &mut Dock, k: &str, multi: bool) {
    step(&mut d.state, Event::ActiveOption(None));
    mark_custom(d, k, multi);
}

fn mark_custom(d: &mut Dock, k: &str, multi: bool) {
    d.custom.insert(k.to_owned());
    if !multi {
        d.picks.remove(k);
    }
}

#[inline]
pub(super) fn activate_kept_draft<S: DockHost>(s: &mut S, f: &Form, tab: usize) { ops::question_activate_kept_draft(s, f, tab); }

pub(super) fn back(ev: &KeyEvent, tx: &Tx) -> bool {
    let m = ev.mods;
    if tx.key_platform() == KeyPlatform::Mac {
        matches!(ev.key, Key::Command('[')) && !m.ctrl && !m.alt
    } else {
        ev.key == Key::Left && m.alt && !m.ctrl && !m.cmd
    }
}

pub(super) fn advance(ev: &KeyEvent) -> bool {
    ev.key == Key::Enter && (ev.mods.cmd || ev.mods.ctrl) && !ev.mods.alt
}

pub(super) fn is_busy_key(ev: &KeyEvent, tx: &Tx) -> bool {
    ev.key == Key::Escape || back(ev, tx) || advance(ev)
}

pub(super) fn digit_option(ev: &KeyEvent) -> Option<usize> {
    match &ev.key {
        Key::Text(t) if t.chars().count() == 1 => t.chars().next().and_then(|c| c.to_digit(10)).filter(|&d| d >= 1).map(|d| d as usize - 1),
        _ => None,
    }
}

#[inline]
pub fn type_text<S: DockHost>(s: &mut S, text: &str) { ops::question_type_text(s, text); }

#[inline]
pub fn go_last<S: DockHost>(s: &mut S) { ops::question_go_last(s); }

#[inline]
pub fn leave_field<S: DockHost>(s: &mut S) { ops::question_leave_field(s); }

pub(super) fn answered<S: DockHost>(s: &S, f: &Form, tab: usize) -> bool { answered_in(s.dock(), f, tab) }

#[inline(never)]
fn commit_typing_in(d: &mut Dock, f: &Form, tab: usize) {
    let k = f.key(tab);
    if d.typed.get_mut(&k).is_some_and(|t| t.finish_composition() && !t.text.is_empty()) {
        mark_custom_active(ensure_dock(d, f), &k, f.multi(tab));
    }
}

#[inline(never)]
pub(super) fn blur_typing_in(d: &mut Dock, f: &Form, tab: usize) {
    if let Some(t) = d.typed.get_mut(&f.key(tab)) {
        t.cancel_composition();
        t.focused = false;
    }
}

#[inline(never)]
pub(super) fn stop_typing_in(d: &mut Dock, f: &Form, tab: usize) {
    commit_typing_in(d, f, tab);
    if let Some(t) = d.typed.get_mut(&f.key(tab)) { t.focused = false; }
}

pub(super) fn stop_typing<S: DockHost>(s: &mut S, f: &Form, tab: usize) { stop_typing_in(s.dock_mut(), f, tab); }

#[inline(never)]
pub(super) fn select_in(d: &mut Dock, f: &Form, tab: usize, value: String, clear_typed: bool) {
    let k = f.key(tab);
    if f.multi(tab) {
        stop_typing_in(d, f, tab);
        let picks = ensure_dock(d, f).picks.entry(k).or_default();
        match picks.iter().position(|v| *v == value) {
            Some(at) => { picks.remove(at); }
            None => picks.push(value),
        }
    } else {
        blur_typing_in(d, f, tab);
        let d = ensure_dock(d, f);
        d.picks.insert(k.clone(), vec![value]);
        d.custom.remove(&k);
        if clear_typed { d.typed.remove(&k); }
    }
}

#[inline]
pub(super) fn select<S: DockHost>(s: &mut S, f: &Form, tab: usize, i: usize) { ops::question_select(s, f, tab, i); }

/// Switches questions on `docks.morph` (`session-question-dock-classic.tsx`, `opencode#68559`).
#[inline]
pub(super) fn jump<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) { ops::question_jump(s, f, tab, tx); }

pub(super) enum NextStep {
    Done { instant: bool },
    Jump { target: usize, instant: bool },
    Submit,
}

#[inline(never)]
pub(super) fn decide_next_in(d: &mut Dock, f: &Form) -> NextStep {
    let (tab, _) = place_in(d, f);
    commit_typing_in(d, f, tab);
    if problem_in(d, f, tab).is_some() {
        step(&mut ensure_dock(d, f).state, Event::Checked(Some(tab)));
        return NextStep::Done { instant: true };
    }
    if !f.last(tab) {
        step(&mut ensure_dock(d, f).state, Event::Checked(None));
        return NextStep::Jump { target: tab + 1, instant: false };
    }
    if let Some(bad) = (0..f.fields.len()).find(|&t| problem_in(d, f, t).is_some()) {
        step(&mut ensure_dock(d, f).state, Event::Checked(Some(bad)));
        return if bad != tab { NextStep::Jump { target: bad, instant: true } } else { NextStep::Done { instant: true } };
    }
    step(&mut ensure_dock(d, f).state, Event::Checked(None));
    stop_typing_in(d, f, tab);
    NextStep::Submit
}

/// Advances or validates/submits (`session-question-dock-classic.tsx:677-700`, `opencode#67999`).
#[inline]
pub(super) fn next<S: DockHost>(s: &mut S, f: &Form, tx: &mut Tx) { ops::question_next(s, f, tx); }

#[inline]
pub(super) fn dismiss<S: DockHost>(s: &mut S, f: &Form, tx: &mut Tx) { ops::question_dismiss(s, f, tx); }

#[inline]
pub fn key<S: DockHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool { composer::key(s, ev, tx) }

/// Advances or submits a single-select pick once its confirmation beat elapses. Embedders that
/// draw [`face`] and route keys through [`key`] should call this each tick so a pending beat can
/// advance.
#[inline]
pub fn poll<S: DockHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool { ops::question_poll_confirm(s, now, tx) }

#[inline(never)]
pub(super) fn insert_typed_newline_in(d: &mut Dock, f: &Form, tab: usize) {
    let (k, multi) = (f.key(tab), f.multi(tab));
    let d = ensure_dock(d, f);
    d.typed.entry(k.clone()).or_insert_with(|| TextEdit::new("")).insert("\n");
    mark_custom_active(d, &k, multi);
}
