//! Split-safe submodule facades (`unread`, `preferences`, `copy`, `generate_title`,
//! `rename_dialog`, `view`) re-exported from `session::menu` (and `session_menu_view`).
//!
//! Each entrypoint specializes `host` to `App` so callers outside `session/menu` keep their exact
//! call sites without forming a `SessionMenuHost` trait object on split `wasm32`.

#![deny(unsafe_code)]

/// Split-safe facade for `opencode_feature_session_menu::unread`.
pub mod unread {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use opencode_feature_session_menu::unread::{ReadOp, StoreOp};
    pub use opencode_feature_session_menu::unread::{current_generation, marked};
    #[cfg(feature = "perf-monitor")]
    pub use opencode_feature_session_menu::unread::estimated_bytes;
    use opencode_kit::servers::ServerKey;

    use crate::App;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use crate::session::menu::MENUS;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use super::super::unloaded;

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn dispatch_store(s: &mut App, op: StoreOp<'_>) {
        match op {
            StoreOp::Poll => {
                poll(s);
            }
            StoreOp::Write { namespace, key, value } => {
                crate::storage::set_json(namespace, key, value);
            }
            StoreOp::TouchPeers => crate::windows::peer::touch(s),
            StoreOp::Send { server, root, on } => {
                crate::servers::runtime::with_server(s, server, |s| {
                    s.write_quiet(opencode_kit::client::Write::MarkUnread { session: root.to_owned(), on }).ok();
                });
            }
        }
    }

    pub fn poll(s: &mut App) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::unread::poll(s) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let storage_ready = crate::storage::is_ready();
            let boot_readable = storage_ready || crate::storage::boot_packet().is_some();
            let mut generation = s.kernel.slots.get(&MENUS).unread_generation();
            if !opencode_feature_session_menu::unread::poll_with(
                &mut generation,
                storage_ready,
                boot_readable,
                &mut crate::storage::json,
            ) {
                return false;
            }
            opencode_feature_session_menu::unread::set_generation(
                s.kernel.slots.get_mut(&MENUS),
                generation,
            );
            true
        }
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

    /// Keeps what `server` said of `root`'s mark; `true` when it changed.
    pub fn landed(s: &mut App, server: &ServerKey, root: &str, on: bool) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::unread::landed(s, server, root, on) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { opencode_feature_session_menu::unread::landed_with(server, root, on, &mut |op| dispatch_store(s, op)) }
    }

    pub fn set(s: &mut App, server: &ServerKey, root: &str, on: bool) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::unread::set(s, server, root, on); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            opencode_feature_session_menu::unread::set_with(
                server,
                root,
                on,
                &mut |op| dispatch_store(s, op),
            );
        }
    }

    pub fn read(s: &mut App, id: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::unread::read(s, id); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let root = App::root_of(s, id).to_owned();
            let server = crate::servers::runtime::active(s).clone();
            opencode_feature_session_menu::unread::read_with(&server, &root, &mut |op| match op {
                ReadOp::Store(store) => dispatch_store(s, store),
                ReadOp::MarkViewed(root_id) => crate::session_viewed::mark(s, root_id),
            });
        }
    }
}

/// Split-safe facade for `opencode_feature_session_menu::preferences`.
pub mod preferences {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use opencode_feature_session_menu::preferences::StoreOp;
    #[cfg(feature = "perf-monitor")]
    pub use opencode_feature_session_menu::preferences::estimated_bytes;
    pub use opencode_feature_session_menu::preferences::{
        Kind, current_generation, has_hidden, has_hidden_until_reply, hidden, hidden_at,
        hidden_until, hides, muted, marks_shared, muted_ids, timed_hide_due,
    };
    use opencode_kit::model::SessionMute;
    use opencode_kit::servers::ServerKey;

    use crate::App;
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    use crate::session::menu::MENUS;

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn dispatch_store(s: &mut App, op: StoreOp<'_>) {
        match op {
            StoreOp::Poll => {
                poll(s);
            }
            StoreOp::Write { namespace, key, value } => {
                crate::storage::set_json(namespace, key, value);
            }
            StoreOp::TouchPeers => crate::windows::peer::touch(s),
            StoreOp::SendMute { server, id, on } => {
                let write = opencode_kit::client::Write::Mute { session: id.to_owned(), on };
                if !marks_shared(server) {
                    crate::servers::runtime::with_server(s, server, |s| s.write_quiet(write).ok());
                } else if crate::servers::runtime::with_server(s, server, |s| s.write(write)) == Some(false) {
                    mute_failed(s, server, id, on);
                }
            }
        }
    }

    pub fn poll(s: &mut App) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::poll(s) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let storage_ready = crate::storage::is_ready();
            let boot_readable = storage_ready || crate::storage::boot_packet().is_some();
            let mut generation = s.kernel.slots.get(&MENUS).preferences_generation();
            if !opencode_feature_session_menu::preferences::poll_with(
                &mut generation,
                storage_ready,
                boot_readable,
                &mut crate::storage::json,
            ) {
                return false;
            }
            opencode_feature_session_menu::preferences::set_generation(
                s.kernel.slots.get_mut(&MENUS),
                generation,
            );
            true
        }
    }

    pub fn silenced(s: &App, server: &ServerKey, id: &str) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::silenced(s, server, id) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { muted(server, id) || muted(server, App::root_of(s, id)) }
    }

    /// Keeps what `server` said of session `id`'s mute; `true` when it changed.
    pub fn mute_landed(s: &mut App, server: &ServerKey, id: &str, mute: SessionMute, until: Option<i64>) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::mute_landed(s, server, id, mute, until) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { opencode_feature_session_menu::preferences::mute_landed_with(server, id, mute, until, &mut |op| dispatch_store(s, op)) }
    }

    /// The server didn't take `id`'s mute (`on`) or unmute: it shows as it was.
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub fn mute_failed(s: &mut App, server: &ServerKey, id: &str, on: bool) {
        if !marks_shared(server) {
            return;
        }
        mute_landed(s, server, id, if on { SessionMute::Off } else { SessionMute::On }, None);
    }

    /// Notes that `server` has the mutes and unread marks this app kept before it could.
    pub fn set_marks_shared(s: &mut App, server: &ServerKey) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::set_marks_shared(s, server); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { opencode_feature_session_menu::preferences::set_marks_shared_with(server, &mut |op| dispatch_store(s, op)); }
    }

    pub fn update(s: &mut App, kind: Kind, server: &ServerKey, id: &str, on: bool) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::update(s, kind, server, id, on); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            opencode_feature_session_menu::preferences::update_with(
                kind,
                server,
                id,
                on,
                &mut |op| dispatch_store(s, op),
            );
        }
    }

    pub fn hide_until_reply(s: &mut App, server: &ServerKey, id: &str, active_ms: i64) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::hide_until_reply(s, server, id, active_ms); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            opencode_feature_session_menu::preferences::hide_until_reply_with(
                server,
                id,
                active_ms,
                &mut |op| dispatch_store(s, op),
            );
        }
    }

    pub fn hide_until(s: &mut App, server: &ServerKey, id: &str, until_ms: i64) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::hide_until(s, server, id, until_ms); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            opencode_feature_session_menu::preferences::hide_until_with(
                server,
                id,
                until_ms,
                &mut |op| dispatch_store(s, op),
            );
        }
    }

    pub fn show_again(s: &mut App, server: &ServerKey, id: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::show_again(s, server, id); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            opencode_feature_session_menu::preferences::show_again_with(
                server,
                id,
                &mut |op| dispatch_store(s, op),
            );
        }
    }

    pub fn show_expired(s: &mut App, now_ms: i64) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::show_expired(s, now_ms) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            opencode_feature_session_menu::preferences::show_expired_with(
                now_ms,
                &mut |op| dispatch_store(s, op),
            )
        }
    }

    /// Hides exactly `hides` on `server`, as its shared sidebar says; `true` when that changed
    /// something.
    pub fn hides_landed(s: &mut App, server: &ServerKey, hides: &std::collections::BTreeMap<String, opencode_sidebar::Hide>) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::hides_landed(s, server, hides) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { opencode_feature_session_menu::preferences::hides_landed_with(server, hides, &mut |op| dispatch_store(s, op)) }
    }

    pub fn forget(s: &mut App, server: &ServerKey, id: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { opencode_feature_session_menu::preferences::forget(s, server, id); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            opencode_feature_session_menu::preferences::forget_with(
                server,
                id,
                &mut |op| dispatch_store(s, op),
            );
        }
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

/// Split-safe facade for `opencode_feature_session_menu::export`: the two-item submenu is built
/// locally so the export implementation (Markdown rendering and export I/O) stays behind the
/// `session_menu` split chunk on split `wasm32`.
pub mod export {
    use opencode_feature_session_menu::Line;
    use opencode_ui::popup::{self, Menu};

    pub fn submenu(enabled: bool) -> Line {
        let sub = Menu::new(opencode_i18n::t!("common.export"))
            .min_width(164.0)
            .item(popup::Item::new("export:json", opencode_i18n::t!("rune.session.exportJson")).enabled(enabled))
            .item(popup::Item::new("export:markdown", opencode_i18n::t!("rune.session.exportMarkdown")).enabled(enabled));
        Line::Sub { id: "export-menu".into(), title: opencode_i18n::t!("common.export").into(), enabled, menu: sub }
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
