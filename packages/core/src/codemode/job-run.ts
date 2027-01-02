export * as CodeModeJobRun from "./job-run.js"

import { Context } from "effect"

/**
 * The run a Code Mode job owns. Its script uses this instead of a fresh `cmr_` ID, so a handoff's snapshot is found
 * again by the job's ID. Only the job provides it: other blocking work (such as a subagent) must not name a script.
 */
export const RunID = Context.Reference<string | undefined>("@opencode/CodeModeJob/RunID", {
  defaultValue: () => undefined,
})

/**
 * Whether the enclosing Code Mode job was explicitly started with `background: true` (not moved there later).
 * Only the job provides it; every new job overwrites it so nested foreground work stays bounded.
 */
export const Background = Context.Reference<boolean>("@opencode/CodeModeJob/Background", {
  defaultValue: () => false,
})
