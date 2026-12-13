import type { Flag } from "../flag.js"

export const waitOffered = (flags: Flag.Interface) => {
  const state = flags.current()
  return state.full_codemode.enabled && (state.codemode_wait.source === "default" || state.codemode_wait.enabled)
}

/**
 * What a tool that just started background work tells the model to do next, kept free of imports so every tool can ask
 * without pulling the session and job services into its module graph.
 */
export const startedHint = (offered: boolean) =>
  offered
    ? "Keep working on other tasks, or call `wait` when you have nothing else to do."
    : "Work on other tasks, or briefly tell the user what you started and end your response."
