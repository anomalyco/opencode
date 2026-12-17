//! Tab reuse execution path for `experimental.browser` `tabs.open`.

use browser_pane::PreviewSpec;
use opencode_kit::browser_rpc::{Outcome, failure_code};
use rune::time::Instant;

use super::super::agent_tabs::{find_reusable_agent_tab_for_rpc, note_agent_nav, tab_user_takeovers};
use super::super::session::SessionAttachment;
use super::{StepOutcome, check_page_guards, nav, wake};
use crate::App;

/// Reuses an existing idle, unclaimed, agent-opened tab in `att`'s session when `tabs.open`
/// targets the same normalized URL (or workspace preview) in the same `ContextKind`.
pub(super) fn try_reuse_open_tab(
    att: &mut SessionAttachment,
    app: &mut App,
    sid: &str,
    target_url: &str,
    preview: Option<&(String, PreviewSpec)>,
    focus: bool,
    now: Instant,
) -> Result<Option<StepOutcome>, Outcome> {
    if target_url == "about:blank" && preview.is_none() {
        return Ok(None);
    }
    let Some(host_id) = find_reusable_agent_tab_for_rpc(app, att, target_url, preview) else {
        return Ok(None);
    };
    let Some(wire_tab_id) = att.host_to_wire.get(&host_id).cloned() else {
        return Ok(None);
    };
    check_page_guards(app, host_id, "navigate")?;
    super::super::hold::acquire_now(att, app, host_id);
    att.ensure_tab_cdp(app, host_id);

    if focus {
        if nav::shows_on_request(app, &att.server_key, sid) {
            let was = crate::panels::panes_shown(app);
            if att.server_key == *crate::servers::runtime::active(app) {
                app.workspace_panes.browser.host.focus_tab(host_id);
            }
            let key = crate::panels::panel_key(
                crate::surfaces::browser::PLUGIN,
                &host_id.to_string(),
            );
            app.open_side_tab_for_owner_keeping_keyboard(&att.server_key, sid, &key);
            if crate::panels::panes_shown(app) != was {
                crate::panels::state::flight::note_moved(app);
            }
        }
        att.agent_tab_id = Some(wire_tab_id.clone());
    }

    let (commit_base, prev_rejected) = if let Some((display_url, spec)) = preview {
        app.workspace_panes.browser.host.set_agent_driven(host_id, true);
        if !focus {
            app.mark_browser_tab_unseen(host_id);
        }
        let (prev_rejected, _) = nav::tab_rejected_and_loading(app, host_id);
        app.reopen_resolved_preview_tab_for(host_id, Some(&att.server_key), Some(sid), display_url, spec.clone());
        (nav::commit_baseline(att, app, host_id, true), prev_rejected)
    } else {
        let (mut commit_base, prev_rejected) = nav::prepare_agent_nav(att, app, host_id, !focus);
        commit_base.target_blank = target_url.eq_ignore_ascii_case("about:blank");
        let exact_same = app
            .workspace_panes
            .browser
            .host
            .tab(host_id)
            .is_some_and(|t| t.url == target_url);
        if exact_same {
            app.workspace_panes.browser.host.clear_refusal(host_id);
            wake::reload_or_wake(app, host_id, false)?;
        } else {
            let before_takeovers = tab_user_takeovers(app, host_id);
            app.navigate_browser_tab_with_agent(host_id, target_url, true);
            note_agent_nav(app, host_id, before_takeovers);
        }
        (commit_base, prev_rejected)
    };

    Ok(Some(nav::finish_mock_or_wait_load(
        att,
        app,
        host_id,
        wire_tab_id,
        None,
        None,
        commit_base,
        prev_rejected,
        now,
        failure_code::OPERATION_FAILED,
        "Tab disappeared.",
    )))
}