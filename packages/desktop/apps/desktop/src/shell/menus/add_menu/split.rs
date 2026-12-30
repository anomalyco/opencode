//! Lazy WebAssembly code-splitting boundary (`#[rune::split("add_menu")]`) for the composer `+`
//! add-menu popover, open-menu keyboard navigation, plugin item assembly, and `/command` / `!shell`
//! submission and `PendingExec` settlement/restore logic.
//!
//! Lightweight state types (`Item`, `Menu`, `Close`, `MenuEvent`, `MenuEffect`, `step_menu`,
//! `AddMenu`, `ADD_MENU`), `has_composer`, `choose_add`, shell-mode transitions (`composer_mode`,
//! `enter_shell`, `exit_shell`, `composer_typed`), closed-menu `add_key` paths (`Bind::Attach` and
//! shell Escape/Backspace), the three Frame-0 toolbar widgets (`trigger`, `shell_hidden`,
//! `exit_shell_button`), and non-command draft promotion (`promote_draft_only`) stay eager in
//! `main.wasm`. On native desktop and unsplit web builds, [`eager_module`] returns the initialized
//! `Copy` vtable synchronously in zero frames via `OnceLock`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod lazy;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod pending;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_kernel::Slot;
use opencode_kit::client::Prompt;
use opencode_kit::wire_error::WireError;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::split::{SplitSlot, slot};
use rune::{El, KeyEvent, Tx};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use super::{ADD_MENU, Menu};
use super::{Close, ExecOrigin, Item, MenuEvent};
use crate::App;
use crate::palette::Pal;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::surfaces::split::LoadPhase;

/// Per-window split loader slot and deferred request state (`0` new `App` fields; populated lazily
/// via `get_or_default_mut_untracked` so `attachments.rs` requires no registration edit).
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
static ADD_MENU_SPLIT: Slot<AddMenuSplit> = Slot::new_untracked_mut();

/// `Copy` vtable of plain function pointers returned across `#[rune::split("add_menu")]`.
#[derive(Clone, Copy)]
pub(super) struct AddMenuModule {
    add_menu: fn(&mut App, MenuEvent, &mut Tx),
    open_add_menu: fn(&mut App, bool, &mut Tx),
    close_add_menu: fn(&mut App, Close, &mut Tx),
    open_menu_key: fn(&mut App, Option<Item>, &KeyEvent, &mut Tx) -> bool,
    menu: fn(&App, &Pal) -> Option<[El; 2]>,
    send_command: fn(&mut App, Prompt, ExecOrigin, bool, &mut Tx) -> Option<String>,
    submit_shell: fn(&mut App, bool, &mut Tx),
    promote_created: fn(&mut App, Option<&str>, &str, &str, &mut Tx) -> bool,
    confirm_pending_exec: fn(&mut App, &str) -> bool,
    fail_pending_exec_in: fn(&mut App, &str, &str, &WireError) -> bool,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
struct AddMenuSplit {
    slot: SplitSlot<AddMenuModule>,
    lazy: lazy::State,
    phase: LoadPhase,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl Default for AddMenuSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_add_menu_module).with_wake_key(lazy::ADD_MENU_WAKE_KEY),
            lazy: lazy::State::default(),
            phase: LoadPhase::Idle,
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod loader {
    use super::{AddMenuModule, build_module};

    #[rune::split("add_menu")]
    pub(super) async fn load_add_menu_module() -> AddMenuModule {
        build_module()
    }
}

fn build_module() -> AddMenuModule {
    AddMenuModule {
        add_menu: App::add_menu_impl,
        open_add_menu: App::open_add_menu_impl,
        close_add_menu: App::close_add_menu_impl,
        open_menu_key: App::open_menu_key_impl,
        menu: super::menu_impl,
        send_command: App::send_command_impl,
        submit_shell: App::submit_shell_impl,
        promote_created: App::promote_created_impl,
        confirm_pending_exec: App::confirm_pending_exec_impl,
        fail_pending_exec_in: App::fail_pending_exec_in_impl,
    }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn eager_module() -> AddMenuModule {
    static MOD: OnceLock<AddMenuModule> = OnceLock::new();
    *MOD.get_or_init(build_module)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
fn ready_module(s: &App) -> Option<AddMenuModule> {
    let st = s.kernel.slots.try_untracked(&ADD_MENU_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

pub(super) fn add_menu(s: &mut App, event: MenuEvent, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().add_menu)(s, event, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        match event {
            MenuEvent::Opened { .. } => {
                lazy::discard_pending_open(s, Some(tx));
                (m.add_menu)(s, event, tx);
            }
            MenuEvent::Closed(why) if !s.kernel.slots.get(&ADD_MENU).open() => {
                lazy::cancel_pending_open(s, why, tx);
            }
            MenuEvent::Closed(_) => {
                lazy::discard_pending_open(s, Some(tx));
                (m.add_menu)(s, event, tx);
            }
            MenuEvent::Lit(_) | MenuEvent::Step(_) => (m.add_menu)(s, event, tx),
        }
    } else {
        match event {
            MenuEvent::Opened { keyboard } => lazy::request_open(s, keyboard, false, false, tx),
            MenuEvent::Closed(why) => lazy::cancel_pending_open(s, why, tx),
            MenuEvent::Lit(_) | MenuEvent::Step(_) => {}
        }
    }
}

pub(super) fn open_add_menu(s: &mut App, keyboard: bool, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().open_add_menu)(s, keyboard, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        lazy::discard_pending_open(s, Some(tx));
        (m.open_add_menu)(s, keyboard, tx);
    } else {
        lazy::request_open(s, keyboard, true, true, tx);
    }
}

pub(super) fn close_add_menu(s: &mut App, why: Close, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().close_add_menu)(s, why, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) && s.kernel.slots.get(&ADD_MENU).open() {
        lazy::discard_pending_open(s, Some(tx));
        (m.close_add_menu)(s, why, tx);
    } else {
        lazy::cancel_pending_open(s, why, tx);
    }
}

pub(super) fn open_menu_key(s: &mut App, active: Option<Item>, ev: &KeyEvent, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().open_menu_key)(s, active, ev, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.open_menu_key)(s, active, ev, tx)
    } else if ev.key == rune::Key::Escape {
        lazy::discard_all_pending(s, Some(tx));
        let keyboard = match s.kernel.slots.get(&ADD_MENU).menu {
            Menu::Open { keyboard, .. } => keyboard,
            Menu::Closed => false,
        };
        s.kernel.slots.get_mut(&ADD_MENU).menu = Menu::Closed;
        s.composer.focused = false;
        tx.instant();
        tx.focus("add", keyboard);
        true
    } else {
        let _unused = active;
        false
    }
}

pub(super) fn menu(s: &App, p: &Pal) -> Option<[El; 2]> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().menu)(s, p)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    ready_module(s).and_then(|m| (m.menu)(s, p))
}

pub(super) fn send_command(s: &mut App, prompt: Prompt, origin: ExecOrigin, alternate: bool, tx: &mut Tx) -> Option<String> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().send_command)(s, prompt, origin, alternate, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        if origin != ExecOrigin::Comment {
            lazy::discard_all_pending(s, Some(tx));
        }
        (m.send_command)(s, prompt, origin, alternate, tx)
    } else if origin == ExecOrigin::Comment {
        lazy::request_comment(s, prompt, alternate, tx)
    } else {
        lazy::request_command(s, prompt, alternate, tx);
        None
    }
}

pub(super) fn submit_shell(s: &mut App, alternate: bool, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (eager_module().submit_shell)(s, alternate, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        lazy::discard_all_pending(s, Some(tx));
        (m.submit_shell)(s, alternate, tx);
    } else {
        lazy::request_shell(s, alternate, tx);
    }
}

pub(super) fn promote_created(
    s: &mut App,
    req_id: Option<&str>,
    session: &str,
    directory: &str,
    tx: &mut Tx,
) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().promote_created)(s, req_id, session, directory, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = ready_module(s) {
        (m.promote_created)(s, req_id, session, directory, tx)
    } else {
        let _unused = req_id;
        // `pending_exec` is only populated by `send_command_impl` or `submit_shell_impl`,
        // both of which live inside the `add_menu` chunk.
        s.promote_draft_only(session, directory, tx);
        true
    }
}

pub(super) fn confirm_pending_exec(s: &mut App, id: &str) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().confirm_pending_exec)(s, id)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    ready_module(s).is_some_and(|m| (m.confirm_pending_exec)(s, id))
}

pub(super) fn fail_pending_exec_in(
    s: &mut App,
    session: &str,
    id: &str,
    error: &WireError,
) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (eager_module().fail_pending_exec_in)(s, session, id, error)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    ready_module(s).is_some_and(|m| (m.fail_pending_exec_in)(s, session, id, error))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn cancel_on_escape(s: &mut App, tx: &mut Tx) -> bool {
    lazy::cancel_on_escape(s, tx)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn discard_pending_open(s: &mut App) {
    lazy::discard_pending_open(s, None);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn has_pending_open(s: &App) -> bool {
    s.kernel.slots.try_untracked(&ADD_MENU_SPLIT).is_some_and(|st| st.lazy.has_pending_open())
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn observe_trigger(s: &App) {
    lazy::observe_trigger(s);
}
