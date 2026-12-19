use serde_json::Value;

pub const CHILD_SESSION_UPDATES: &str = "opencode/child-session-updates";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub child_session_updates: bool,
    pub subagents: bool,
    pub form_elicitation: bool,
    pub compaction: bool,
    /// The client renders a live terminal card from the `_meta` terminal protocol (`terminal_info`,
    /// `terminal_output`, `terminal_exit`), the way Zed does for shell tool calls.
    pub terminal_output: bool,
}

pub fn parse(client: Option<&Value>) -> Capabilities {
    let present = |value: Option<&Value>| value.is_some_and(|value| !value.is_null());
    let Some(client) = client else { return Capabilities::default() };
    Capabilities {
        child_session_updates: client.get("_meta").and_then(|meta| meta.get(CHILD_SESSION_UPDATES))
            == Some(&Value::Bool(true)),
        subagents: present(client.get("subagents")),
        form_elicitation: present(client.get("elicitation").and_then(|elicitation| elicitation.get("form"))),
        compaction: present(client.get("session").and_then(|session| session.get("compaction"))),
        terminal_output: client.get("_meta").and_then(|meta| meta.get("terminal_output")) == Some(&Value::Bool(true)),
    }
}
