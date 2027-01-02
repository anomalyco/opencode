//! Explicit question-dock UI state machine ([`State`], [`Event`], [`Effect`], [`step`]) and
//! composer-mode question header / fold controls (`session-question-dock-classic.tsx`,
//! `question-answer-composer.css:283-412`, `opencode#68559`).

use std::f32::consts::PI;

use rune::machine::Effects;
use rune::{Anim, Curve, Easing, El, Spring, Tx, col, el, icon, row};
use rune_theme_opencode::icons as ic;
use rustc_hash::FxHashMap;

use super::shared::{
    COMPOSER_HEADER_CHROME, FOLD, MIN_PROMPT_W, ProgressMode, dock_narrower_than, header_icon_btn,
    progress, progress_w, use_compact_progress,
};
use super::*;
use crate::focus::FocusExt;
use crate::palette::Pal;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputModality {
    #[default]
    Pointer,
    Keyboard,
}

impl InputModality {
    pub(super) fn from_visible(visible: bool) -> Self {
        if visible { Self::Keyboard } else { Self::Pointer }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeaderPointer {
    #[default]
    Outside,
    Header,
    Actions { in_header: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldPhase {
    Open { fold_key_focused: bool },
    Minimized,
}

impl Default for FoldPhase {
    fn default() -> Self {
        Self::Open { fold_key_focused: false }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveForm {
    pub tab: usize,
    pub focus: usize,
    pub fold: FoldPhase,
    pub modality: InputModality,
    pub active_option: Option<usize>,
    pub header_pointer: HeaderPointer,
    pub checked: Option<usize>,
}

/// Per-form UI state machine for pending question forms in [`Dock`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    forms: FxHashMap<String, ActiveForm>,
}

impl State {
    pub fn for_form(&self, id: &str) -> Option<&ActiveForm> {
        self.forms.get(id)
    }

    pub(super) fn forms(&self) -> &FxHashMap<String, ActiveForm> {
        &self.forms
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Ensure { focus: usize },
    Forget,
    Place { tab: usize, focus: usize },
    Focus(usize),
    Modality(InputModality),
    ActiveOption(Option<usize>),
    Highlight { option: usize, modality: InputModality },
    Checked(Option<usize>),
    Fold { minimized: bool },
    HeaderHovered(bool),
    ActionsHovered(bool),
    FoldKeyFocus(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Instant,
    MorphFold,
    FocusMinimize(bool),
    LandOpen,
}

/// Pure transition function for a form's entry in [`State`].
pub fn step(state: &mut State, form: &str, event: Event) -> Effects<Effect> {
    match event {
        Event::Ensure { focus } => {
            if !state.forms.contains_key(form) {
                state.forms.insert(
                    form.to_owned(),
                    ActiveForm {
                        tab: 0,
                        focus,
                        fold: FoldPhase::default(),
                        modality: InputModality::Pointer,
                        active_option: Some(focus),
                        header_pointer: HeaderPointer::Outside,
                        checked: None,
                    },
                );
            }
            Effects::none()
        }
        Event::Forget => {
            if state.forms.remove(form).is_some() {
                if state.forms.is_empty() {
                    state.forms.shrink_to_fit();
                } else if state.forms.capacity() > state.forms.len().saturating_mul(2).saturating_add(4) {
                    state.forms.shrink_to(state.forms.len());
                }
            }
            Effects::none()
        }
        Event::Place { tab, focus } => {
            if let Some(a) = state.forms.get_mut(form) {
                (a.tab, a.focus) = (tab, focus);
            }
            Effects::none()
        }
        Event::Focus(focus) => {
            if let Some(a) = state.forms.get_mut(form) {
                a.focus = focus;
            }
            Effects::none()
        }
        Event::Modality(m) => {
            if let Some(a) = state.forms.get_mut(form) {
                a.modality = m;
            }
            Effects::none()
        }
        Event::ActiveOption(opt) => {
            if let Some(a) = state.forms.get_mut(form) {
                a.active_option = opt;
            }
            Effects::none()
        }
        Event::Highlight { option, modality } => {
            if let Some(a) = state.forms.get_mut(form) {
                (a.active_option, a.modality) = (Some(option), modality);
            }
            Effects::none()
        }
        Event::Checked(tab) => {
            if let Some(a) = state.forms.get_mut(form) {
                a.checked = tab;
            }
            Effects::none()
        }
        Event::Fold { minimized } => {
            let Some(a) = state.forms.get_mut(form) else { return Effects::none() };
            match (a.fold, minimized) {
                (FoldPhase::Open { .. }, true) => {
                    let vis = a.modality == InputModality::Keyboard;
                    (a.fold, a.header_pointer) = (FoldPhase::Minimized, HeaderPointer::Outside);
                    Effects::two(Effect::MorphFold, Effect::FocusMinimize(vis))
                }
                (FoldPhase::Minimized, false) => {
                    (a.fold, a.header_pointer) = (FoldPhase::default(), HeaderPointer::Outside);
                    Effects::two(Effect::MorphFold, Effect::LandOpen)
                }
                _ => Effects::none(),
            }
        }
        Event::HeaderHovered(inside) => {
            if let Some(a) = state.forms.get_mut(form) {
                a.header_pointer = match (a.header_pointer, inside) {
                    (_, false) => HeaderPointer::Outside,
                    (HeaderPointer::Actions { .. }, true) => HeaderPointer::Actions { in_header: true },
                    (_, true) => HeaderPointer::Header,
                };
            }
            Effects::one(Effect::Instant)
        }
        Event::ActionsHovered(inside) => {
            if let Some(a) = state.forms.get_mut(form) {
                let in_hdr = matches!(a.header_pointer, HeaderPointer::Header | HeaderPointer::Actions { in_header: true });
                a.header_pointer = match (in_hdr, inside) {
                    (in_header, true) => HeaderPointer::Actions { in_header },
                    (true, false) => HeaderPointer::Header,
                    (false, false) => HeaderPointer::Outside,
                };
            }
            Effects::one(Effect::Instant)
        }
        Event::FoldKeyFocus(focused) => {
            if let Some(ActiveForm { fold: FoldPhase::Open { fold_key_focused }, .. }) = state.forms.get_mut(form) {
                *fold_key_focused = focused;
            }
            Effects::one(Effect::Instant)
        }
    }
}

pub(super) fn run_dock_event<S: DockHost>(s: &mut S, f: &Form, tab: usize, event: Event, tx: &mut Tx) {
    for effect in step(&mut dock(s, f).state, &f.id, event) {
        match effect {
            Effect::Instant => {
                tx.instant();
            }
            Effect::MorphFold => {
                if quiet_motion(s) {
                    tx.instant();
                } else {
                    tx.animated();
                    tx.motion_curve(FOLD);
                }
                tx.follow_edge();
            }
            Effect::FocusMinimize(visible) => {
                tx.focus("q-minimize", visible);
            }
            Effect::LandOpen => super::composer::land(s, f, tab, tx),
        }
    }
}

fn quiet_motion<S: DockHost>(s: &S) -> bool {
    s.reduced_motion() || opencode_ui::style::settled_software()
}

fn tint_ease(quiet: bool) -> Anim {
    if quiet { Anim::INSTANT } else { Anim::new(Curve::tween(0.12, Easing::EASE_OUT)) }
}

fn fold_spring(quiet: bool) -> Spring {
    if quiet { Spring::NONE } else { FOLD }
}

pub(super) fn header_tint<S: DockHost>(s: &S, form_id: &str, live: bool) -> bool {
    live && s.dock().state.for_form(form_id).is_some_and(|a| a.header_pointer == HeaderPointer::Header)
}

/// Folds/restores the composer-mode question header (`session-question-dock-classic.tsx:813-835`, `opencode#68559`).
fn set_fold<S: DockHost>(s: &mut S, f: &Form, minimized: bool, tx: &mut Tx) {
    ops::question_cancel_confirm(s, tx);
    if !busy(s, f) && s.dock().is_minimized(&f.id) != minimized {
        let (tab, _) = place(s, f);
        if minimized {
            stop_typing(s, f, tab);
        }
        run_dock_event(s, f, tab, Event::Fold { minimized }, tx);
    }
}

/// Toggles fold on header click unless text is selected (`foldFromHeader`, `session-question-dock-classic.tsx:841-853`).
fn fold_from_header<S: DockHost>(s: &mut S, bound: &BoundRequest, tx: &mut Tx) {
    if tx.text_selection().is_none()
        && let Some(f) = asking_for(s, bound)
    {
        step(&mut dock(s, &f).state, &f.id, Event::Modality(InputModality::Pointer));
        let next_min = !s.dock().is_minimized(&f.id);
        set_fold(s, &f, next_min, tx);
    }
}

fn track_actions_hover<S: DockHost>(s: &mut S, bound: &BoundRequest, inside: bool, tx: &mut Tx) {
    if let Some(f) = asking_for(s, bound) {
        run_dock_event(s, &f, 0, Event::ActionsHovered(inside), tx);
    } else {
        tx.instant();
    }
}

fn dismiss_button<S: DockHost>(p: &Pal, bound: &std::rc::Rc<BoundRequest>, live: bool, track_action_hover: bool) -> El {
    let b = header_icon_btn(p, "q-dismiss", opencode_i18n::t!("ui.common.dismiss"), icon(&ic::CLOSE, 16.0).color(p.icon_muted), live);
    if !live {
        return b;
    }
    let b_press = std::rc::Rc::clone(bound);
    let b = b.help_keys([opencode_i18n::t!("common.key.esc")]).on_press(move |s: &mut S, tx: &mut Tx| if let Some(f) = asking_for(s, &b_press) { dismiss(s, &f, tx) });
    if track_action_hover {
        let b_hover = std::rc::Rc::clone(bound);
        b.on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| track_actions_hover(s, &b_hover, inside, tx))
    } else {
        b
    }
}

/// `question-fold-toggle` (`question-answer-composer.css:320-355`).
fn open_fold_button<S: DockHost>(p: &Pal, bound: &std::rc::Rc<BoundRequest>, live: bool, shown: bool, quiet: bool) -> El {
    let btn = el()
        .key("q-minimize")
        .role("button")
        .label(opencode_i18n::t!("session.question.minimize"))
        .expanded(true)
        .size(24.0, 24.0)
        .radius(6.0)
        .center()
        .opacity(if shown { 1.0 } else { 0.0 })
        .opacity_motion(tint_ease(quiet))
        .child(crate::style::turn_icon_spring(icon(&ic::CHEVRON_DOWN, 16.0).key("chevron").color(p.icon_muted), 0.0, fold_spring(quiet)));
    if !live {
        return btn.disabled(true).focusable(false);
    }
    let (b_focus, b_press) = (std::rc::Rc::clone(bound), std::rc::Rc::clone(bound));
    btn.focus_default(p)
        .on_focus_change(move |s: &mut S, focused: bool, tx: &mut Tx| {
            if let Some(f) = asking_for(s, &b_focus) {
                run_dock_event(s, &f, 0, Event::FoldKeyFocus(focused && tx.focus_visible()), tx);
            } else {
                tx.instant();
            }
        })
        .on_press(move |s: &mut S, tx: &mut Tx| {
            if let Some(f) = asking_for(s, &b_press) {
                step(&mut dock(s, &f).state, &f.id, Event::Modality(InputModality::from_visible(tx.focus_visible())));
                set_fold(s, &f, true, tx);
            }
        })
}

/// Folded restore button beside Dismiss (`session-question-dock-classic.tsx:1019-1035`).
fn restore_button<S: DockHost>(p: &Pal, bound: &std::rc::Rc<BoundRequest>, live: bool, quiet: bool) -> El {
    let glyph = crate::style::turn_icon_spring(icon(&ic::CHEVRON_DOWN, 16.0).key("chevron").color(p.icon_muted), PI, fold_spring(quiet));
    let b = header_icon_btn(p, "q-minimize", opencode_i18n::t!("session.question.restore"), glyph, live)
        .expanded(false)
        .opacity(if live { 1.0 } else { 0.5 })
        .opacity_motion(tint_ease(quiet));
    if !live {
        return b;
    }
    let b_press = std::rc::Rc::clone(bound);
    b.on_press(move |s: &mut S, tx: &mut Tx| {
        if let Some(f) = asking_for(s, &b_press) {
            step(&mut dock(s, &f).state, &f.id, Event::Modality(InputModality::from_visible(tx.focus_visible())));
            set_fold(s, &f, false, tx);
        }
    })
}

#[inline(never)]
fn header_layout(total: usize, minimized: bool) -> (ProgressMode, f32, bool) {
    let sibling_actions_w = if total > 1 {
        if minimized { 72.0 } else { 36.0 }
    } else if minimized {
        64.0
    } else {
        60.0
    };
    let progress_mode = if total > 1 && use_compact_progress(total, COMPOSER_HEADER_CHROME + sibling_actions_w + MIN_PROMPT_W) {
        ProgressMode::Compact { show_counter: true }
    } else {
        ProgressMode::Dashes
    };
    let actions_w = sibling_actions_w + if total > 1 { progress_w(total, progress_mode) } else { 0.0 };
    (progress_mode, actions_w, dock_narrower_than(COMPOSER_HEADER_CHROME + actions_w + MIN_PROMPT_W))
}

pub(super) fn prompt_width(total: usize, minimized: bool) -> f32 {
    let (_, actions_w, stacked) = header_layout(total, minimized);
    let chrome = if stacked { 28.0 } else { COMPOSER_HEADER_CHROME + actions_w };
    (crate::style::dock_w() - chrome).max(MIN_PROMPT_W)
}

#[inline(never)]
fn header_actions(minimized: bool, fold_focused: bool, quiet: bool, dashes: Option<El>, fold_btn: El, dismiss_btn: El) -> El {
    let actions = row().key("q-header-actions").mr(-3.0).gap(8.0).center_y().hit();
    let Some(dashes) = dashes else {
        return actions.child(fold_btn).child(dismiss_btn);
    };
    let dashes = dashes
        .opacity(if !minimized && fold_focused { 0.0 } else { 1.0 })
        .opacity_motion(tint_ease(quiet));
    // Keep `q-fold-swap/q-fold-overlay/q-minimize/chevron` at the same hierarchical `NodePath`
    // across expanded and minimized states so `0.0 <-> PI` rotates smoothly on `FOLD`.
    let swap = if minimized {
        let fold_overlay = row().key("q-fold-overlay").center_y().child(fold_btn);
        row().key("q-fold-swap").gap(8.0).center_y().child(dashes).child(fold_overlay)
    } else {
        let mut fold_overlay = row()
            .key("q-fold-overlay")
            .pin(None, Some(0.0), Some(0.0), Some(0.0))
            .center_y()
            .child(fold_btn);
        if fold_focused {
            fold_overlay = fold_overlay.raise();
        }
        // Progress sits after the hidden fold button so dashes catch all pointer hovers/clicks;
        // keyboard focus on `q-minimize` raises the chevron and hides the dashes.
        row().key("q-fold-swap").min_h(24.0).min_w(24.0).center_y().child(fold_overlay).child(dashes)
    };
    actions.child(swap).child(dismiss_btn)
}

#[inline(never)]
fn header_frame(p: &Pal, stacked: bool, minimized: bool, tint: bool, quiet: bool, details: El, actions: El) -> El {
    let v_pad = if minimized { 4.0 } else { 2.0 };
    let tint_bg = el().key("q-header-tint").absolute(0.0, 0.0).w_full().h_full().radius(8.0).fill(if opencode_ui::glass::is_active() { p.hover } else { p.layer1 }).opacity(if tint { 1.0 } else { 0.0 }).opacity_motion(tint_ease(quiet));
    let base = if stacked { col().gap(2.0) } else { row().gap(12.0).items_start() }
        .key("q-header")
        .ml(-10.0)
        .mr(-6.0)
        .pl(10.0)
        .pr(6.0)
        .my(-v_pad)
        .py(v_pad)
        .clip_x()
        .child(tint_bg);
    if stacked {
        base.child(row().key("q-header-bar").w_full().justify_end().child(actions))
            .child(col().key("q-details-wrap").w_full().min_w(0.0).child(details))
    } else {
        base.child(col().key("q-details-wrap").grow(1.0).shrink().min_w(0.0).child(details))
            .child(actions)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn header<S: DockHost>(s: &S, p: &Pal, f: &Form, bound: &std::rc::Rc<BoundRequest>, tab: usize, details: El, minimized: bool, live: bool) -> El {
    let total = f.fields.len();
    let tint = header_tint(s, &f.id, live);
    let quiet = quiet_motion(s);
    let fold_focused = s.dock().state.for_form(&f.id).is_some_and(|a| a.fold == FoldPhase::Open { fold_key_focused: true });
    let (progress_mode, _, stacked) = header_layout(total, minimized);
    let dashes = (total > 1).then(|| progress(s, p, f, bound, tab, live, progress_mode));
    let fold_btn = if minimized {
        restore_button::<S>(p, bound, live, quiet)
    } else {
        open_fold_button::<S>(p, bound, live, if total > 1 { fold_focused } else { tint || fold_focused }, quiet)
    };
    let dismiss_btn = dismiss_button::<S>(p, bound, live, total <= 1 && !minimized);
    let mut actions = header_actions(minimized, fold_focused, quiet, dashes, fold_btn, dismiss_btn);
    if live && (minimized || total > 1) {
        let b_hover = std::rc::Rc::clone(bound);
        actions = actions.on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| track_actions_hover(s, &b_hover, inside, tx));
    }
    let header_row = header_frame(p, stacked, minimized, tint, quiet, details, actions);
    if live {
        let (b_hover, b_press) = (std::rc::Rc::clone(bound), std::rc::Rc::clone(bound));
        header_row
            .on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| {
                if let Some(f) = asking_for(s, &b_hover) {
                    run_dock_event(s, &f, 0, Event::HeaderHovered(inside), tx);
                } else {
                    tx.instant();
                }
            })
            .on_press(move |s: &mut S, tx: &mut Tx| fold_from_header(s, &b_press, tx))
            .role("group")
            .focusable(false)
            .no_focus_ring()
    } else {
        header_row
    }
}
