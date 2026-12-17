//! A pointer equivalent of Alt+Up/Down (`packages/app/src/providers/models/preset-menu.tsx`,
//! `reorder`). As in `packages/app/src/session/composer/queue-panel.tsx`, lift after 4 points,
//! constrain travel to the list, and only write the order on drop.

use rune::{Drag, Phase, Tx};

use super::Preset;
use super::actions::highlight_row;
use super::state::{PresetView, effective_view, model_account, presets_list, valid_presets};
use crate::pickers::PickerHost;

pub(super) const ROW_H: f32 = 30.0;
pub(super) const EDGE: f32 = 22.0;
const SLOP: f32 = 4.0;

/// The saved slots of this run of favorites, in display order. The one list has a single
/// run; in the grouped view different accounts can be interleaved in the saved list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Group {
    slots: Vec<(usize, Preset)>,
    from: usize,
}

impl Group {
    fn read(s: &impl PickerHost, index: usize) -> Option<Self> {
        let valid = valid_presets(s);
        let account = if s.picker_presets_single_list() {
            None
        } else {
            Some(model_account(s.pickers(), valid.iter().find(|e| e.index == index)?.model))
        };
        let slots: Vec<_> = valid
            .into_iter()
            .filter(|e| account.as_ref().is_none_or(|a| *a == model_account(s.pickers(), e.model)))
            .map(|e| (e.index, e.preset))
            .collect();
        let from = slots.iter().position(|(i, _)| *i == index)?;
        Some(Self { slots, from })
    }

    fn target(&self, dy: f32) -> usize {
        if self.slots.is_empty() {
            return 0;
        }
        let max = self.slots.len().saturating_sub(1);
        if !dy.is_finite() {
            return self.from.min(max);
        }
        (self.from as f32 + dy / ROW_H).round().clamp(0.0, max as f32) as usize
    }

    fn save(&self, s: &mut impl PickerHost, to: usize, tx: &mut Tx) {
        if self.from == to || to >= self.slots.len() {
            return;
        }
        // Swap only visible slots: moving A1 below A2 in [A1, B, A2] must not move B's
        // heading above A's. Unavailable models also keep their saved places.
        let mut saved = presets_list(s);
        let mut at = self.from;
        while at != to {
            let next = if at < to { at + 1 } else { at - 1 };
            saved.swap(self.slots[at].0, self.slots[next].0);
            at = next;
        }
        s.pickers_mut().presets_store.save(saved);
        highlight_row(s, format!("preset:{}", self.slots[to].0), tx);
    }
}

pub(super) fn nudge(s: &mut impl PickerHost, index: usize, delta: i32, tx: &mut Tx) {
    if let Some(group) = Group::read(s, index) {
        group.save(s, group.from.saturating_add_signed(delta as isize), tx);
    }
}

#[derive(Clone, Debug, Default)]
pub(super) enum State {
    #[default]
    Idle,
    Pressed { group: Box<Group>, pointer_y: f32 },
    Lifted { group: Box<Group>, dy: f32, pointer_y: f32 },
}

enum Event {
    Down { group: Box<Group>, pointer_y: f32 },
    Move { travel: f32, dy: f32, pointer_y: f32 },
    Drop(f32),
    Cancel,
}

impl State {
    fn step(&mut self, event: Event) -> Option<(Box<Group>, usize)> {
        *self = match (std::mem::take(self), event) {
            (_, Event::Down { group, pointer_y }) => Self::Pressed { group, pointer_y },
            // Only physical pointer travel lifts a row, never scroll movement underneath it.
            (Self::Pressed { group, .. }, Event::Move { travel, pointer_y, .. }) if travel.abs() <= SLOP => {
                Self::Pressed { group, pointer_y }
            }
            (Self::Pressed { group, .. } | Self::Lifted { group, .. }, Event::Move { dy, pointer_y, .. }) => {
                let first = -(group.from as f32) * ROW_H;
                let last = group.slots.len().saturating_sub(1).saturating_sub(group.from) as f32 * ROW_H;
                let dy = if dy.is_finite() { dy.clamp(first, last) } else { 0.0 };
                Self::Lifted { group, dy, pointer_y }
            }
            (Self::Lifted { group, .. }, Event::Drop(dy)) => {
                let to = group.target(dy);
                return Some((group, to));
            }
            _ => Self::Idle,
        };
        None
    }

    pub(super) fn engaged(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    pub(super) fn cancel(&mut self) {
        let _ = self.step(Event::Cancel);
    }

    /// A grab near the row's edge can reach the last slot while most of it is still clipped.
    /// Use the stationary slot's scrolled rect, not the lifted row's clamped offset.
    pub(super) fn can_scroll(&self) -> bool {
        // Rune checks the viewport before dispatching a move, so the first move from
        // the grip must already be able to start scrolling.
        let (group, pointer) = match self {
            Self::Idle => return false,
            Self::Pressed { group, pointer_y } | Self::Lifted { group, pointer_y, .. } => (group, *pointer_y),
        };
        let Some([_, top, _, height]) = rune::memo::window_layout("model-presets-scroll") else { return false };
        let key = format!("preset-grip-{}", group.slots[group.from].0);
        let (from, count) = (group.from, group.slots.len());
        rune::memo::window_layout_with(&key, move |[_, y, _, h]| {
            let above = y - from as f32 * h < top;
            let below = y + (count - from) as f32 * h > top + height;
            (above && y + pointer < top + height - EDGE) || (below && y + pointer > top + EDGE)
        }).unwrap_or(false)
    }

    /// The lifted row follows the pointer. Intervening rows make room one slot at a time.
    pub(super) fn placement(&self, index: usize) -> Placement {
        let Self::Lifted { group, dy, .. } = self else { return Placement::Rest };
        let Ok(at) = group.slots.binary_search_by_key(&index, |slot| slot.0) else { return Placement::Rest };
        let to = group.target(*dy);
        if at == group.from {
            Placement::Lifted(*dy)
        } else if group.from < at && at <= to {
            Placement::Shift(-ROW_H)
        } else if to <= at && at < group.from {
            Placement::Shift(ROW_H)
        } else {
            Placement::Rest
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Placement {
    Rest,
    Shift(f32),
    Lifted(f32),
}

impl Placement {
    pub(super) fn offset(self) -> f32 {
        match self {
            Self::Rest => 0.0,
            Self::Shift(dy) | Self::Lifted(dy) => dy,
        }
    }
}

pub(super) fn pointer(s: &mut impl PickerHost, index: usize, d: &Drag, tx: &mut Tx) {
    // Local travel includes scrolling and accounts for zoom. Only the slot's child moves.
    let dy = d.y - d.start_y;
    let event = match d.phase {
        Phase::Down => {
            let Some(group) = Group::read(s, index) else { return };
            Event::Down { group: Box::new(group), pointer_y: d.y }
        }
        Phase::Move => Event::Move { travel: d.dy, dy, pointer_y: d.y },
        Phase::Up if d.cancelled() => Event::Cancel,
        Phase::Up => Event::Drop(dy),
    };
    tx.instant();
    if let Some((group, to)) = s.pickers_mut().preset_menu.drag.step(event)
        && effective_view(s.pickers()) == PresetView::Presets
        && Group::read(s, index).as_ref() == Some(&*group)
    {
        group.save(s, to, tx);
    }
}
