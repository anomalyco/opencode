//! Split-safe submodule facades (`unread`, `preferences`, `copy`, `generate_title`,
//! `rename_dialog`, `view`) re-exported from `session::menu` (and `session_menu_view`).
//!
//! Each entrypoint specializes `host` to `App` so callers outside `session/menu` keep their exact
//! call sites without unsizing `App` into `dyn SessionMenuHost` on split `wasm32`.

#![deny(unsafe_code)]

/// Split-safe facade for `opencode_feature_session_menu::unread`.
pub mod unread {
    pub use opencode_feature_session_menu::unread::current_generation;
    #[cfg(feature = "perf-monitor")]
    pub use opencode_feature_session_menu::unread::estimated_bytes;
    use opencode_kit::servers::ServerKey;

    use crate::App;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use crate::session::menu::MENUS;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use super::super::unloaded;

    pub fn poll(s: &mut App) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::unread::poll(s) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { unloaded::with_prefs_host(s, opencode_feature_session_menu::unread::poll) }
    }

    pub fn ready(s: &App) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::unread::ready(s) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { s.kernel.slots.get(&MENUS).unread_generation() != 0 }
    }

    pub fn manual(s: &App, server: &ServerKey, id: &str) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::unread::manual(s, server, id) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { unloaded::manual_unread(s, server, id) }
    }

    pub fn set(s: &mut App, server: &ServerKey, root: &str, on: bool) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::unread::set(s, server, root, on); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { unloaded::with_prefs_host(s, |h| opencode_feature_session_menu::unread::set(h, server, root, on)); }
    }

    pub fn read(s: &mut App, id: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::unread::read(s, id); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { unloaded::with_prefs_host(s, |h| opencode_feature_session_menu::unread::read(h, id)); }
    }
}

/// Split-safe facade for `opencode_feature_session_menu::preferences`.
pub mod preferences {
    #[cfg(feature = "perf-monitor")]
    pub use opencode_feature_session_menu::preferences::estimated_bytes;
    pub use opencode_feature_session_menu::preferences::{
        Kind, current_generation, has_hidden, has_hidden_until_reply, hidden, hidden_at,
        hidden_until, muted, timed_hide_due,
    };
    use opencode_kit::servers::ServerKey;

    use crate::App;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use super::super::unloaded;

    pub fn poll(s: &mut App) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::poll(s) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { unloaded::with_prefs_host(s, opencode_feature_session_menu::preferences::poll) }
    }

    pub fn silenced(s: &App, server: &ServerKey, id: &str) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::silenced(s, server, id) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { muted(server, id) || muted(server, App::root_of(s, id)) }
    }

    pub fn update(s: &mut App, kind: Kind, server: &ServerKey, id: &str, on: bool) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::update(s, kind, server, id, on); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { unloaded::with_prefs_host(s, |h| opencode_feature_session_menu::preferences::update(h, kind, server, id, on)); }
    }

    pub fn hide_until_reply(s: &mut App, server: &ServerKey, id: &str, active_ms: i64) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::hide_until_reply(s, server, id, active_ms); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { unloaded::with_prefs_host(s, |h| opencode_feature_session_menu::preferences::hide_until_reply(h, server, id, active_ms)); }
    }

    pub fn hide_until(s: &mut App, server: &ServerKey, id: &str, until_ms: i64) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::hide_until(s, server, id, until_ms); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { unloaded::with_prefs_host(s, |h| opencode_feature_session_menu::preferences::hide_until(h, server, id, until_ms)); }
    }

    pub fn show_again(s: &mut App, server: &ServerKey, id: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::show_again(s, server, id); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { unloaded::with_prefs_host(s, |h| opencode_feature_session_menu::preferences::show_again(h, server, id)); }
    }

    pub fn show_expired(s: &mut App, now_ms: i64) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::show_expired(s, now_ms) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { unloaded::with_prefs_host(s, |h| opencode_feature_session_menu::preferences::show_expired(h, now_ms)) }
    }

    pub fn forget(s: &mut App, server: &ServerKey, id: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::forget(s, server, id); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { unloaded::with_prefs_host(s, |h| opencode_feature_session_menu::preferences::forget(h, server, id)); }
    }
}

/// Split-safe facade for `opencode_feature_session_menu::copy`.
pub mod copy {
    use opencode_feature_session_menu::Line;
    use opencode_kit::servers::ServerKey;

    use crate::App;

    pub fn submenu(s: &App, server: &ServerKey, id: &str) -> Option<Line> {
        super::super::copy_submenu(s, server, id)
    }
}

/// Split-safe facade for `opencode_feature_session_menu::generate_title`.
pub mod generate_title {
    use opencode_kit::servers::ServerKey;

    use crate::App;

    pub fn regenerate(s: &mut App, server: &ServerKey, id: &str) {
        super::super::regenerate_title(s, server, id);
    }
}

/// Split-safe facade for `opencode_feature_session_menu::rename_dialog`.
pub mod rename_dialog {
    use opencode_feature_session_menu::Target;

    use crate::App;

    pub fn open(s: &mut App, t: &Target) {
        super::super::open_rename_dialog(s, t, None);
    }
}

/// Split-safe facade for `opencode_feature_session_menu::view` (re-exported as `session_menu_view`).
pub mod view {
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    use opencode_feature_session_menu::Line;
    use opencode_feature_session_menu::Target;
    use rune::{El, TextStyle};
    use session_view::palette::Pal;

    use crate::App;

    pub fn field(s: &App, p: &Pal, target: &Target, style: TextStyle) -> Option<El> {
        super::super::view_field(s, p, target, style)
    }

    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub fn preview(s: &App, p: &Pal, key: &str, lines: &[Line], hot: Option<&str>) -> El {
        super::super::view_preview(s, p, key, lines, hot)
    }
}
