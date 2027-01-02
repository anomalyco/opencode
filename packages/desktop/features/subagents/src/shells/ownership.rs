//! A server shell listing includes foreground processes too. After abort only a
//! live job (or a successful handoff to a listed shell) owns further reads.
use super::{JobKind, Message, Part, Shell, SubagentsHost, ToolStatus, jobs};
use session_view::tools::{CallActivity, owns_call};

pub fn job_running(host: &dyn SubagentsHost, shell: &str) -> bool {
    jobs::running(host).any(|j| matches!(&j.kind, JobKind::Shell { shell_id, .. } if shell_id == shell))
}

pub(super) fn activity(host: &dyn SubagentsHost, session: &str, call: &session_view::tools::Call<'_>, shell: &str, note: bool) -> CallActivity {
    let scope = host.server_scope();
    let listed = host
        .shells()
        .running_scoped()
        .any(|(s, r)| r.id == shell && r.session == session && host.same_server_scope(s, scope));
    let handed_off = listed && *call.status == ToolStatus::Completed;
    let owner = *call.status == ToolStatus::Running && if note {
        listed
    } else {
        host.running_sessions().contains(session) && host.transcript(session).is_some_and(|t| owns_call(t, call.summary().source_call_id().unwrap_or(call.id)))
    };
    CallActivity::shell(owner, job_running(host, shell), handed_off, *call.status == ToolStatus::Error)
}

/// Don't promote an orphan to the background capsule when open_reply disappears.
pub(super) fn orphan(host: &dyn SubagentsHost, shell: &Shell) -> bool {
    let Some(t) = host.transcript(&shell.session) else { return false };
    for m in t.messages.iter().rev() {
        let Message::Assistant(step) = m else { continue };
        for part in &step.parts {
            if let Part::Tool(tool) = part && tool.name == "shell"
                && (tool.payload.summary().shell_id() == Some(&shell.id) || (!shell.call.is_empty() && *tool.id == *shell.call))
            {
                return tool.status == ToolStatus::Running && (step.completed.is_some() || step.has_error() || !host.running_sessions().contains(&shell.session));
            }
        }
    }
    false
}

pub(crate) fn retire(host: &mut dyn SubagentsHost, id: &str) -> bool {
    let scope = host.server_scope();
    if !host.shells().running_scoped().any(|(s, r)| r.id == id && host.same_server_scope(s, scope)) {
        return false;
    }
    let scope = scope.to_owned();
    super::retain_running_with(host, |h, s, r| !(r.id == id && h.same_server_scope(s, &scope)))
}
