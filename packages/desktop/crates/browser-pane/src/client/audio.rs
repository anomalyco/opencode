//! Per-tab mute: the person's choice and Settings › Browser's, sent to the engine whenever the
//! mute it reports differs from the one wanted (a new browser after hibernation starts unmuted).

use crate::audio::{AudioPrefs, TabSound};
use crate::protocol::HostMsg;

use super::BrowserHost;

impl BrowserHost {
    pub fn audio_prefs(&self) -> AudioPrefs {
        self.audio_prefs
    }

    pub fn set_audio_prefs(&mut self, prefs: AudioPrefs) {
        if self.audio_prefs == prefs {
            return;
        }
        self.audio_prefs = prefs;
        self.sync_all_mutes();
    }

    /// Mutes or unmutes a page; the page keeps playing.
    pub fn set_tab_muted(&mut self, tab_id: u64, muted: bool) {
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id) else { return };
        if t.audio.muted == muted {
            return;
        }
        t.audio.muted = muted;
        self.sync_tab_mute(tab_id);
    }

    /// Sound you hear from the page now: it plays, and neither its mute nor the hidden-tab
    /// setting silences it.
    pub fn tab_heard(&self, tab_id: u64) -> bool {
        let shown = self.visible_tabs.contains(&tab_id);
        self.tabs.iter().find(|t| t.id == tab_id).is_some_and(|t| t.audio.heard(self.audio_prefs, shown))
    }

    /// Pages the agent opens start muted while Settings › Browser says so.
    pub(crate) fn apply_agent_mute(&mut self, tab_id: u64) {
        let mute = self.audio_prefs.mute_agent;
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab_id)
            && mute
            && t.prompts.agent_driven
            && t.audio.sound == TabSound::Silent
        {
            t.audio.muted = true;
        }
    }

    pub(crate) fn sync_tab_mute(&mut self, tab_id: u64) {
        if !self.is_connected() {
            return;
        }
        let shown = self.visible_tabs.contains(&tab_id);
        let prefs = self.audio_prefs;
        let send = self
            .tabs
            .iter()
            .find(|t| t.id == tab_id && t.has_engine_tab && t.engine_confirmed)
            .and_then(|t| t.audio.mute_to_send(prefs, shown));
        if let Some(muted) = send {
            self.send(HostMsg::SetAudioMuted { tab_id, muted });
        }
    }

    pub(crate) fn sync_all_mutes(&mut self) {
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        for id in ids {
            self.sync_tab_mute(id);
        }
    }
}
