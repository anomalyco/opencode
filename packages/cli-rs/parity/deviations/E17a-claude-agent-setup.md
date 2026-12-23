# E17a: Claude Agent setup in /connect

**TypeScript.** `ClaudeSetup` shows the install link and a copyable login command. Enter and Right
recheck the selected credential in place. Servers without the `credentialID` form field show an
update notice.

**Rust.** `dialogs/integration/mod.rs` uses the standard external login flow. It reports a server
error on a failed check. Selecting an account with a setup URL opens the browser; otherwise a retry
starts a new login. An older server can still report success before checking Claude Code.

**Reason.** Both clients use the same server check. The native client still needs the setup dialog
and account selection wiring to pass the selected ID. The E.17a fixtures cover the Anthropic menu,
not the Claude Code setup step.
