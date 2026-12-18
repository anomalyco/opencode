//! Sound from the browser's pages for the rest of the app: Settings › Browser's mute rules handed to
//! the host, which session's pages you hear now (the sidebar's speaker), and muting them.

use browser_pane::audio::{AudioPrefs, TabSound};
use opencode_kit::servers::ServerKey;

use crate::App;

/// Heard-tab stamp when no browser page is currently audible (matches `HEARD`'s default `0` and
/// `wasm32`'s stub so empty startup never dirties sidebar or tab-strip caches).
pub(super) const EMPTY_HEARD_STAMP: u64 = 0;

impl App {
    /// Hands `plugin.browser/preferences`' mute rules to the host after a store write.
    pub(crate) fn sync_browser_audio_prefs(&mut self) {
        let store_gen = crate::plugin_host::services::store::generation();
        if rune::Tracked::untracked(&self.workspace_panes.browser).audio_prefs_gen == Some(store_gen) {
            return;
        }
        let prefs = AudioPrefs {
            mute_agent: super::native::browser_pref_bool("muteAgent", true),
            mute_hidden: super::native::browser_pref_bool("muteHidden", false),
        };
        let b = &mut self.workspace_panes.browser;
        b.audio_prefs_gen = Some(store_gen);
        if b.host.audio_prefs() != prefs {
            b.host.set_audio_prefs(prefs);
        }
    }

    /// Which pages you hear now, as one number, for the views that cache session rows. A
    /// tracked read of `HEARD`, so they rebuild when it moves.
    pub fn browser_heard_stamp(&self) -> u64 {
        *self.kernel.slots.get(&crate::view::sidebar::pins::HEARD)
    }

    /// Moves `HEARD` after a poll when the pages you hear changed, answering whether it did: the
    /// browser's own updates redraw only its plugin, not the tab strip or the sidebar.
    pub(crate) fn note_browser_heard(&mut self) -> bool {
        let b = rune::Tracked::untracked(&self.workspace_panes.browser);
        let host = &b.host;
        let tabs = host.tabs();
        let stamp = if tabs.is_empty() {
            EMPTY_HEARD_STAMP
        } else {
            let browser_cell = super::poll_fast::effective_browser_cell(self);
            let cache = &b.visibility.cache.heard_stamp;
            if let Some((cached_cell, cached_stamp)) = cache.get()
                && cached_cell == browser_cell
            {
                cached_stamp
            } else {
                use std::hash::{Hash, Hasher};
                let prefs = host.audio_prefs();
                let visible = host.visible_tabs();
                let mut hasher: Option<std::hash::DefaultHasher> = None;
                for tab in tabs {
                    if tab.audio.sound == TabSound::Playing
                        && tab.audio.heard(prefs, visible.contains(&tab.id))
                    {
                        tab.id.hash(hasher.get_or_insert_default());
                    }
                }
                let computed = hasher.map_or(EMPTY_HEARD_STAMP, |h| h.finish().max(1));
                cache.set(Some((browser_cell, computed)));
                computed
            }
        };
        if *self.kernel.slots.untracked(&crate::view::sidebar::pins::HEARD) == stamp {
            return false;
        }
        *self.kernel.slots.get_mut(&crate::view::sidebar::pins::HEARD) = stamp;
        true
    }

    /// The first page of session `(server, sid)` you hear now, for the sidebar's speaker.
    pub fn session_browser_heard(&self, server: &ServerKey, sid: &str) -> Option<u64> {
        let b = rune::Tracked::untracked(&self.workspace_panes.browser);
        b.tabs_for(server, sid)?.iter().copied().find(|&id| b.host.tab_heard(id))
    }

    /// Opens page `id`'s session and selects its tab there.
    pub fn reveal_browser_tab(&mut self, id: u64, tx: &mut rune::Tx) {
        use crate::session_menu::SessionMenuHost as _;
        let Some((server, sid)) = self.browser_tab_owner(id).map(|(k, s)| (k.clone(), s.to_owned())) else { return };
        self.open_session(&server, &sid, tx);
        self.show_pane_tab(tx, |s| {
            s.register_existing_browser_tab_for_owner(&server, &sid, id, true);
            s.workspace_panes.browser.host.focus_tab(id);
        });
    }

    /// Unmute only pages showing a muted speaker; leave silent agent pages alone.
    pub fn set_session_browser_muted(&mut self, server: &ServerKey, sid: &str, muted: bool) {
        let Some(ids) = self.workspace_panes.browser.tabs_for(server, sid).map(|s| s.to_vec()) else { return };
        for id in ids {
            let host = &mut self.workspace_panes.browser.host;
            if muted || host.tab(id).is_some_and(|t| t.audio.mark() == browser_pane::audio::AudioMark::Muted) {
                host.set_tab_muted(id, muted);
            }
        }
    }

    /// Once a page of session `(server, sid)` made sound in its current document: whether every such page
    /// is muted. `None` while none has.
    pub fn session_browser_audio(&self, server: &ServerKey, sid: &str) -> Option<bool> {
        let b = &self.workspace_panes.browser;
        let mut sounded = b.tabs_for(server, sid)?.iter().filter_map(|&id| b.host.tab(id)).filter(|t| t.audio.sound != TabSound::Silent).peekable();
        sounded.peek()?;
        Some(sounded.all(|t| t.audio.muted))
    }
}
