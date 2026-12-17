use opencode_kernel::Slot;
use rune::{Drag, El, Phase, PointerButton, Tx};

use super::{App, Lane, RowItem, RowLayout, move_to};

pub(super) static INTERACTION: Slot<Interaction> = Slot::new_untracked_mut();

type Rect = [f32; 4];

#[derive(Clone, Copy)]
pub(super) enum Zone {
    Lane(Lane),
    Chip(RowItem),
}

#[derive(Default)]
pub(super) struct Interaction {
    lanes: [Rect; Lane::ALL.len()],
    chips: [Rect; RowItem::ALL.len()],
    gesture: Gesture,
}

#[derive(Default)]
enum Gesture {
    #[default]
    Idle,
    Armed(RowItem),
    Dragging {
        item: RowItem,
        offset: [f32; 2],
        target: Option<Target>,
    },
}

#[derive(Clone, Copy)]
struct Target {
    lane: Lane,
    before: Option<RowItem>,
}

impl Interaction {
    pub(super) fn offset(&self, item: RowItem) -> Option<[f32; 2]> {
        match self.gesture {
            Gesture::Dragging { item: source, offset, .. } if item == source => Some(offset),
            _ => None,
        }
    }

    pub(super) fn over(&self, zone: Zone) -> bool {
        let Gesture::Dragging { target: Some(target), .. } = self.gesture else { return false };
        match zone {
            Zone::Lane(lane) => lane == target.lane,
            Zone::Chip(item) => Some(item) == target.before,
        }
    }

    fn target(&self, layout: &RowLayout, item: RowItem, [x, y]: [f32; 2]) -> Option<Target> {
        let contains = |[left, top, w, h]: Rect| x >= left && x < left + w && y >= top && y < top + h;
        let lane = Lane::ALL.into_iter().find(|&lane| contains(self.lanes[lane as usize]))?;
        if lane == Lane::Hidden {
            return (item != RowItem::Title && layout.lane_of(item) != lane).then_some(Target { lane, before: None });
        }
        let before = layout.lane(lane).iter().copied().find(|&other| other != item && contains(self.chips[other as usize]));
        // The moving chip leaves a hole. Releasing over it must not append the item.
        if lane == layout.lane_of(item) && contains(self.chips[item as usize]) {
            return None;
        }
        Some(Target { lane, before })
    }

    fn step(&mut self, item: RowItem, drag: &Drag, target: Option<Target>) -> Option<Target> {
        match drag.phase {
            Phase::Down => self.gesture = Gesture::Armed(item),
            Phase::Move => {
                match self.gesture {
                    Gesture::Armed(source) if source == item && drag.dx.hypot(drag.dy) >= 4.0 => {}
                    Gesture::Dragging { item: source, .. } if source == item => {}
                    _ => return None,
                }
                self.gesture = Gesture::Dragging { item, offset: [drag.dx, drag.dy], target };
            }
            Phase::Up => {
                if let Gesture::Dragging { item: source, .. } = std::mem::take(&mut self.gesture)
                    && source == item
                    && !drag.cancelled()
                {
                    return target;
                }
            }
        }
        None
    }
}

pub(super) fn watch(element: El, zone: Zone) -> El {
    element.on_drawn_layout_tx(move |s: &mut App, rect, tx| {
        tx.live_only();
        let Some(state) = s.kernel.slots.try_get_mut_untracked(&INTERACTION) else { return };
        match zone {
            Zone::Lane(lane) => state.lanes[lane as usize] = rect,
            Zone::Chip(item) if state.offset(item).is_none() => state.chips[item as usize] = rect,
            Zone::Chip(_) => {}
        }
    })
}

pub(super) fn handle(s: &mut App, tx: &mut Tx, item: RowItem, drag: &Drag) {
    if tx.button() != PointerButton::Primary && drag.phase == Phase::Down {
        return;
    }
    let Some(layout) = super::super::state(s).layout_editor.as_ref() else { return };
    let target = s.kernel.slots.get(&INTERACTION).target(layout, item, drag.window_point());
    let drop = s.kernel.slots.get_mut(&INTERACTION).step(item, drag, target);
    if let Some(target) = drop {
        move_to(s, tx, item, target.lane, target.before);
    }
    tx.instant();
}
