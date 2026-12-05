import type { SessionMessageAssistant } from "@opencode/client/promise"
import { GoRefusal } from "@opencode/schema/go-refusal"

/**
 * OpenCode Go refusing for its subscription's standing, when OpenCode Console offers a step: ended, waiting for its
 * renewal, or paused until `resetAt`. Anything else stays a plain error.
 */
export function goAccess(message: Pick<SessionMessageAssistant, "error">) {
  if (message.error?.type !== "provider.go-access") return {}
  const refusal = GoRefusal.decode(message.error.response?.body)

  if (!refusal?.action) return {}

  if (refusal.reason === "ended") return { kind: "go-ended" as const }

  if (refusal.reason === "lapsed") return { kind: "go-lapsed" as const }

  if (refusal.reason === "paused") return { kind: "go-paused" as const, resetAt: refusal.resumesAt }

  return {}
}
