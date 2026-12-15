//! The question dock: Desktop's `session-question-dock.tsx` and `question-keys.ts`. When the
//! open session waits on a question, the composer's surface morphs into it (`ComposerMorph`,
//! `spring-height.tsx`) on `docks.morph` (`dock::knobs`) and morphs back once answered or
//! dismissed with the composer draft intact.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use opencode_kit::model::{Field, FieldKind, Pending};
use rune::{Key, KeyEvent, TextEdit, Tx};
use serde_json::Value;

use super::{DockHost, knobs, morph};

mod bytes;
mod classic;
mod composer;
mod composer_fold;

pub use composer_fold::{
    ActiveForm, Effect, Event, FoldPhase, HeaderPointer, InputModality, State, step,
};

const MAC: bool = cfg!(target_os = "macos");

/// Newly arrived questions ignore submit keys (`Enter`, `⌘↵` / `Ctrl+↵`, and single-choice `1–9`
/// auto-submit in composer mode) for 800 ms unless the user first navigates or clicks inside the
/// dock (`TYPING_PAUSE_MS`, `packages/app/src/session/requests/session-question-dock-classic.tsx:30,395-425`).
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

/// Whether the dock is Classic rather than the composer-integrated UI (`general.questionComposer`, `opencode#66825`).
pub fn classic<S: DockHost>(s: &S) -> bool {
    !s.dock_question_composer()
}

/// The question's face, Classic or composer-integrated (`opencode#66825`).
pub fn face<S: DockHost>(s: &S, p: &crate::palette::Pal) -> Option<Vec<rune::El>> {
    match asking(s) {
        Some(f) => {
            s.dock().arrival_guard.borrow_mut().step(ArrivalEvent::Shown { form: &f.id, now: s.clock() });
        }
        None => {
            s.dock().arrival_guard.borrow_mut().step(ArrivalEvent::Hidden);
            return None;
        }
    }
    if classic(s) { classic::face(s, p) } else { composer::face(s, p) }
}

/// Active question UI [`State`], tab/highlight cursor, answers by `form/key`, permission queue, and secret drafts.
#[derive(Default)]
pub struct Dock {
    pub state: State,
    pub tab: usize,
    pub focus: usize,
    pub picks: HashMap<String, Vec<String>>,
    pub typed: HashMap<String, TextEdit>,
    custom: HashSet<String>,
    pub permission: super::permission::QueueState,
    pub(super) permission_sync: RefCell<Option<super::permission::SettledSync>>,
    arrival_guard: RefCell<ArrivalGuard>,
    pub secret: super::secret::State,
}

impl Dock {
    pub fn custom_on(&self, key: &str) -> bool {
        self.custom.contains(key)
    }

    pub fn is_minimized(&self, form: &str) -> bool {
        self.state.for_form(form).is_some_and(|a| a.fold == FoldPhase::Minimized)
    }

    pub(super) fn is_keyboard(&self, form: &str) -> bool {
        self.state.for_form(form).is_some_and(|a| a.modality == InputModality::Keyboard)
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
        step(&mut self.state, Event::Forget(form));
        self.arrival_guard.get_mut().step(ArrivalEvent::Forget(form));
        if matches!(&self.permission, super::permission::QueueState::Showing { request_id, .. } if request_id == form) {
            super::permission::step(&mut self.permission, super::permission::QueueEvent::Clear);
            *self.permission_sync.get_mut() = None;
        }
        self.secret.forget(form);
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

/// Intentional divergence from official (where `onKeyDown` is scoped to the dock DOM node): Rune's
/// `question_key` runs window-wide (`keys.rs:27`), so widgets outside the dock keep their own keys.
pub(super) fn focus_in_dock(focused: Option<&str>) -> bool {
    focused.is_none_or(|k| k.starts_with("q-") || k.starts_with("question"))
}

pub(super) fn focus_in_options(focused: Option<&str>) -> bool {
    matches!(focused, None | Some("q-custom" | "q-custom-mark")) || focused.is_some_and(|k| k.starts_with("q-opt-") || k.starts_with("q-options-"))
}

#[inline(never)]
fn initial_focus_in(d: &Dock, f: &Form, is_classic: bool) -> String {
    let (tab, _) = place_in(d, f);
    let n = rows(&f.fields[tab]).len();
    if is_classic {
        if n > 0 { "q-opt-0".to_owned() } else { "q-input".to_owned() }
    } else if n == 0 || (d.custom_on(&f.key(tab)) && has_typed_text_in(d, f, tab, false)) {
        "q-input".to_owned()
    } else {
        format!("q-options-{tab}")
    }
}

/// Element key taking focus when the dock opens (`land()`, `session-question-dock-classic.tsx:299-305`).
pub fn initial_focus<S: DockHost>(s: &S) -> String {
    let Some(f) = asking(s) else { return "q-opt-0".to_owned() };
    if s.dock().is_minimized(&f.id) { return "q-minimize".to_owned(); }
    initial_focus_in(s.dock(), &f, classic(s))
}

pub(super) fn focused_option(focused: Option<&str>, n: usize, has_custom: bool) -> Option<usize> {
    match focused {
        Some("q-custom" | "q-custom-mark") if has_custom => Some(n),
        Some(k) => k.strip_prefix("q-opt-").and_then(|s| s.parse().ok()).filter(|&i| i < n),
        None => None,
    }
}

/// `question-custom-input` (`question-prompt.css:398-409`, `question-prompt-experimental.css`): 6 lines max.
pub(super) const FIELD_MAX_LINES: f32 = 6.0;

/// `QuestionSubmitKey` (`question-keys.ts:24`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubmitKey {
    #[default]
    Enter,
    ModEnter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enter {
    Submit,
    Select,
}

/// Desktop's `questionEnter` (`question-keys.ts:29-37`).
pub fn enter(ev: &KeyEvent, submit: SubmitKey) -> Option<Enter> {
    let m = ev.mods;
    if ev.key != Key::Enter || m.alt {
        return None;
    }
    if m.cmd || m.ctrl {
        return Some(Enter::Submit);
    }
    Some(if submit == SubmitKey::ModEnter || m.shift { Enter::Select } else { Enter::Submit })
}

/// `questionSubmitShortcuts` (`question-submit.ts:4-8`).
pub(super) fn submit_keys(submit: SubmitKey) -> Vec<String> {
    match submit {
        SubmitKey::Enter => vec!["⏎".to_owned()],
        SubmitKey::ModEnter if MAC => vec!["⌘".to_owned(), "⏎".to_owned()],
        SubmitKey::ModEnter => vec![opencode_i18n::t!("common.key.ctrl").to_owned(), "⏎".to_owned()],
    }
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

pub fn has_custom(f: &Field) -> bool {
    f.kind != FieldKind::Boolean && (f.custom || f.options.is_empty())
}

pub(super) fn count(f: &Field) -> usize {
    rows(f).len() + usize::from(has_custom(f))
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

#[inline(never)]
fn problem_in(d: &Dock, f: &Form, tab: usize) -> Option<Problem> {
    let field = &f.fields[tab];
    let k = f.key(tab);
    let n = d.picks.get(&k).map_or(0, Vec::len) + usize::from(d.custom_on(&k) && has_typed_text_in(d, f, tab, true));
    if n == 0 {
        return field.required.then(|| match field.min_items {
            Some(min) if min > 1 => Problem::Min(min),
            _ => Problem::Required,
        });
    }
    if let Some(min) = field.min_items && n < min { return Some(Problem::Min(min)); }
    if let Some(max) = field.max_items && n > max { return Some(Problem::Max(max)); }
    None
}

pub(super) fn problem<S: DockHost>(s: &S, f: &Form, tab: usize) -> Option<Problem> { problem_in(s.dock(), f, tab) }

pub struct Form {
    pub id: String,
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

pub fn asking<S: DockHost>(s: &S) -> Option<Form> {
    let active = s.active_session_id()?;
    let is_child = s.dock_parent(active).is_some();
    s.dock_pending(active).into_iter().find_map(|p| match p {
        Pending::Form { id, session, fields, secret: None, .. }
            if !fields.is_empty() && (!is_child || super::permission::under(s, &session, active)) =>
        {
            Some(Form { id, fields })
        }
        _ => None,
    })
}

pub fn id<S: DockHost>(s: &S) -> Option<String> {
    asking(s).map(|f| f.id)
}

#[inline(never)]
pub(super) fn place_in(d: &Dock, f: &Form) -> (usize, usize) {
    match d.state.for_form(&f.id) {
        Some(_) => (d.tab.min(f.fields.len() - 1), d.focus),
        None => (0, pick_focus_in(d, f, 0)),
    }
}

pub(super) fn place<S: DockHost>(s: &S, f: &Form) -> (usize, usize) { place_in(s.dock(), f) }

#[inline(never)]
fn ensure_dock<'a>(d: &'a mut Dock, f: &Form) -> &'a mut Dock {
    if d.state.for_form(&f.id).is_none() {
        let focus = pick_focus_in(d, f, 0);
        (d.tab, d.focus) = (0, focus);
        step(&mut d.state, Event::Ensure { form: &f.id, focus });
    }
    d
}

pub(super) fn dock<'a, S: DockHost>(s: &'a mut S, f: &Form) -> &'a mut Dock { ensure_dock(s.dock_mut(), f) }

#[inline(never)]
fn resting_option_in(d: &Dock, f: &Form, tab: usize) -> usize {
    let picks = d.picks.get(&f.key(tab));
    rows(&f.fields[tab]).iter().position(|(v, ..)| picks.is_some_and(|p| p.contains(v))).unwrap_or(0)
}

/// Resting highlight index when the list takes focus (`session-question-dock-classic.tsx:287-292`).
pub(super) fn resting_option<S: DockHost>(s: &S, f: &Form, tab: usize) -> usize { resting_option_in(s.dock(), f, tab) }

#[inline(never)]
fn pick_focus_in(d: &Dock, f: &Form, tab: usize) -> usize {
    if d.custom_on(&f.key(tab)) && has_custom(&f.fields[tab]) { rows(&f.fields[tab]).len() } else { resting_option_in(d, f, tab) }
}

pub(super) fn pick_focus<S: DockHost>(s: &S, f: &Form, tab: usize) -> usize { pick_focus_in(s.dock(), f, tab) }

pub(super) fn busy<S: DockHost>(s: &S, f: &Form) -> bool { s.dock_busy(&f.id) }

pub(super) fn editing<S: DockHost>(s: &S, f: &Form, tab: usize) -> bool { s.dock().typed.get(&f.key(tab)).is_some_and(|t| t.focused) }

#[inline(never)]
fn has_typed_text_in(d: &Dock, f: &Form, tab: usize, trimmed: bool) -> bool {
    d.typed.get(&f.key(tab)).is_some_and(|t| if trimmed { !t.text.trim().is_empty() } else { !t.text.is_empty() })
}

pub(super) fn has_typed_text<S: DockHost>(s: &S, f: &Form, tab: usize, trimmed: bool) -> bool { has_typed_text_in(s.dock(), f, tab, trimmed) }

pub fn takes_text<S: DockHost>(s: &S) -> bool {
    asking(s).is_some_and(|f| editing(s, &f, place(s, &f).0))
}

fn active_input<S: DockHost>(s: &S) -> Option<(Form, usize)> {
    let f = asking(s)?;
    s.dock().focused_field(&f.id, &f.fields)?;
    (!busy(s, &f)).then_some((f, s.dock().tab))
}

pub fn can_insert_text<S: DockHost>(s: &S) -> bool {
    active_input(s).is_some()
}

/// Focused custom-answer field marked active for external insertion (`packages/app/src/session/requests/question-machine.ts:204-209`).
pub fn active_input_mut<S: DockHost>(s: &mut S) -> Option<&mut TextEdit> {
    let (f, tab) = active_input(s)?;
    Some(prepare_input(s, &f, tab))
}

/// Finish a delayed insertion into the original answer, even after the user changed tabs.
pub fn answer_input_mut<'a, S: DockHost>(s: &'a mut S, form: &str, field: &str) -> Option<&'a mut TextEdit> {
    let f = asking(s)?;
    if f.id != form || busy(s, &f) { return None; }
    let tab = f.fields.iter().position(|item| item.key == field && has_custom(item))?;
    Some(prepare_input(s, &f, tab))
}

#[inline(never)]
fn prepare_input_in<'a>(d: &'a mut Dock, f: &Form, tab: usize, is_classic: bool) -> &'a mut TextEdit {
    let k = f.key(tab);
    let clear_kept = !is_classic && !d.custom_on(&k) && has_typed_text_in(d, f, tab, false);
    let focused = d.focused_field(&f.id, &f.fields) == Some(f.fields[tab].key.as_str());
    if clear_kept {
        let e = d.typed_mut(&f.id, &f.fields[tab].key);
        *e = TextEdit::new("");
        e.focused = focused;
    }
    if focused { mark_custom_active(d, &k, f.multi(tab)); } else { mark_custom(d, &k, f.multi(tab)); }
    d.typed_mut(&f.id, &f.fields[tab].key)
}

fn prepare_input<'a, S: DockHost>(s: &'a mut S, f: &Form, tab: usize) -> &'a mut TextEdit {
    let is_classic = classic(s);
    prepare_input_in(s.dock_mut(), f, tab, is_classic)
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

pub(super) fn activate_kept_draft<S: DockHost>(s: &mut S, f: &Form, tab: usize) {
    let (k, has_text, multi) = (f.key(tab), has_typed_text(s, f, tab, true), f.multi(tab));
    let d = dock(s, f);
    step(&mut d.state, Event::ActiveOption(None));
    if has_text {
        mark_custom_active(d, &k, multi);
    }
}

/// Focuses `q-input` without activating custom until typed (`session-question-dock-classic.tsx:730-735`).
pub(super) fn enter_field<S: DockHost>(s: &mut S, f: &Form, tab: usize) {
    s.composer_edit_mut().focused = false;
    s.dock_mut().typed_mut(&f.id, &f.fields[tab].key).focused = true;
}

pub(super) fn back(ev: &KeyEvent) -> bool {
    let m = ev.mods;
    if MAC { matches!(ev.key, Key::Command('[')) && !m.ctrl && !m.alt } else { ev.key == Key::Left && m.alt && !m.ctrl && !m.cmd }
}

pub(super) fn advance(ev: &KeyEvent) -> bool {
    ev.key == Key::Enter && (ev.mods.cmd || ev.mods.ctrl) && !ev.mods.alt
}

pub(super) fn is_busy_key(ev: &KeyEvent) -> bool {
    ev.key == Key::Escape || back(ev) || advance(ev)
}

pub(super) fn digit_option(ev: &KeyEvent) -> Option<usize> {
    match &ev.key {
        Key::Text(t) if t.chars().count() == 1 => t.chars().next().and_then(|c| c.to_digit(10)).filter(|&d| d >= 1).map(|d| d as usize - 1),
        _ => None,
    }
}

pub(super) fn step_back_or_advance<S: DockHost>(
    s: &mut S,
    f: &Form,
    tab: usize,
    ev: &KeyEvent,
    note_back: bool,
    on_advance: fn(&mut S, &Form, usize, &mut Tx),
    tx: &mut Tx,
) -> bool {
    if back(ev) {
        if note_back {
            s.dock().note_interacted(&f.id);
        }
        step(&mut dock(s, f).state, Event::Modality(InputModality::Keyboard));
        if tab > 0 {
            jump(s, f, tab - 1, tx);
        }
        return true;
    }
    if advance(ev) {
        if s.dock().allow_submit_key(&f.id, s.clock()) {
            step(&mut dock(s, f).state, Event::Modality(InputModality::Keyboard));
            on_advance(s, f, tab, tx);
        }
        return true;
    }
    false
}

pub(super) fn try_submit_key<S: DockHost>(s: &mut S, f: &Form, tx: &mut Tx, run: impl FnOnce(&mut S, &Form, &mut Tx)) {
    if s.dock().allow_submit_key(&f.id, s.clock()) && !tx.key_repeat() {
        step(&mut dock(s, f).state, Event::Modality(InputModality::Keyboard));
        run(s, f, tx);
    }
}

pub(super) fn handle_typed_enter<S: DockHost>(s: &mut S, f: &Form, tab: usize, ev: &KeyEvent, submit: SubmitKey, tx: &mut Tx) -> bool {
    match enter(ev, submit) {
        Some(Enter::Submit) => {
            try_submit_key(s, f, tx, next);
            true
        }
        Some(Enter::Select) if !ev.mods.shift => {
            insert_typed_newline(s, f, tab);
            true
        }
        _ => false,
    }
}

pub fn type_text<S: DockHost>(s: &mut S, text: &str) {
    let Some(f) = asking(s) else { return };
    let (tab, _) = place(s, &f);
    start_typing(s, &f, tab);
    let t = s.dock_mut().typed_mut(&f.id, &f.fields[tab].key);
    *t = TextEdit::new(text);
    t.focused = true;
}

pub fn go_last<S: DockHost>(s: &mut S) {
    let Some(f) = asking(s) else { return };
    let last = f.fields.len() - 1;
    let focus = pick_focus(s, &f, last);
    let d = dock(s, &f);
    (d.tab, d.focus) = (last, focus);
}

pub(super) fn focus_on_morph<S: DockHost>(s: &mut S, from_composer: bool, tx: &mut Tx) {
    let Some(f) = asking(s) else { return };
    if !busy(s, &f) && (from_composer || focus_in_dock(tx.focused()) || tx.focus_within("composer")) {
        let target = initial_focus(s);
        let (tab, _) = place(s, &f);
        let (n, is_classic, minimized) = (rows(&f.fields[tab]).len(), classic(s), dock(s, &f).is_minimized(&f.id));
        if target == "q-input" {
            step(&mut dock(s, &f).state, Event::ActiveOption(None));
            enter_field(s, &f, tab);
        } else if !is_classic && n > 0 && !minimized {
            land_composer_resting(s, &f, tab, n);
        }
        tx.focus_when_shown(target, tx.focus_visible());
    }
}

pub(super) fn land_composer_resting<S: DockHost>(s: &mut S, f: &Form, tab: usize, n: usize) -> usize {
    let rest = resting_option(s, f, tab).min(n - 1);
    let d = dock(s, f);
    d.focus = rest;
    step(&mut d.state, Event::ActiveOption(Some(rest)));
    rest
}

pub fn leave_field<S: DockHost>(s: &mut S) {
    let Some(f) = asking(s) else { return };
    let (tab, _) = place(s, &f);
    blur_typing(s, &f, tab);
    let n = rows(&f.fields[tab]).len();
    if !classic(s) && n > 0 {
        land_composer_resting(s, &f, tab, n);
    } else {
        dock(s, &f).focus = n;
    }
}

#[inline(never)]
fn answered_in(d: &Dock, f: &Form, tab: usize) -> bool {
    let k = f.key(tab);
    d.picks.get(&k).is_some_and(|p| !p.is_empty()) || (d.custom_on(&k) && has_typed_text_in(d, f, tab, true))
}

pub(super) fn answered<S: DockHost>(s: &S, f: &Form, tab: usize) -> bool { answered_in(s.dock(), f, tab) }

#[inline(never)]
fn commit_typing_in(d: &mut Dock, f: &Form, tab: usize) {
    let k = f.key(tab);
    if d.typed.get_mut(&k).is_some_and(|t| t.finish_composition() && !t.text.is_empty()) {
        mark_custom_active(ensure_dock(d, f), &k, f.multi(tab));
    }
}

#[inline(never)]
fn blur_typing_in(d: &mut Dock, f: &Form, tab: usize) {
    if let Some(t) = d.typed.get_mut(&f.key(tab)) {
        t.cancel_composition();
        t.focused = false;
    }
}

pub(super) fn blur_typing<S: DockHost>(s: &mut S, f: &Form, tab: usize) { blur_typing_in(s.dock_mut(), f, tab); }

#[inline(never)]
fn stop_typing_in(d: &mut Dock, f: &Form, tab: usize) {
    commit_typing_in(d, f, tab);
    if let Some(t) = d.typed.get_mut(&f.key(tab)) { t.focused = false; }
}

pub(super) fn stop_typing<S: DockHost>(s: &mut S, f: &Form, tab: usize) { stop_typing_in(s.dock_mut(), f, tab); }

#[inline(never)]
fn option_value(f: &Form, tab: usize, i: usize) -> Option<String> {
    rows(&f.fields[tab]).into_iter().nth(i).map(|(value, ..)| value)
}

#[inline(never)]
fn select_in(d: &mut Dock, f: &Form, tab: usize, value: String, clear_typed: bool) {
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

pub(super) fn select<S: DockHost>(s: &mut S, f: &Form, tab: usize, i: usize) {
    if busy(s, f) { return; }
    let Some(value) = option_value(f, tab, i) else { return };
    let clear_typed = !classic(s) && !f.multi(tab);
    select_in(s.dock_mut(), f, tab, value, clear_typed);
}

pub(super) fn start_typing<S: DockHost>(s: &mut S, f: &Form, tab: usize) {
    if !busy(s, f) {
        let k = f.key(tab);
        let d = dock(s, f);
        d.focus = rows(&f.fields[tab]).len();
        mark_custom_active(d, &k, f.multi(tab));
        enter_field(s, f, tab);
    }
}

pub(super) fn toggle_custom<S: DockHost>(s: &mut S, f: &Form, tab: usize) {
    if busy(s, f) {
        return;
    }
    let k = f.key(tab);
    if !f.multi(tab) || !s.dock().custom_on(&k) {
        return start_typing(s, f, tab);
    }
    blur_typing(s, f, tab);
    let d = dock(s, f);
    d.custom.remove(&k);
    d.focus = rows(&f.fields[tab]).len();
}

/// Switches questions on `docks.morph` (`session-question-dock-classic.tsx`, `opencode#68559`).
pub(super) fn jump<S: DockHost>(s: &mut S, f: &Form, tab: usize, tx: &mut Tx) {
    let (from, _) = place(s, f);
    if tab == from || tab >= f.fields.len() || busy(s, f) {
        return;
    }
    stop_typing(s, f, from);
    let (focus, minimized) = (pick_focus(s, f, tab), s.dock().is_minimized(&f.id));
    let d = dock(s, f);
    (d.tab, d.focus) = (tab, focus);
    step(&mut d.state, Event::ActiveOption(Some(focus)));
    tx.animated();
    tx.motion_curve(knobs::morph(s.knobs()));
    tx.follow_edge();
    if !minimized {
        if classic(s) { classic::land(s, f, tab, tx) } else { composer::land(s, f, tab, tx) }
    }
}

enum NextStep {
    Done { instant: bool },
    Jump { target: usize, instant: bool },
    Submit,
}

#[inline(never)]
fn decide_next_in(d: &mut Dock, f: &Form, is_classic: bool) -> NextStep {
    let (tab, _) = place_in(d, f);
    commit_typing_in(d, f, tab);
    if !is_classic {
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
    } else if !f.last(tab) {
        return NextStep::Jump { target: tab + 1, instant: false };
    } else if d.answer(&f.id, &f.fields).is_none() {
        if let Some(t) = (0..f.fields.len()).find(|&t| !answered_in(d, f, t) && (f.fields[t].required || f.fields.len() == 1)) && t != tab {
            return NextStep::Jump { target: t, instant: false };
        }
        return NextStep::Done { instant: false };
    }
    stop_typing_in(d, f, tab);
    NextStep::Submit
}

/// Advances or validates/submits (`session-question-dock-classic.tsx:677-700`, `opencode#67999`).
pub(super) fn next<S: DockHost>(s: &mut S, f: &Form, tx: &mut Tx) {
    let is_classic = classic(s);
    match decide_next_in(s.dock_mut(), f, is_classic) {
        NextStep::Done { instant } => if instant { tx.instant(); },
        NextStep::Jump { target, instant } => {
            jump(s, f, target, tx);
            if instant { tx.instant(); }
        }
        NextStep::Submit => {
            s.dock_submit_form(&f.id);
            if !s.dock_waiting(&f.id) { morph(s, tx); }
        }
    }
}

pub(super) fn dismiss<S: DockHost>(s: &mut S, f: &Form, tx: &mut Tx) {
    s.dock_dismiss_form(&f.id);
    if !s.dock_waiting(&f.id) {
        morph(s, tx);
    }
}

pub fn key<S: DockHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if classic(s) { classic::key(s, ev, tx) } else { composer::key(s, ev, tx) }
}

#[inline(never)]
fn insert_typed_newline_in(d: &mut Dock, f: &Form, tab: usize) {
    let (k, multi) = (f.key(tab), f.multi(tab));
    let d = ensure_dock(d, f);
    d.typed.entry(k.clone()).or_insert_with(|| TextEdit::new("")).insert("\n");
    mark_custom_active(d, &k, multi);
}

pub(super) fn insert_typed_newline<S: DockHost>(s: &mut S, f: &Form, tab: usize) { insert_typed_newline_in(s.dock_mut(), f, tab); }
