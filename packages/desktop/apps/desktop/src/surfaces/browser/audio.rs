//! Sound from the browser's pages for the rest of the app: Settings › Browser's mute rules handed to
//! the host, which session's pages you hear now (the sidebar's speaker), and muting them.

use browser_pane::audio::{AudioPrefs, TabSound};
use opencode_kit::servers::ServerKey;

use super::host::BrowserSurfaceHost;

/// Heard-tab stamp when no browser page is currently audible (matches `HEARD`'s default `0` and
/// `wasm32`'s stub so empty startup never dirties sidebar or tab-strip caches).
pub(super) const EMPTY_HEARD_STAMP: u64 = 0;

/// Hands `plugin.browser/preferences`' mute rules to the host after a store write.
pub(crate) fn sync_browser_audio_prefs(app: &mut dyn BrowserSurfaceHost) {
    let store_gen = app.store_generation();
    if app.browser_untracked().audio_prefs_gen == Some(store_gen) {
        return;
    }
    let prefs = AudioPrefs {
        mute_agent: app.browser_pref_bool("muteAgent", true),
        mute_hidden: app.browser_pref_bool("muteHidden", false),
    };
    let b = app.browser_mut();
    b.audio_prefs_gen = Some(store_gen);
    if b.host.audio_prefs() != prefs {
        b.host.set_audio_prefs(prefs);
    }
}

/// Which pages you hear now, as one number, for the views that cache session rows. A
/// tracked read of `HEARD`, so they rebuild when it moves.
pub fn browser_heard_stamp(app: &dyn BrowserSurfaceHost) -> u64 {
    app.heard_stamp()
}

/// Moves `HEARD` after a poll when the pages you hear changed, answering whether it did: the
/// browser's own updates redraw only its plugin, not the tab strip or the sidebar.
pub(crate) fn note_browser_heard(app: &mut dyn BrowserSurfaceHost) -> bool {
    let stamp = {
        let b = app.browser_untracked();
        let host = &b.host;
        let tabs = host.tabs();
        if tabs.is_empty() {
            EMPTY_HEARD_STAMP
        } else {
            let browser_cell = super::poll_fast::effective_browser_cell(app);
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
        }
    };
    if app.heard_stamp_untracked() == stamp {
        return false;
    }
    app.set_heard_stamp(stamp);
    true
}

/// The first page of session `(server, sid)` you hear now, for the sidebar's speaker.
pub fn session_browser_heard(
    app: &dyn BrowserSurfaceHost,
    server: &ServerKey,
    sid: &str,
) -> Option<u64> {
    let b = app.browser_untracked();
    b.tabs_for(server, sid)?.iter().copied().find(|&id| b.host.tab_heard(id))
}

/// Opens page `id`'s session and selects its tab there.
pub fn reveal_browser_tab(app: &mut dyn BrowserSurfaceHost, id: u64, tx: &mut rune::Tx) {
    let Some((server, sid)) =
        super::openers::browser_tab_owner(app, id).map(|(k, s)| (k.clone(), s.to_owned()))
    else {
        return;
    };
    app.open_session_tab(&server, &sid, tx);
    app.reveal_tab_in_pane(&server, &sid, id, tx);
}

/// Unmute only pages showing a muted speaker; leave silent agent pages alone.
pub fn set_session_browser_muted(
    app: &mut dyn BrowserSurfaceHost,
    server: &ServerKey,
    sid: &str,
    muted: bool,
) {
    let Some(ids) = app.browser().tabs_for(server, sid).map(|s| s.to_vec()) else {
        return;
    };
    for id in ids {
        let host = &mut app.browser_mut().host;
        if muted
            || host
                .tab(id)
                .is_some_and(|t| t.audio.mark() == browser_pane::audio::AudioMark::Muted)
        {
            host.set_tab_muted(id, muted);
        }
    }
}

/// Once a page of session `(server, sid)` made sound in its current document: whether every such page
/// is muted. `None` while none has.
pub fn session_browser_audio(
    app: &dyn BrowserSurfaceHost,
    server: &ServerKey,
    sid: &str,
) -> Option<bool> {
    let b = app.browser();
    let mut sounded = b
        .tabs_for(server, sid)?
        .iter()
        .filter_map(|&id| b.host.tab(id))
        .filter(|t| t.audio.sound != TabSound::Silent)
        .peekable();
    sounded.peek()?;
    Some(sounded.all(|t| t.audio.muted))
}