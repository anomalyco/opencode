//! Bundled per-window state and delegation macro for hosts that embed `session-view`.

use rune::Waker;

/// Bundled per-window state for a host that embeds a session timeline.
#[derive(Default)]
pub struct ViewState {
    pub expanded: crate::disclosure::Disclosures,
    pub copied: crate::copied::Copied,
    pub working: crate::working::Working,
    pub diagram: crate::diagram::Diagrams,
    pub media: crate::images::MediaStore,
    pub line_hold: crate::line_reveal::Hold,
    pub ends: crate::jump::Ends,
    pub composer: crate::composer::ComposerState,
    /// This window's part in display math: its wake and what it has seen finish.
    pub math: rune_kit::math::Client,
    /// Hover preview card state for inline session chips.
    pub chip_preview: crate::session_chips::preview::ChipPreview,
    /// Per-table collapse and hidden-column state for Markdown tables.
    pub tables: crate::table_state::Tables,
}

impl ViewState {
    /// Connects the background waker for media decoding and display math.
    pub fn setup(&mut self, waker: Waker, _headless: bool) {
        self.math.set_waker(waker.clone());
        self.media.set_waker(waker);
    }
}

/// Implements [`crate::TimelineHost`]'s state-accessor pairs by delegating to a [`ViewState`] field.
#[macro_export]
macro_rules! delegate_view_state {
    ($field:ident) => {
        fn expanded(&self) -> &$crate::disclosure::Disclosures { &self.$field.expanded }
        fn expanded_mut(&mut self) -> &mut $crate::disclosure::Disclosures { &mut self.$field.expanded }
        fn copied_state(&self) -> &$crate::copied::Copied { &self.$field.copied }
        fn copied_state_mut(&mut self) -> &mut $crate::copied::Copied { &mut self.$field.copied }
        fn working_state(&self) -> &$crate::working::Working { &self.$field.working }
        fn working_state_mut(&mut self) -> &mut $crate::working::Working { &mut self.$field.working }
        fn diagrams(&self) -> &$crate::diagram::Diagrams { &self.$field.diagram }
        fn diagrams_mut(&mut self) -> &mut $crate::diagram::Diagrams { &mut self.$field.diagram }
        fn media_store(&self) -> &$crate::images::MediaStore { &self.$field.media }
        fn media_store_mut(&mut self) -> &mut $crate::images::MediaStore { &mut self.$field.media }
        fn line_hold(&self) -> &$crate::line_reveal::Hold { &self.$field.line_hold }
        fn line_hold_mut(&mut self) -> &mut $crate::line_reveal::Hold { &mut self.$field.line_hold }
        fn ends(&self) -> &$crate::jump::Ends { &self.$field.ends }
        fn ends_mut(&mut self) -> &mut $crate::jump::Ends { &mut self.$field.ends }
        fn math_client(&self) -> Option<&rune_kit::math::Client> { Some(&self.$field.math) }
        const HAS_CHIP_PREVIEW: bool = true;
        fn chip_preview(&self) -> Option<&$crate::session_chips::preview::ChipPreview> { Some(&self.$field.chip_preview) }
        fn chip_preview_mut(&mut self) -> Option<&mut $crate::session_chips::preview::ChipPreview> { Some(&mut self.$field.chip_preview) }
        fn tables(&self) -> Option<&$crate::table_state::Tables> { Some(&self.$field.tables) }
        fn toggle_table_collapsed(&mut self, target: $crate::table_state::TableTarget) { self.$field.tables.toggle_collapsed(None, &target); }
        fn set_table_column_hidden(&mut self, target: $crate::table_state::TableTarget, column: usize, total: usize, hidden: bool) { self.$field.tables.set_column_hidden(None, &target, column, total, hidden); }
    };
}