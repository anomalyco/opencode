//! Explicit drag-and-drop state machine: pure [`step`] over [`DragState`] with the effects the
//! caller runs.

use std::rc::Rc;

/// Minimum pointer travel (logical points) before `Armed` transitions to `Dragging`.
const DRAG_THRESHOLD: f32 = 4.0;

/// Drop placement relative to the hovered `ui.dropZone`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DropPlacement {
    Before,
    Inside,
    After,
}

impl DropPlacement {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Before => "before",
            Self::Inside => "inside",
            Self::After => "after",
        }
    }
}

/// Active drop zone hit under the pointer during a drag.
#[derive(Clone, Debug, PartialEq)]
pub struct OverZone {
    pub zone_key: String,
    pub rect: [f32; 4],
    pub placement: DropPlacement,
    pub local: [f32; 2],
}

/// Boxed payload for [`DragState::Armed`].
#[derive(Clone, Debug, PartialEq)]
pub struct ArmedDrag {
    pub plugin: Rc<str>,
    pub group: String,
    pub data: String,
    pub label: Option<String>,
    pub origin: [f32; 2],
}

/// Boxed payload for [`DragState::Dragging`].
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveDrag {
    pub plugin: Rc<str>,
    pub group: String,
    pub data: String,
    pub label: Option<String>,
    pub over_zone: Option<OverZone>,
}

/// Explicit drag-and-drop state machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum DragState {
    #[default]
    Idle,
    /// Pointer pressed on a `ui.dragItem`; becomes `Dragging` once moved past `DRAG_THRESHOLD`.
    Armed(Box<ArmedDrag>),
    /// Active drag in progress.
    Dragging(Box<ActiveDrag>),
}

impl DragState {
    pub fn plugin(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Armed(a) => Some(a.plugin.as_ref()),
            Self::Dragging(d) => Some(d.plugin.as_ref()),
        }
    }

    pub fn is_dragging(&self) -> bool {
        matches!(self, Self::Dragging(_))
    }

    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    /// Whether a pointer move to `pointer` requires drop-zone hit-testing (already dragging or
    /// crossing `DRAG_THRESHOLD` from `Armed`).
    pub fn wants_hit_test(&self, pointer: [f32; 2]) -> bool {
        match self {
            Self::Idle => false,
            Self::Armed(a) => {
                let dx = pointer[0] - a.origin[0];
                let dy = pointer[1] - a.origin[1];
                dx * dx + dy * dy >= DRAG_THRESHOLD * DRAG_THRESHOLD
            }
            Self::Dragging(_) => true,
        }
    }

    pub fn visual_key(&self) -> Option<(Option<&str>, Option<DropPlacement>)> {
        match self {
            Self::Dragging(d) => Some((
                d.over_zone.as_ref().map(|z| z.zone_key.as_str()),
                d.over_zone.as_ref().map(|z| z.placement),
            )),
            Self::Idle | Self::Armed(_) => None,
        }
    }
}

/// Input events for [`step`].
pub enum DragEvent {
    Press {
        plugin: Rc<str>,
        group: String,
        data: String,
        label: Option<String>,
        pointer: [f32; 2],
    },
    Move {
        pointer: [f32; 2],
        hit: Option<OverZone>,
    },
    Release {
        cancelled: bool,
        hit: Option<OverZone>,
    },
    Cancel,
    ClearPlugin(Rc<str>),
}

/// Boxed payload for [`DragEffect::Over`].
pub struct DragOverEffect {
    pub zone_key: String,
    pub group: String,
    pub data: String,
    pub placement: DropPlacement,
    pub local: [f32; 2],
}

/// Boxed payload for [`DragEffect::Drop`].
pub struct DragDropEffect {
    pub zone_key: String,
    pub group: String,
    pub data: String,
    pub placement: DropPlacement,
}

/// Effects returned by [`step`] for the caller to run.
pub enum DragEffect {
    Start {
        group: String,
        data: String,
        pointer: [f32; 2],
    },
    Over(Box<DragOverEffect>),
    Drop(Box<DragDropEffect>),
    End {
        group: String,
        data: String,
        cancelled: bool,
    },
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<DragState>() <= 16);
    assert!(std::mem::size_of::<DragEffect>() <= 64);
};

fn over_effect(z: &OverZone, group: &str, data: &str) -> DragEffect {
    let (zone_key, group, data) = (z.zone_key.clone(), group.to_owned(), data.to_owned());
    DragEffect::Over(Box::new(DragOverEffect { zone_key, group, data, placement: z.placement, local: z.local }))
}

/// Pure transition function for [`DragState`].
pub fn step(state: &mut DragState, event: DragEvent) -> Vec<DragEffect> {
    let mut effects = Vec::new();
    match event {
        DragEvent::Press { plugin, group, data, label, pointer } => {
            *state = DragState::Armed(Box::new(ArmedDrag { plugin, group, data, label, origin: pointer }));
        }
        DragEvent::Move { pointer, hit } => match state {
            DragState::Armed(armed) => {
                let dx = pointer[0] - armed.origin[0];
                let dy = pointer[1] - armed.origin[1];
                if dx * dx + dy * dy >= DRAG_THRESHOLD * DRAG_THRESHOLD {
                    let DragState::Armed(armed) = std::mem::take(state) else { unreachable!() };
                    let ArmedDrag { plugin, group, data, label, .. } = *armed;
                    effects.push(DragEffect::Start { group: group.clone(), data: data.clone(), pointer });
                    effects.extend(hit.as_ref().map(|z| over_effect(z, &group, &data)));
                    *state = DragState::Dragging(Box::new(ActiveDrag { plugin, group, data, label, over_zone: hit }));
                }
            }
            DragState::Dragging(drag) => {
                let changed_target = match (&drag.over_zone, &hit) {
                    (Some(a), Some(b)) => a.zone_key != b.zone_key || a.placement != b.placement,
                    (None, Some(_)) => true,
                    _ => false,
                };
                if changed_target && let Some(z) = &hit {
                    effects.push(over_effect(z, &drag.group, &drag.data));
                }
                drag.over_zone = hit;
            }
            DragState::Idle => {}
        },
        event @ (DragEvent::Release { .. } | DragEvent::Cancel) => {
            let (cancelled, hit) = match event {
                DragEvent::Release { cancelled: false, hit } => (false, hit),
                _ => (true, None),
            };
            if let DragState::Dragging(drag) = std::mem::take(state) {
                let ActiveDrag { group, data, .. } = *drag;
                if let Some(z) = hit {
                    let (zone_key, placement, group, data) = (z.zone_key, z.placement, group.clone(), data.clone());
                    effects.push(DragEffect::Drop(Box::new(DragDropEffect { zone_key, group, data, placement })));
                }
                effects.push(DragEffect::End { group, data, cancelled });
            }
        }
        DragEvent::ClearPlugin(id) => {
            if state.plugin() == Some(id.as_ref()) {
                *state = DragState::Idle;
            }
        }
    }
    effects
}
