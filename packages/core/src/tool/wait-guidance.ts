/**
 * What background work tells the model, and whether it is offered the top-level `wait` tool. Kept free of imports so
 * every tool that starts background work can ask without pulling the session and job services into its module graph.
 */

/** `wait` is offered to a top-level session with full Code Mode. Registry-level text asks without the session. */
export const offersWait = (input: { readonly fullCodeMode: boolean; readonly subagent?: boolean }) =>
  input.fullCodeMode && input.subagent !== true

/** What a tool that just started background work tells the model to do next. */
export const startedHint = (offered: boolean) =>
  offered
    ? "Keep working on other tasks, or call `wait` when you have nothing else to do."
    : "Work on other tasks, or briefly tell the user what you started and end your response."
