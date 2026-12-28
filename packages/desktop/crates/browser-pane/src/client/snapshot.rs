//! Engine `TabSnapshot` reconciliation, favicon bfcache hydration, and scroll-cursor deferral.

use std::collections::HashMap;
use std::sync::PoisonError;

use crate::find::FindEvent;
use crate::frame;
use crate::prompts::{BlockedGuardReason, TabDriver, TabPromptState};
use crate::protocol::{HostMsg, PreviewKindTag, TabSnapshot};
use crate::residency::{ResidencyEvent, step};
use crate::scroll_cursor::{ScrollCursor, ScrollCursorEffect, ScrollCursorEvent};
use crate::site_zoom::site_of;

use super::{BrowserHost, BrowserTab};

fn cache_url_favicon(url_favs: &mut HashMap<String, String>, url: &str, fav: Option<&String>) {
    if let Some(fav) = fav
        && !url.is_empty()
        && url != "about:blank"
    {
        if url_favs.get(url).is_some_and(|cur| cur == fav) {
            return;
        }
        if url_favs.len() >= 32 && !url_favs.contains_key(url) {
            url_favs.clear();
        }
        url_favs.insert(url.to_owned(), fav.clone());
    }
}

impl BrowserHost {
    pub(crate) fn upsert_tab(&mut self, snap: TabSnapshot) -> bool {
        if !snap.loading && (snap.url.starts_with("http") || snap.url.starts_with("file:")) {
            rune::marks::mark("browser.page.loaded");
        }
        self.next_tab_id = self.next_tab_id.max(snap.tab_id + 1);
        let want_zoom = self.site_zoom.get(&snap.url);
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == snap.tab_id) {
            // Ignore late in-flight engine snapshots after a tab has been hibernated so it never
            // resurrects into a zombie with `has_engine_tab == true`.
            if t.residency.is_hibernated() && !t.has_engine_tab {
                return false;
            }
            // While an `http(s)` navigation is held behind startup DNR filter readiness, the
            // engine paints an initial `about:blank` shell; keep the tab showing its target URL
            // and spinner so the address bar never flickers.
            if self.extensions.filter_gate.is_holding(snap.tab_id) && snap.url == "about:blank" {
                return false;
            }
            let blank_after_inherited = snap.url.eq_ignore_ascii_case("about:blank")
                && matches!(
                    t.prompts.blocked_guard.reason(),
                    Some(BlockedGuardReason::InheritedPermission { .. })
                );
            let url_changed = t.url != snap.url;
            let is_site = site_of(&snap.url).is_some();
            let new_site = is_site && site_of(&t.url) != site_of(&snap.url);
            let first_confirm = !t.engine_confirmed;
            let was_engine = t.has_engine_tab;
            let preview_changed = snap.preview.is_some() && t.preview != snap.preview;
            let agent_changed = !t.prompts.agent_driven && snap.agent_driven;
            let target_zoom = if is_site && !t.context.is_isolated() { want_zoom } else { t.zoom };
            let zoom_changed = (t.zoom - target_zoom).abs() > 0.001;
            // Isolated tabs (such as MCP Apps) hold their own `t.zoom`; re-apply on first confirm,
            // navigation, or load completion so CEF's initial commit cannot leave them at 1.0.
            let sync_engine_zoom = if is_site && !t.context.is_isolated() {
                new_site || first_confirm || zoom_changed || (snap.zoom - target_zoom).abs() > 0.001
            } else {
                (first_confirm || url_changed || (t.loading && !snap.loading))
                    && ((snap.zoom - target_zoom).abs() > 0.001 || (target_zoom - 1.0).abs() > 0.001)
            };
            let clear_refusal =
                !blank_after_inherited && (url_changed || snap.load_error.is_some()) && t.refusal.is_some();
            t.prompts.on_snapshot_document(snap.document);
            let preserved_notice = blank_after_inherited.then(|| t.prompts.blocked_guard.clone());
            let (cancel_perms, cancel_auth) = if url_changed {
                t.prompts.on_document_committed(&t.url, &snap.url, snap.document == 0)
            } else {
                (Vec::new(), Vec::new())
            };
            if let Some(banner) = preserved_notice {
                t.prompts.blocked_guard = banner;
            }
            let same_origin = !url_changed
                || (snap.url == "about:blank" && t.residency.is_waking())
                || super::residency::same_origin_url(&t.url, &snap.url);
            let keep_title = snap.loading
                && same_origin
                && (snap.title.is_empty() || snap.title == "New tab")
                && !t.title.is_empty()
                && t.title != "New tab";
            let resolved_title = if keep_title { t.title.clone() } else { snap.title };
            let (last_eng_fav, url_favs) = self.tab_favicons.entry(snap.tab_id).or_default();
            let engine_fav_changed = *last_eng_fav != snap.favicon;
            let next_favicon = if engine_fav_changed {
                last_eng_fav.clone_from(&snap.favicon);
                Some(snap.favicon)
            } else if url_changed {
                Some(
                    url_favs
                        .get(&snap.url)
                        .cloned()
                        .or(snap.favicon)
                        .or_else(|| (snap.loading && same_origin).then(|| t.favicon.clone()).flatten()),
                )
            } else {
                None
            };
            // A page that shares its icon with the one before it never reports a changed favicon,
            // so each settled page's icon is kept too, not only the ones that changed.
            if engine_fav_changed || (!url_changed && !snap.loading) {
                let current_fav = next_favicon.as_ref().unwrap_or(&t.favicon);
                cache_url_favicon(url_favs, &snap.url, current_fav.as_ref());
            }
            let audio_changed = t.audio.on_snapshot(snap.document, snap.playback, snap.muted);
            let non_cursor_changed = url_changed
                || audio_changed
                || t.title != resolved_title
                || t.loading != snap.loading
                || t.audible != snap.audible
                || t.can_go_back != snap.can_go_back
                || t.can_go_forward != snap.can_go_forward
                || zoom_changed
                || t.load_error != snap.load_error
                || next_favicon.as_ref().is_some_and(|fav| t.favicon != *fav)
                || clear_refusal
                || !cancel_perms.is_empty()
                || !cancel_auth.is_empty();
            let next_cursor = if non_cursor_changed {
                t.scroll_cursor.step(ScrollCursorEvent::CoalescedCommit);
                Some(snap.cursor)
            } else if t.scroll_cursor == ScrollCursor::Idle {
                Some(snap.cursor)
            } else {
                match t.scroll_cursor.step(ScrollCursorEvent::CursorChanged {
                    cursor: snap.cursor,
                    now: rune::time::Instant::now(),
                }) {
                    ScrollCursorEffect::Apply(c) => Some(c),
                    ScrollCursorEffect::None => None,
                }
            };
            if let Some(c) = next_cursor {
                t.cursor = c;
            }
            // Cursor-only updates push directly to Rune via `BrowserHost::sync_hovered_cursor`
            // (`Tx::set_cursor`) without setting `POLL_UI_CHANGED` or rebuilding `plugin:browser`.
            let changed = non_cursor_changed;
            if clear_refusal {
                t.refusal = None;
            }
            if url_changed {
                t.find.step(FindEvent::DocumentChanged);
            }
            t.url = snap.url;
            t.title = resolved_title;
            t.loading = snap.loading;
            t.audible = snap.audible;
            t.can_go_back = snap.can_go_back;
            t.can_go_forward = snap.can_go_forward;
            t.zoom = target_zoom;
            let keep_artifact_missing = t.load_error.as_deref() == Some("browser.artifact.missing")
                && (t.preview == Some(PreviewKindTag::Artifact)
                    || snap.preview == Some(PreviewKindTag::Artifact));
            t.load_error = if keep_artifact_missing {
                Some("browser.artifact.missing".into())
            } else {
                snap.load_error
            };
            if let Some(favicon) = next_favicon {
                t.favicon = favicon;
            }
            if snap.preview.is_some() {
                t.preview = snap.preview;
            }
            t.prompts.agent_driven |= snap.agent_driven;
            if t.prompts.agent_driven && t.prompts.driver.is_none() {
                t.prompts.driver = Some(TabDriver::Agent);
            }
            t.has_engine_tab = true;
            t.engine_confirmed = true;
            if t.residency.is_waking() {
                let awake = self.visible_tabs.contains(&snap.tab_id) || self.unthrottled_tabs.contains(&snap.tab_id);
                step(
                    &mut t.residency,
                    ResidencyEvent::EngineConfirmed {
                        awake,
                        now: rune::time::Instant::now(),
                    },
                );
            }
            if sync_engine_zoom {
                self.send(HostMsg::SetZoom { tab_id: snap.tab_id, factor: target_zoom });
            }
            for id in cancel_perms {
                self.send(HostMsg::AnswerPermission {
                    tab_id: snap.tab_id,
                    id,
                    allow: false,
                    dismiss: true,
                    persist: false,
                });
            }
            for id in cancel_auth {
                self.send(HostMsg::AnswerAuth { tab_id: snap.tab_id, id, username: None, password: None });
            }
            if first_confirm {
                self.apply_agent_mute(snap.tab_id);
            }
            if first_confirm || !was_engine || audio_changed {
                self.sync_tab_mute(snap.tab_id);
            }
            if !was_engine {
                self.sync_has_tabs();
            }
            if first_confirm || !was_engine {
                self.note_tab_confirmed();
            }
            if changed || first_confirm || !was_engine || preview_changed || agent_changed {
                self.bump_tabs_seq();
            }
            return changed;
        }
        let surface = self
            .surfaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(snap.tab_id)
            .or_default()
            .clone();
        if let Some(w) = &self.waker {
            frame::wake_window(&surface, w);
        }
        // Restore context from engine snapshot (re-attaching cached proxy for `RemoteServer`).
        let mut restored_ctx = snap.context;
        restored_ctx.resolve_cached_proxy(&self.remote_proxies, true, false);
        let is_site = !restored_ctx.is_isolated() && site_of(&snap.url).is_some();
        if is_site {
            self.send(HostMsg::SetZoom { tab_id: snap.tab_id, factor: want_zoom });
        }
        let mut prompts = TabPromptState::default();
        prompts.document = snap.document;
        prompts.agent_driven = snap.agent_driven;
        if snap.agent_driven {
            prompts.driver = Some(TabDriver::Agent);
        }
        if snap.favicon.is_some() && !snap.url.is_empty() && snap.url != "about:blank" {
            let (last, map) = self.tab_favicons.entry(snap.tab_id).or_default();
            last.clone_from(&snap.favicon);
            cache_url_favicon(map, &snap.url, snap.favicon.as_ref());
        }
        super::note_claimed_tab_id(snap.tab_id);
        let residency = self.initial_residency(snap.tab_id);
        let tab_id = snap.tab_id;
        let mut audio = crate::audio::TabAudio::default();
        audio.on_snapshot(snap.document, snap.playback, snap.muted);
        self.tabs.push(BrowserTab {
            id: snap.tab_id,
            url: snap.url,
            title: snap.title,
            loading: snap.loading,
            audible: snap.audible,
            audio,
            can_go_back: snap.can_go_back,
            can_go_forward: snap.can_go_forward,
            zoom: if is_site { want_zoom } else { snap.zoom },
            cursor: snap.cursor,
            scroll_cursor: Default::default(),
            load_error: snap.load_error,
            favicon: snap.favicon,
            preview: snap.preview,
            preview_spec: None,
            refusal: None,
            rejected: 0,
            inspecting: false,
            files: Vec::new(),
            prompts,
            find: Default::default(),
            surface,
            surface_origin: (0.0, 0.0),
            view_zoom: 1.0,
            context: restored_ctx,
            allow_extension_pages: false,
            file_roots: Vec::new(),
            viewport_pt: (800.0, 600.0),
            device: None,
            scale: 2.0,
            sent_resize: None,
            has_engine_tab: true,
            engine_confirmed: true,
            residency,
        });
        self.bump_tabs_seq();
        self.apply_agent_mute(tab_id);
        self.sync_tab_mute(tab_id);
        self.sync_has_tabs();
        self.note_tab_confirmed();
        true
    }
}
