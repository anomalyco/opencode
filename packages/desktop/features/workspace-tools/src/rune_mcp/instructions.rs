//! Instructions sent in `initialize.result.instructions` for the attached `rune` client MCP
//! server: what the server is for, plus the bounded ```ui outline catalog from `rune-parts`.

use std::sync::OnceLock;

#[cfg(not(target_arch = "wasm32"))]
const SUMMARY: &str = "OpenCode (Rune) UI tools for sessions open in OpenCode (Rune). For the in-app browser, use `browse` with `browser: \"in-app\"`; use `focus_tab` to show an already-open tab.";
#[cfg(target_arch = "wasm32")]
const SUMMARY: &str = "OpenCode (Rune) UI tools for sessions open in OpenCode (Rune).";

/// Instructions sent in `initialize.result.instructions` for the attached `rune` client MCP
/// server.
pub fn mcp_instructions() -> &'static str {
    static INSTRUCTIONS: OnceLock<String> = OnceLock::new();
    INSTRUCTIONS.get_or_init(|| {
        // `docs(None)` renders the full catalog and cannot fail.
        let catalog = rune_parts::docs(None).unwrap_or_default();
        format!("{SUMMARY}\n\n{catalog}")
    })
}
