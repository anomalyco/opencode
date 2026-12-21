//! Check that a deferred pointer hit still belongs to the same picker and editor.

use rune::Tx;

use super::super::{PickerHost, PickerItems, Pickers};
use super::{Onto, Point, is_option_path};

/// Dyn-compatible host boundary for non-`El` hover helpers in this module.
///
/// Kept inside a private submodule so generic `El` builders in `super` do not hit method
/// ambiguity with [`PickerHost`].
pub(super) trait HoverOps: 'static {
    fn pickers(&self) -> &Pickers;
    fn pickers_mut(&mut self) -> &mut Pickers;
    fn picker_active(&self) -> Option<String>;
    fn picker_items(&self) -> PickerItems;
    fn probe_onto(&self, over_flyout: bool, at: Point, tx: &mut Tx, then: fn(&mut dyn HoverOps, Onto, Point, &mut Tx));
}

const _: Option<&dyn HoverOps> = None;

impl<S: PickerHost> HoverOps for S {
    fn pickers(&self) -> &Pickers { <S as PickerHost>::pickers(self) }
    fn pickers_mut(&mut self) -> &mut Pickers { <S as PickerHost>::pickers_mut(self) }
    fn picker_active(&self) -> Option<String> { <S as PickerHost>::picker_active(self) }
    fn picker_items(&self) -> PickerItems { <S as PickerHost>::picker_items(self) }
    fn probe_onto(&self, over_flyout: bool, at: Point, tx: &mut Tx, then: fn(&mut dyn HoverOps, Onto, Point, &mut Tx)) {
        let guard = self.pickers().guard();
        if over_flyout {
            tx.element_at_in("effort-flyout", at[0], at[1], move |s: &mut S, _, tx: &mut Tx| { if guard.current(s.pickers()) { then(s, Onto::Flyout, at, tx); } });
        } else {
            tx.element_at_in("picker-scroll", at[0], at[1], move |s: &mut S, picked, tx: &mut Tx| {
                let hit = if picked.is_some_and(|p| is_option_path(p.path())) { Onto::Row } else { Onto::Outside };
                if guard.current(s.pickers()) { then(s, hit, at, tx); }
            });
        }
    }
}
