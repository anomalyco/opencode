/// Keyboard focus mode of the side/bottom panel region.
///
/// `Quiet` cannot exist while unfocused: Desktop tracks side focus in one `last` signal updated on
/// every `focusin`/`pointerdown`/`keydown` (`packages/app/src/runtime/plugin/closed-tabs.ts:146-153,186-193`),
/// with no muted bit surviving blur. Re-focusing through `toggle()` calls `root.focus()`
/// (`packages/app/src/runtime/plugin/panels.tsx:461-468`), setting `data-focused`
/// (`packages/app/src/runtime/plugin/side-region.tsx:108`) and lighting the selected tab
/// (`packages/ui/src/navigation/tabs/tabs.css:561-582`); `#bottom-panel` is never muted there either.
/// A shortcut pressed in the composer moves the keyboard here in `Quiet` (Open file, New tab,
/// Reopen closed tab), so the selected tab's label rests muted until the next key or press inside;
/// a terminal is the exception because its focus lands later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FocusMode {
    #[default]
    Unfocused,
    Active,
    Quiet,
}

impl FocusMode {
    pub fn is_focused(self) -> bool {
        match self {
            Self::Unfocused => false,
            Self::Active | Self::Quiet => true,
        }
    }

    pub fn is_quiet(self) -> bool {
        match self {
            Self::Quiet => true,
            Self::Unfocused | Self::Active => false,
        }
    }
}

/// Whether the composer held keyboard focus at the last poll without a pointer press landing in
/// the side region since: the keyboard leaving the composer for here with no press is a
/// shortcut's doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum ComposerHandoff {
    #[default]
    Idle,
    Armed,
}

/// Events driving [`SideFocus`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideFocusEvent {
    /// Focus moved into the side region programmatically (tab open, select, or toggle).
    Focus,
    /// A pointer press landed inside the side region (focuses, wakes from quiet, disarms shortcut handoff).
    Press,
    /// Focus left the side region.
    Blur,
    /// A key or edit inside the side region wakes a quiet tab label to active.
    Wake,
    /// Restores a previously saved [`FocusMode`].
    Restore(FocusMode),
    /// Per-frame composer focus sync (`tick.rs`).
    SyncComposer { composing: bool, in_terminal: bool },
}

/// Explicit state machine for side/bottom region keyboard focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SideFocus {
    mode: FocusMode,
    handoff: ComposerHandoff,
}

impl SideFocus {
    pub fn mode(self) -> FocusMode {
        self.mode
    }

    pub fn is_focused(self) -> bool {
        self.mode.is_focused()
    }

    pub fn is_quiet(self) -> bool {
        self.mode.is_quiet()
    }

    /// Whether the composer was focused at the last poll without an intervening press inside the region.
    pub fn is_armed(self) -> bool {
        matches!(self.handoff, ComposerHandoff::Armed)
    }

    /// Pure transition: computes the next state for `event` without mutating `self`.
    pub fn next(self, event: SideFocusEvent) -> Self {
        match event {
            SideFocusEvent::Focus => Self {
                mode: match self.mode {
                    FocusMode::Unfocused => FocusMode::Active,
                    FocusMode::Active => FocusMode::Active,
                    FocusMode::Quiet => FocusMode::Quiet,
                },
                handoff: self.handoff,
            },
            SideFocusEvent::Press => Self {
                mode: FocusMode::Active,
                handoff: ComposerHandoff::Idle,
            },
            SideFocusEvent::Blur => Self {
                mode: FocusMode::Unfocused,
                handoff: self.handoff,
            },
            SideFocusEvent::Wake => Self {
                mode: match self.mode {
                    FocusMode::Unfocused => FocusMode::Unfocused,
                    FocusMode::Active | FocusMode::Quiet => FocusMode::Active,
                },
                handoff: self.handoff,
            },
            SideFocusEvent::Restore(mode) => Self { mode, handoff: self.handoff },
            SideFocusEvent::SyncComposer { composing, in_terminal } => {
                let mode = match (self.handoff, composing, self.mode, in_terminal) {
                    (_, true, _, _) => FocusMode::Unfocused,
                    (ComposerHandoff::Armed, false, FocusMode::Active, false) => FocusMode::Quiet,
                    _ => self.mode,
                };
                let handoff = if composing { ComposerHandoff::Armed } else { ComposerHandoff::Idle };
                Self { mode, handoff }
            }
        }
    }

    /// Whether `event` would change the state (lets polls avoid dirtying `Tracked<SideState>`).
    pub fn would_change(self, event: SideFocusEvent) -> bool {
        self.next(event) != self
    }

    /// Steps the state machine; returns `true` when the state changed.
    pub fn step(&mut self, event: SideFocusEvent) -> bool {
        let next = self.next(event);
        if next == *self {
            return false;
        }
        *self = next;
        true
    }

    pub fn focus(&mut self) {
        self.step(SideFocusEvent::Focus);
    }

    pub fn press(&mut self) {
        self.step(SideFocusEvent::Press);
    }

    pub fn blur(&mut self) {
        self.step(SideFocusEvent::Blur);
    }

    pub fn wake(&mut self) {
        self.step(SideFocusEvent::Wake);
    }

    pub fn restore(&mut self, mode: FocusMode) {
        self.step(SideFocusEvent::Restore(mode));
    }

    pub fn sync_composer(&mut self, composing: bool, in_terminal: bool) -> bool {
        self.step(SideFocusEvent::SyncComposer { composing, in_terminal })
    }

    pub fn wake_on_key(&mut self) -> bool {
        self.step(SideFocusEvent::Wake)
    }
}
