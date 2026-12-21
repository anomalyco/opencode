//! Share prompt restoration and the window's transient rewind notification.
//! A side reversal parks its files under a fresh draft key until the user
//! restores the original exchange or sends an edited question as a branch.

use opencode_kit::prompt::inline_attachment_key;
use rune::{Tracked, Tx};
use serde_json::json;
use session_view::composer::history::Entry;

use super::{SIGNAL, scope};
use crate::App;
use crate::plugin_host::{self, cx, editors, requests, services};
use crate::restore::{Parked, parked::replace_secondary, persist::finish_secondary};
use crate::status_toast::{self, DesktopToastAction, ToastAction};
use services::{HostCtx, Val, arg_data, arg_opt_str, arg_str, arg_u64, json_to_data, json_to_val, method, session};

/// Restore only the side `instance` and reversal `draft` captured by this
/// notification in `app`. The plugin checks both even if a different side
/// tab occupies the editor during the click transaction `tx`.
pub(crate) fn undo_rewind(app: &mut App, instance: &str, draft: &str, tx: &mut Tx) {
    if app.can_write() && let Some(i) = app.plugins.find("btw") {
        let event = json!({"type":"restore", "instance":instance, "draft":draft});
        plugin_host::fire_named(app, i, SIGNAL, json_to_data(&event));
        requests::carry_out(app, tx);
    }
}

/// Bind the side editor and history operations to the private Sessions object
/// `obj` in plugin context `ctx`. No attachment bytes cross the script boundary.
pub(super) fn attach(ctx: &mut HostCtx<'_>, obj: Val) {
    method(ctx, obj, "SidePills", |ctx, args| {
        let index = arg_u64(args, 0)? as usize;
        Ok(cx::with_app(|app| {
            let store = Tracked::untracked(&app.plugins).editors.borrow();
            let edit = store.get("btw", index)?;
            edit.pills().next()?;
            Some(json_to_val(ctx, &Entry::of(edit).json()["pills"]))
        }).flatten().unwrap_or(Val::NULL))
    });
    method(ctx, obj, "SetSideDraft", |ctx, args| {
        let index = arg_u64(args, 0)? as usize;
        if let Some(entry) = Entry::from_json(&arg_data(ctx, args, 1)?.to_json()) {
            editors::set_entry("btw", index, &entry);
        }
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "RestoreSidePrompt", |ctx, args| {
        let server = arg_str(ctx, args, 0)?;
        let origin = arg_str(ctx, args, 1)?;
        let draft = arg_str(ctx, args, 2)?;
        let message = arg_str(ctx, args, 3)?;
        let body = arg_str(ctx, args, 4)?;
        let instance = arg_opt_str(ctx, args, 5)?;
        Ok(cx::with_app(|app| {
            let mut saved = opencode_feature_history::rewind::draft_from_message(app, &message, &body);
            // A reloaded file has a different address. Its position in the
            // ordered draft survives both a restart and a deferred file read.
            for (_, id) in &mut saved.entry.pills {
                if let Some(key) = id.strip_prefix("attachment:")
                    && let Some(i) = saved.files.iter().position(|f| inline_attachment_key(f) == key)
                {
                    *id = format!("attachment:slot:{i}");
                }
            }
            let key = scope(&server, &origin, &draft);
            let parked = Parked::from_parts(Vec::new(), None, saved.files, saved.paths, saved.context, saved.quotes);
            app.later(Box::new(move |app, _| {
                replace_secondary(app, session::resolve_server_key(&server), key, parked);
                // A fork also restores a prompt, but only a reversal offers Undo.
                if let Some(instance) = instance && app.can_write() && app.active_session_id() == Some(&origin)
                    && session::server_id(crate::servers::runtime::active(app)) == server
                {
                    status_toast::rewound(app, DesktopToastAction::UndoSideRewind { instance, draft });
                }
            }));
            json_to_val(ctx, &saved.entry.json())
        }).unwrap_or(Val::NULL))
    });
    method(ctx, obj, "ClearSideFiles", |ctx, args| {
        let server = arg_str(ctx, args, 0)?;
        let draft = arg_str(ctx, args, 2)?;
        let key = scope(&server, &arg_str(ctx, args, 1)?, &draft);
        let keep = arg_opt_str(ctx, args, 3)?;
        cx::with_app(|app| app.later(Box::new(move |app, _| {
            if let Some(entry) = app.toast.current()
                && matches!(&entry.action, Some(ToastAction::Custom(
                    DesktopToastAction::UndoSideRewind { draft: active, .. }
                )) if *active == draft)
            {
                status_toast::dismiss(app);
            }
            let parked = match keep.as_deref() {
                Some("draft") => {
                    // A text-only receipt or Redo keeps the current attachments.
                    // Persist the plugin's change without replacing that draft.
                    crate::storage::with_storage(opencode_storage::Storage::checkpoint_drafts);
                    return;
                }
                Some("paths") => {
                    let mut parked = app.draft_parked(&key).unwrap_or_default();
                    parked.files.clear();
                    parked
                }
                _ => Parked::default(),
            };
            finish_secondary(app, session::resolve_server_key(&server), key, parked);
        })));
        Ok(Val::UNDEFINED)
    })
}
