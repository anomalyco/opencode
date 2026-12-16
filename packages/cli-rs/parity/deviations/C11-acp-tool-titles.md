# C11: ACP titles detail webfetch, read and execute calls

**TypeScript.** `toolTitle` (`packages/cli/src/acp/tool.ts`) details only shell calls, with their command. Every other
tool is titled with the permission title or its bare name, so a client shows `webfetch`, `read` or `execute` with no
hint of what it does. Completed updates carry no title.

**Rust.** `tool_title` (`crates/acp/src/tools.rs`) also titles a webfetch call `webfetch <url>`, a read call
`read <path>` from its input's file path, and an execute call `execute <tool> [key=value, ...]` from the failed call
in its `toolCalls` metadata, or else the latest one; only scalar arguments are listed. Their completed updates repeat
that title, so the finished card keeps the detail, and a child's permission ask for them keeps the child's prefix.
Every other tool is titled as in TypeScript.

**Reason.** Zed shows the title on the tool card; a bare `webfetch`, `read` or `execute` hides which page, file or
tool ran. P-WIRE (`parity/acp/run.ts`) compares transcripts byte for byte, so only transcripts with webfetch, read or
execute calls differ.
