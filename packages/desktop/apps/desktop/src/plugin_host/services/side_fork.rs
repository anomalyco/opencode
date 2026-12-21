//! Register the full conversation created from a Side Question. The plugin
//! chooses the workspace and finishes the copy before asking the window to open it.

use std::rc::Rc;

use opencode_kit::model::{SessionInfo, parse_session};
use rune::Tx;

use super::{Completer, Data, HostCtx, JsResult, Val, arg_data, arg_str, async_method, method};
use crate::App;
use opencode_feature_history::fork::ForkHost;
use crate::plugin_host::cx::{self, Request};

/// Bind a completed copy to the server and conversation that displayed the side tab.
pub(crate) struct SideFork {
    server: String,
    origin: String,
    copy: SessionInfo,
    done: Completer,
}

/// Install the window-only methods on the Sessions object `obj` in `ctx` for `plugin`.
pub(super) fn attach(ctx: &mut HostCtx<'_>, plugin: &Rc<str>, obj: Val) -> JsResult<()> {
    let owner = plugin.clone();
    method(ctx, obj, "DismissSideDialogs", move |_, _| {
        cx::ask(&owner, Request::DismissSideDialogs);
        Ok(Val::UNDEFINED)
    });
    let owner = plugin.clone();
    async_method(ctx, obj, "OpenForkAsync", move |ctx, args, done| {
        cx::ask(&owner, Request::SideFork(Box::new(SideFork {
            server: arg_str(ctx, args, 0)?,
            origin: arg_str(ctx, args, 1)?,
            copy: parse_session(&arg_data(ctx, args, 2)?.to_json()),
            done,
        })));
        Ok(())
    })
}

impl SideFork {
    /// Open the copy in `app` in transaction `tx`. A late result
    /// must never change a different conversation's editor or another server's list.
    pub(crate) fn apply(self, app: &mut App, tx: &mut Tx) {
        let Self { server, origin, copy, done } = self;
        if app.active_session_id() != Some(origin.as_str())
            || super::session::server_id(crate::servers::runtime::active(app)) != server
        {
            done.complete(Data::Nil);
            return;
        }
        let id = copy.id.clone();
        if id.is_empty() || id.as_str() == origin || copy.fork_source().is_none() || copy.parent.is_some() {
            done.complete(Data::Bool(false));
            return;
        }
        app.upsert_session_front(copy);
        app.open(id.as_str(), tx);
        done.complete(Data::Bool(true));
    }
}
