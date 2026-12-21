//! Desktop host adapter for `opencode-feature-timeline-extras::agent_rows`
//! (`features/timeline-extras`).
//!
//! `AGENT_ROWS`, `Live`, `Run`, `step_of`, `step_of_summary`, `active_server_scope`,
//! `route_matches_active_server`, and `O(1)` empty/root-session fast paths stay eager in
//! `app_bg.wasm`. All `<App as AgentRowsHost>` coercions and live subagent step/clock
//! transitions sit behind `#[rune::split("session_overlays")]` in `crate::todos::split`.

#![deny(unsafe_code)]

use std::collections::HashSet;

pub use opencode_feature_timeline_extras::agent_rows::{
    AgentRowsHost, Live, Run, step_of, step_of_summary,
};
use opencode_kit::model::{SessionInfo, ToolStatus, Transcript};
use rune::Tx;
use serde_json::Value;

use crate::App;
use crate::todos::split;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
const CALLED_CAP: usize = 2_048;

pub(crate) static AGENT_ROWS: opencode_kernel::Slot<Live> = opencode_kernel::Slot::new();

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn active_server_scope(s: &App) -> &str {
    crate::servers::runtime::active(s).as_str()
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn active_server_scope(s: &App) -> &str {
    use opencode_kit::servers::ServerKey;
    let key = crate::servers::runtime::active(s);
    if key.is_sidecar() {
        return ServerKey::SIDECAR;
    }
    thread_local! {
        static SIDECAR: ServerKey = ServerKey::sidecar();
    }
    if SIDECAR.with(|sidecar| crate::servers::runtime::same_peer_key(key, sidecar)) {
        ServerKey::SIDECAR
    } else {
        key.as_str()
    }
}

pub(crate) fn route_matches_active_server(s: &App) -> bool {
    match rune::Tracked::untracked(&s.route) {
        crate::Route::Session { server, .. } => {
            crate::servers::runtime::same_peer_key(server, s.checkout.active_untracked())
        }
        _ => true,
    }
}

impl AgentRowsHost for App {
    fn agent_rows(&self) -> &Live {
        self.kernel.slots.get(&AGENT_ROWS)
    }

    fn agent_rows_mut(&mut self) -> &mut Live {
        self.kernel.slots.get_mut(&AGENT_ROWS)
    }

    fn server_scope(&self) -> &str {
        active_server_scope(self)
    }

    fn active_route_matches_server(&self) -> bool {
        route_matches_active_server(self)
    }

    fn session_info(&self, id: &str) -> Option<&SessionInfo> {
        App::session_untracked(self, id)
    }

    fn transcript(&self, id: &str) -> Option<&Transcript> {
        rune::Tracked::untracked(&self.transcripts).get(id)
    }

    fn transcript_summary_version(&self, id: &str) -> Option<u64> {
        Some(self.own_transcript_summary_version(id))
    }

    fn running_sessions(&self) -> &HashSet<String> {
        &self.running
    }

    fn child_job_running(&self, child: &str) -> bool {
        self.running_jobs_untracked().any(|j| {
            matches!(&j.kind, opencode_kit::model::JobKind::Subagent { child_session_id, .. } if child_session_id == child)
        })
    }

    fn child_job_of(&self, parent: &str) -> Option<&str> {
        self.running_jobs_untracked().find_map(|j| match &j.kind {
            opencode_kit::model::JobKind::Subagent { child_session_id, .. } if j.session_id == parent => Some(child_session_id.as_str()),
            _ => None,
        })
    }

    fn session_view_visible(&self) -> bool {
        !self.settings_open()
    }

    fn shows_run_clock(&self) -> bool {
        rune::Tracked::untracked(&self.settings).timeline_tiles()
    }

    fn live_timer_mode(&self) -> Option<session_view::activity::tiles::SubagentTimer> {
        if !self.shows_run_clock() || crate::speech::listening(self) {
            return None;
        }
        let mode = session_view::activity::tiles::timer_of(rune::Tracked::untracked(&self.diag.knobs).as_ref());
        (mode != session_view::activity::tiles::SubagentTimer::Rolling).then_some(mode)
    }

    fn drawn_subagent_row_matching(
        &self,
        session: &str,
        is_running: &mut dyn FnMut(&str, Option<&str>, Option<&ToolStatus>) -> bool,
    ) -> Option<bool> {
        let transcript = rune::Tracked::untracked(&self.transcripts).get(session);
        rune::Tracked::untracked(&self.timeline_fx.ends)
            .recall
            .has_drawn_subagent_row_matching(session, transcript, is_running)
    }

    fn poll_stamp(&self) -> Option<[(u64, u64); 3]> {
        Some([
            (rune::Tracked::id(&self.running), rune::Tracked::version(&self.running)),
            (rune::Tracked::id(&self.route), rune::Tracked::version(&self.route)),
            crate::session_cost::sessions_structural_version(self),
        ])
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn has_possible_running_subagent(s: &App, active_id: &str, include_self: bool) -> bool {
    let running = rune::Tracked::untracked(&s.running);
    if running.iter().any(|r| {
        (include_self || r != active_id)
            && s.session_untracked(r).is_none_or(|i| i.parent.is_some())
    }) {
        return true;
    }
    s.running_jobs_untracked().any(|j| {
        matches!(&j.kind, opencode_kit::model::JobKind::Subagent { .. })
            && j.session_id == active_id
    })
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn cap_called(called: &mut std::collections::HashMap<(String, String), i64>) {
    if called.len() <= CALLED_CAP {
        return;
    }
    let keep = CALLED_CAP - 256;
    let mut times: Vec<i64> = called.values().copied().collect();
    let cut = called.len() - keep;
    let (_, &mut threshold, _) = times.select_nth_unstable(cut);
    called.retain(|_, at| *at >= threshold);
    if called.len() > keep {
        let drop_n = called.len() - keep;
        let keys: Vec<(String, String)> = called
            .iter()
            .filter(|&(_, &t)| t == threshold)
            .take(drop_n)
            .map(|(k, _)| k.clone())
            .collect();
        for k in keys {
            called.remove(&k);
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn note_agent_unloaded(s: &mut App, ty: &str, data: &Value, sid: &str) -> bool {
    let event_ty = match ty {
        "session.tool.called" => "session.tool.called",
        "session.reasoning.started" => "session.reasoning.started",
        "session.execution.started" => "session.execution.started",
        "session.execution.succeeded" => "session.execution.succeeded",
        "session.execution.failed" => "session.execution.failed",
        "session.execution.interrupted" => "session.execution.interrupted",
        _ => return false,
    };
    if event_ty == "session.tool.called"
        && matches!(data["name"].as_str(), Some("subagent" | "task"))
        && let Some(id) = data["id"].as_str()
    {
        let key = (active_server_scope(s).to_owned(), id.to_owned());
        let should_insert = s
            .kernel
            .slots
            .try_untracked(&AGENT_ROWS)
            .is_some_and(|r| !r.called.contains_key(&key));
        if should_insert {
            let now_ms = *s.now_ms;
            let rows = s.kernel.slots.get_mut(&AGENT_ROWS);
            rows.called.insert(key, now_ms);
            if rows.called.len() > CALLED_CAP {
                cap_called(&mut rows.called);
            }
        }
        split::extras::mark_agent_rows_read(s);
        split::extras::schedule_bg_load(s);
    }
    if sid.is_empty() || s.session_untracked(sid).is_some_and(|i| i.parent.is_none()) {
        return false;
    }
    let payload = if matches!(event_ty, "session.tool.called" | "session.execution.failed") {
        data.clone()
    } else {
        Value::Null
    };
    split::extras::queue_agent_note(s, event_ty, payload, sid);
    false
}

impl App {
    pub fn note_agent(&mut self, ty: &str, data: &Value, sid: &str) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().ar_note_agent)(self, ty, data, sid)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.ar_note_agent)(self, ty, data, sid)
            } else {
                note_agent_unloaded(self, ty, data, sid)
            }
        }
    }

    pub(crate) fn forget_agent_steps(&mut self, child: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().ar_forget_steps)(self, child);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.ar_forget_steps)(self, child);
            } else {
                split::extras::forget_agent_notes(self, child);
            }
        }
    }

    pub fn agent_run(&self, parent: &str, call: &str, child: Option<&str>, status: &ToolStatus) -> Run {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().ar_agent_run)(self, parent, call, child, status)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.ar_agent_run)(self, parent, call, child, status)
            } else {
                split::extras::mark_agent_rows_read(self);
                split::extras::schedule_bg_load(self);
                Run::from_status(status)
            }
        }
    }

    pub fn run_started(&self, child: &str, call: Option<i64>) -> i64 {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().ar_run_started)(self, child, call)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.ar_run_started)(self, child, call)
            } else {
                let info = self.session_untracked(child);
                let created = info.map_or(0, |i| i.created);
                let idle = info.and_then(|i| i.idle.get()).unwrap_or(0);
                if rune::Tracked::untracked(&self.running).contains(child) {
                    split::extras::mark_agent_rows_read(self);
                    split::extras::schedule_bg_load(self);
                }
                created.max(idle).max(call.unwrap_or(0))
            }
        }
    }

    pub fn run_clock(&self) -> i64 {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().ar_run_clock)(self)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if let Some(m) = split::ready_module(self) {
                (m.ar_run_clock)(self)
            } else {
                split::extras::mark_agent_rows_read(self);
                split::extras::schedule_bg_load(self);
                (*self.now_ms).div_euclid(1000) * 1000
            }
        }
    }
}

pub fn has_shown_running_subagent_row(s: &App, active_id: &str) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (split::eager_module().ar_has_shown_running)(s, active_id)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(s) {
            (m.ar_has_shown_running)(s, active_id)
        } else {
            if has_possible_running_subagent(s, active_id, false) {
                split::extras::mark_agent_rows_read(s);
                split::extras::schedule_bg_load(s);
            }
            false
        }
    }
}

pub fn has_drawn_running_subagent_row(s: &App, session: &str) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (split::eager_module().ar_has_drawn_running)(s, session)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(s) {
            (m.ar_has_drawn_running)(s, session)
        } else {
            if has_possible_running_subagent(s, session, false) {
                split::extras::mark_agent_rows_read(s);
                split::extras::schedule_bg_load(s);
            }
            false
        }
    }
}

pub fn wake_for_reentered_row(s: &App) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (split::eager_module().ar_wake_for_reentered)(s);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if let Some(m) = split::ready_module(s) {
            (m.ar_wake_for_reentered)(s);
        } else if let crate::Route::Session { id, .. } = rune::Tracked::untracked(&s.route)
            && has_possible_running_subagent(s, id, true)
        {
            split::extras::mark_agent_rows_read(s);
            split::extras::schedule_bg_load(s);
        }
    }
}

pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (split::eager_module().ar_poll)(s, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let slot_changed = split::extras::poll(s, tx);
        if let Some(m) = split::ready_module(s) {
            return (m.ar_poll)(s, tx) || slot_changed;
        }
        let running_subagent = route_matches_active_server(s)
            && !s.settings_open()
            && match rune::Tracked::untracked(&s.route) {
                crate::Route::Session { id, .. } => has_possible_running_subagent(s, id, true),
                _ => false,
            };
        if running_subagent {
            split::extras::mark_agent_rows_read(s);
        }
        if running_subagent || split::extras::has_dirty_agent_rows(s) {
            split::extras::warm_load(s, tx);
        }
        slot_changed
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) mod steered_stories;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod event_marks_stories;
