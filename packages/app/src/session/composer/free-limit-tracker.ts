import type { SessionStepEnded, SessionStepFailed, SessionStepStarted } from "@opencode/client/promise"

// A free-usage refusal is stored globally, but the allowance can recover before `resetAt`. A later successful
// OpenCode step is proof that it did, so the stale reset time must not keep hiding the composer.
const FREE_PROVIDER = "opencode"
const SUCCESSFUL_FINISHES = new Set<SessionStepEnded["data"]["finish"]>(["stop", "tool-calls", "length"])

export function createFreeLimitTracker(onClear: () => void) {
  // The `ended` event does not carry a model, so remember which steps were started by the free provider.
  const providers = new Map<string, string>()

  return {
    started(event: SessionStepStarted) {
      providers.set(event.data.assistantMessageID, event.data.model.providerID)
    },
    failed(event: SessionStepFailed) {
      providers.delete(event.data.assistantMessageID)
    },
    ended(event: SessionStepEnded) {
      const provider = providers.get(event.data.assistantMessageID)

      providers.delete(event.data.assistantMessageID)

      if (provider !== FREE_PROVIDER) return
      if (!SUCCESSFUL_FINISHES.has(event.data.finish)) return

      onClear()
    },
  }
}
