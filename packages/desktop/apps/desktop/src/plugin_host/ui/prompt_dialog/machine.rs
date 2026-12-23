use std::collections::VecDeque;
use std::rc::Rc;

use rune_psychoscript::{Completer, Data};

use super::model::{ActivePromptDialog, ActivePromptDialogKind, PromptDialogRequest, filtered_indices};

/// Explicit state machine for host prompt/confirm/alert/select modals.
/// `queue` and `return_focus` exist only while `Open`, so `Closed` can never hold queued dialogs.
#[derive(Default)]
pub enum PromptDialogState {
    #[default]
    Closed,
    Open {
        active: ActivePromptDialog,
        queue: VecDeque<PromptDialogRequest>,
        return_focus: Option<String>,
    },
}

#[derive(Default)]
pub struct PromptDialogSlot {
    pub state: PromptDialogState,
}

impl Drop for PromptDialogSlot {
    fn drop(&mut self) {
        if let PromptDialogState::Open { active, mut queue, .. } = std::mem::take(&mut self.state) {
            let (done, val) = active.cancel_resolution();
            done.complete(val);
            while let Some(req) = queue.pop_front() {
                req.cancel();
            }
        }
    }
}

pub enum PromptDialogEvent {
    Open { req: PromptDialogRequest, return_focus: Option<String> },
    Accept,
    Cancel,
    MoveSelection(i32),
    ChooseIndex(usize),
    PluginStopped(Rc<str>),
}

pub enum PromptDialogEffect {
    Resolve { done: Completer, value: Data },
    OverlayOpened { return_focus: Option<String>, focus_key: Option<&'static str> },
    OverlayContinued { return_focus: Option<String>, focus_key: Option<&'static str> },
    OverlayClosed,
}

/// Pure transition function for `PromptDialogState`.
pub fn step(state: &mut PromptDialogState, event: PromptDialogEvent) -> Vec<PromptDialogEffect> {
    let mut effects = Vec::new();
    match event {
        PromptDialogEvent::Open { req, return_focus } => match state {
            PromptDialogState::Closed => {
                let active = req.into_active();
                let focus_key = active.focus_key();
                *state = PromptDialogState::Open {
                    active,
                    queue: VecDeque::new(),
                    return_focus: return_focus.clone(),
                };
                effects.push(PromptDialogEffect::OverlayOpened { return_focus, focus_key });
            }
            PromptDialogState::Open { queue, .. } => {
                queue.push_back(req);
            }
        },
        event @ (PromptDialogEvent::Accept | PromptDialogEvent::Cancel) => {
            let accept = matches!(event, PromptDialogEvent::Accept);
            if accept
                && let PromptDialogState::Open {
                    active: ActivePromptDialog { kind: ActivePromptDialogKind::Select { spec, filter, .. }, .. },
                    ..
                } = state
                && filtered_indices(&spec.options, filter.as_deref()).is_empty()
            {
                return effects;
            }
            if let PromptDialogState::Open { active, queue, return_focus } = std::mem::take(state) {
                let (done, value) = if accept { active.accept_resolution() } else { active.cancel_resolution() };
                effects.push(PromptDialogEffect::Resolve { done, value });
                advance_or_close(state, queue, return_focus, &mut effects);
            }
        }
        PromptDialogEvent::MoveSelection(delta) => {
            if let PromptDialogState::Open {
                active: ActivePromptDialog { kind: ActivePromptDialogKind::Select { spec, selected, filter }, .. },
                ..
            } = state
            {
                let visible = filtered_indices(&spec.options, filter.as_deref());
                if !visible.is_empty() {
                    *selected = match visible.iter().position(|&i| i == *selected) {
                        Some(pos) => visible[(pos as i32 + delta).rem_euclid(visible.len() as i32) as usize],
                        None => if delta >= 0 { visible[0] } else { visible[visible.len() - 1] },
                    };
                }
            }
        }
        PromptDialogEvent::ChooseIndex(idx) => {
            let PromptDialogState::Open {
                active: ActivePromptDialog { kind: ActivePromptDialogKind::Select { spec, .. }, .. }, ..
            } = state
            else {
                return effects;
            };
            let value = spec.options.get(idx).map_or(Data::Nil, |o| Data::String(o.value.clone()));
            if let PromptDialogState::Open { active, queue, return_focus } = std::mem::take(state) {
                effects.push(PromptDialogEffect::Resolve { done: active.meta.done, value });
                advance_or_close(state, queue, return_focus, &mut effects);
            }
        }
        PromptDialogEvent::PluginStopped(plugin) => {
            let PromptDialogState::Open { active, mut queue, return_focus } = std::mem::take(state) else {
                return effects;
            };
            let mut kept = VecDeque::with_capacity(queue.len());
            while let Some(req) = queue.pop_front() {
                if req.meta.plugin == plugin {
                    let (done, value) = req.cancel_resolution();
                    effects.push(PromptDialogEffect::Resolve { done, value });
                } else {
                    kept.push_back(req);
                }
            }
            if active.meta.plugin == plugin {
                let (done, value) = active.cancel_resolution();
                effects.push(PromptDialogEffect::Resolve { done, value });
                advance_or_close(state, kept, return_focus, &mut effects);
            } else {
                *state = PromptDialogState::Open { active, queue: kept, return_focus };
            }
        }
    }
    effects
}

fn advance_or_close(
    state: &mut PromptDialogState,
    mut queue: VecDeque<PromptDialogRequest>,
    return_focus: Option<String>,
    effects: &mut Vec<PromptDialogEffect>,
) {
    if let Some(next) = queue.pop_front() {
        let active = next.into_active();
        let focus_key = active.focus_key();
        *state = PromptDialogState::Open { active, queue, return_focus: return_focus.clone() };
        effects.push(PromptDialogEffect::OverlayContinued { return_focus, focus_key });
    } else {
        *state = PromptDialogState::Closed;
        effects.push(PromptDialogEffect::OverlayClosed);
    }
}
