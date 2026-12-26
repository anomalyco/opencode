import { Duration } from "effect"

// Every Location (a server holds dozens) reloads its config, instructions, skills and plugins when a watched file changes, and
// each reload blocks the server's single main thread for seconds. A save every few seconds (an agent editing a plugin or
// AGENTS.md, a build writing files) used to reload 100 ms after each save: minutes of near-continuous stalls and a dashboard
// stuck on "still loading". File changes now settle for a quiet period first and reload once. For plugins this window sits
// before the registry hold, so turns are not held while edits are still arriving.
// Override with OPENCODE_PLUGIN_RELOAD_DEBOUNCE_MS (0 reloads right away).
export const FILE_RELOAD_SETTLE_MS = 5_000
export const fileReloadSettle = (env: string | undefined = process.env.OPENCODE_PLUGIN_RELOAD_DEBOUNCE_MS) => {
  const parsed = env === undefined || env.trim() === "" ? FILE_RELOAD_SETTLE_MS : Number(env)
  return Duration.millis(Number.isFinite(parsed) && parsed >= 0 ? parsed : FILE_RELOAD_SETTLE_MS)
}
