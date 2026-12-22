//! Thin `wasm32` forwarders for `detail` and `delete_dialog` inside the `automations` chunk.
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-automations` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `detail` and `delete_dialog` now load with `automations` (or synchronously before Frame 0 on
//! unsplit web builds), so the host installs the six erased [`AutomationsHost`] callbacks once via
//! [`install_for`] while the remaining helpers forward directly to their crate-local
//! implementations.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_kit::model::{AutomationAction, AutomationInfo};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use rune::{Color, Cx, Direction, El, Icon, TextStyle, Tx, el};
use rune_kit::Button;

use crate::detail::EntryAction;
use crate::parts::{self, Section};
use crate::source::{self, Entry, Operation};
use crate::{AutomationsHost, delete_dialog, detail, edit, format, list};

type AsHostFn = fn(&dyn Any) -> Option<&dyn AutomationsHost>;
type AsHostMutFn = fn(&mut dyn Any) -> Option<&mut dyn AutomationsHost>;
type SessionLinkFn = fn(&Pal, &str, ServerKey, &str, String, TextStyle) -> El;
type CopyPathButtonFn = fn(&dyn Any, &Pal, &str, String, String) -> El;
type RenderSectionFn = fn(Section, &dyn Any, &Pal, &str) -> El;
type EntryActionFn = fn(&mut dyn AutomationsHost, &Entry, EntryAction, &mut Tx);
type WireEntryButtonFn = fn(Button, &Rc<Entry>, EntryAction, EntryActionFn) -> Button;

#[derive(Clone, Copy)]
struct HostOps {
    as_host: AsHostFn,
    as_host_mut: AsHostMutFn,
    session_link: SessionLinkFn,
    copy_path_button: CopyPathButtonFn,
    render_section: RenderSectionFn,
    wire_entry_button: WireEntryButtonFn,
}

thread_local! {
    static HOST_OPS: Cell<Option<HostOps>> = const { Cell::new(None) };
}

fn as_host_impl<H: AutomationsHost + 'static>(host: &dyn Any) -> Option<&dyn AutomationsHost> {
    host.downcast_ref::<H>().map(|s| s as &dyn AutomationsHost)
}

fn as_host_mut_impl<H: AutomationsHost + 'static>(
    host: &mut dyn Any,
) -> Option<&mut dyn AutomationsHost> {
    host.downcast_mut::<H>().map(|s| s as &mut dyn AutomationsHost)
}

fn copy_path_button_impl<H: AutomationsHost + 'static>(
    host: &dyn Any,
    p: &Pal,
    id: &str,
    shown: String,
    full_path: String,
) -> El {
    match host.downcast_ref::<H>() {
        Some(s) => parts::copy_path_button(s, p, id, shown, full_path),
        None => el(),
    }
}

fn render_section_impl<H: AutomationsHost + 'static>(
    section: Section,
    host: &dyn Any,
    p: &Pal,
    id: &str,
) -> El {
    match host.downcast_ref::<H>() {
        Some(s) => section.render(s, p, id),
        None => el(),
    }
}

fn wire_entry_button_impl<H: AutomationsHost + 'static>(
    btn: Button,
    target: &Rc<Entry>,
    action: EntryAction,
    run: EntryActionFn,
) -> Button {
    let target = Rc::clone(target);
    btn.on_press(move |s: &mut H, tx: &mut Tx| run(s, &target, action, tx))
}

/// Installs the erased [`AutomationsHost`] callbacks used by `detail` and `delete_dialog` on
/// `wasm32` (idempotent; first install wins).
#[inline(never)]
pub fn install_for<H: AutomationsHost + 'static>() {
    if HOST_OPS.get().is_none() {
        HOST_OPS.set(Some(HostOps {
            as_host: as_host_impl::<H>,
            as_host_mut: as_host_mut_impl::<H>,
            session_link: parts::session_link::<H>,
            copy_path_button: copy_path_button_impl::<H>,
            render_section: render_section_impl::<H>,
            wire_entry_button: wire_entry_button_impl::<H>,
        }));
    }
}

#[inline]
pub(crate) fn note_inspector_hidden() {}

#[inline]
pub(crate) fn note_delete_closed() {}

#[inline]
pub(crate) fn inspector<H: AutomationsHost + 'static>(
    s: &H,
    p: &Pal,
    entry: &Rc<Entry>,
    multi_project: bool,
    width: f32,
) -> El {
    detail::inspector_any::<H>(s, p, entry, multi_project, width)
}

#[inline]
pub(crate) fn delete_dialog_view<H: AutomationsHost + 'static>(
    s: &H,
    p: &Pal,
    cx: &Cx<H>,
) -> Vec<El> {
    delete_dialog::view_any(s, p, cx)
}

#[inline]
pub(crate) fn as_host(host: &dyn Any) -> Option<&dyn AutomationsHost> {
    HOST_OPS.get().and_then(|ops| (ops.as_host)(host))
}

#[inline]
pub(crate) fn with_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn AutomationsHost)) {
    if let Some(h) = HOST_OPS.get().and_then(|ops| (ops.as_host_mut)(host)) {
        f(h);
    }
}

#[inline]
pub(crate) fn session_link(
    p: &Pal,
    key: &str,
    server: ServerKey,
    id: &str,
    title: String,
    font: TextStyle,
) -> El {
    match HOST_OPS.get() {
        Some(ops) => (ops.session_link)(p, key, server, id, title, font),
        None => el(),
    }
}

#[inline]
pub(crate) fn copy_path_button(
    host: &dyn Any,
    p: &Pal,
    id: &str,
    shown: String,
    full_path: String,
) -> El {
    match HOST_OPS.get() {
        Some(ops) => (ops.copy_path_button)(host, p, id, shown, full_path),
        None => el(),
    }
}

#[inline]
pub(crate) fn render_section(section: Section, host: &dyn Any, p: &Pal, id: &str) -> El {
    match HOST_OPS.get() {
        Some(ops) => (ops.render_section)(section, host, p, id),
        None => el(),
    }
}

#[inline]
pub(crate) fn wire_entry_button(
    btn: Button,
    target: &Rc<Entry>,
    action: EntryAction,
    run: EntryActionFn,
) -> Button {
    match HOST_OPS.get() {
        Some(ops) => (ops.wire_entry_button)(btn, target, action, run),
        None => btn,
    }
}

#[inline]
pub(crate) fn find_entry(
    s: &dyn AutomationsHost,
    key: &str,
    server: &ServerKey,
    id: &str,
) -> Option<Rc<Entry>> {
    source::entries(s)
        .iter()
        .find(|e| e.key == key && e.server == *server && e.row.id == id)
        .map(Rc::clone)
}

#[inline]
pub(crate) fn is_running(s: &dyn AutomationsHost, entry: &Entry) -> bool {
    source::is_running(s, entry)
}

#[inline]
pub(crate) fn action_icon(action: &AutomationAction) -> &'static Icon {
    list::action_icon(action)
}

#[inline]
pub(crate) fn entry_action_body(entry: &Entry) -> Rc<str> {
    entry.action_body()
}

#[inline]
pub(crate) fn rule(p: &Pal) -> El {
    parts::rule(p)
}

#[inline]
pub(crate) fn selectable_text(body: Rc<str>, style: TextStyle, color: Color, dir: Direction) -> El {
    parts::selectable_text(body, style, color, dir)
}

#[inline]
pub(crate) fn at_trigger_instant(row: &AutomationInfo) -> Option<i64> {
    format::at_trigger_instant(row)
}

#[inline]
pub(crate) fn format_date(at_ms: i64) -> String {
    format::format_date(at_ms)
}

#[inline]
pub(crate) fn instant_zone_tooltip(at_ms: i64, tz: &str) -> (String, Option<String>) {
    format::instant_zone_tooltip(at_ms, tz)
}

#[inline]
pub(crate) fn relative_time(at_ms: i64, now_ms: i64) -> String {
    format::relative_time(at_ms, now_ms)
}

#[inline]
pub(crate) fn edit_open(s: &mut dyn AutomationsHost, entry: &Entry) {
    edit::open(s, entry);
}

#[inline]
pub(crate) fn cancel_delete(s: &mut dyn AutomationsHost, tx: &mut Tx) -> bool {
    crate::cancel_delete(s, tx)
}

#[inline]
pub(crate) fn ask_delete(
    s: &mut dyn AutomationsHost,
    key: String,
    server: ServerKey,
    id: String,
    name: String,
) {
    crate::ask_delete(s, key, server, id, name);
}

#[inline]
pub(crate) fn confirm_delete(
    s: &mut dyn AutomationsHost,
    key: &str,
    server: &ServerKey,
    id: &str,
    tx: &mut Tx,
) {
    crate::confirm_delete(s, key, server, id, tx);
}

#[inline]
pub(crate) fn run_mutate(s: &mut dyn AutomationsHost, entry: &Entry, op: Operation, tx: &mut Tx) {
    source::mutate(s, entry, op, tx);
}
