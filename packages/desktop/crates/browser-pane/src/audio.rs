//! A page's sound as its tab shows it: whether its document has made sound and makes it now, the
//! person's mute, and the mute the engine applies, which also covers the hidden-tab setting.

use crate::protocol::Playback;

/// What a page's current document has done with sound, reset by each new document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TabSound {
    /// No sound since the document started.
    #[default]
    Silent,
    /// Only Chromium's start signal: keep the local mute button, never advertise a jump.
    Started,
    /// Sound plays now (muted or not).
    Playing,
    /// Sound played earlier in this document and stopped.
    Played,
}

/// What a tab shows for its sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioMark {
    None,
    /// A speaker: the page plays sound you hear, or would hear if its tab were shown.
    Playing,
    /// A crossed speaker: the page made sound and is muted.
    Muted,
}

/// Mute settings from Settings › Browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioPrefs {
    /// Pages the agent opens start muted.
    pub mute_agent: bool,
    /// Pages whose tab isn't shown play without sound.
    pub mute_hidden: bool,
}

impl Default for AudioPrefs {
    fn default() -> Self {
        Self { mute_agent: true, mute_hidden: false }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TabAudio {
    pub sound: TabSound,
    /// The person's mute, or the agent setting's for a page the agent opened.
    pub muted: bool,
    /// The mute the engine last reported applying (`TabSnapshot::muted`).
    engine_muted: bool,
    document: u64,
}

impl TabAudio {
    /// Takes an engine snapshot's sound; answers whether what the tab shows changed.
    pub(crate) fn on_snapshot(&mut self, document: u64, playback: Playback, engine_muted: bool) -> bool {
        let before = (self.sound, self.engine_muted);
        if document != self.document {
            self.document = document;
            self.sound = TabSound::Silent;
        }
        self.sound = match (self.sound, playback) {
            (_, Playback::Playing) => TabSound::Playing,
            (_, Playback::Started) => TabSound::Started,
            (TabSound::Silent, Playback::Idle) => TabSound::Silent,
            (_, Playback::Idle) => TabSound::Played,
        };
        self.engine_muted = engine_muted;
        before != (self.sound, self.engine_muted)
    }

    /// The mute the engine should apply for a tab that is `shown` or not.
    pub(crate) fn wanted_mute(&self, prefs: AudioPrefs, shown: bool) -> bool {
        self.muted || (prefs.mute_hidden && !shown)
    }

    /// The mute to send when the engine's differs from the one wanted.
    pub(crate) fn mute_to_send(&self, prefs: AudioPrefs, shown: bool) -> Option<bool> {
        let want = self.wanted_mute(prefs, shown);
        (want != self.engine_muted).then_some(want)
    }

    pub fn mark(&self) -> AudioMark {
        match (self.sound, self.muted) {
            (TabSound::Silent, _) | (TabSound::Played, false) => AudioMark::None,
            (TabSound::Playing | TabSound::Started, false) => AudioMark::Playing,
            (TabSound::Playing | TabSound::Started | TabSound::Played, true) => AudioMark::Muted,
        }
    }

    /// Sound you hear from this page now.
    pub fn heard(&self, prefs: AudioPrefs, shown: bool) -> bool {
        self.sound == TabSound::Playing && !self.wanted_mute(prefs, shown)
    }
}
