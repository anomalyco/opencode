import type { SessionInfo } from "@opencode/client/promise"
import { rawTime } from "@/runtime/server/data"

type Cache = SessionInfo[] | undefined

/**
 * Move a root session between the inbox's cached active and archived indexes so it changes section before either
 * query refetches. Leaves subagents untouched and preserves the raw server `time.updated` rather than a send bump.
 */
export function moveInboxSession(input: {
  active: Cache
  archived: Cache
  sessionID: string
  archivedAt: number | undefined
  known?: SessionInfo
}): { active: Cache; archived: Cache; found: boolean } {
  const session =
    input.active?.find((item) => item.id === input.sessionID) ??
    input.archived?.find((item) => item.id === input.sessionID) ??
    input.known

  if (!session) return { active: input.active, archived: input.archived, found: false }

  if (session.parentID) return { active: input.active, archived: input.archived, found: true }

  const active = input.active?.filter((item) => item.id !== input.sessionID)
  const archived = input.archived?.filter((item) => item.id !== input.sessionID)

  // The cached index goes back through `apply`, so it keeps the server time rather than a send bump.
  const next: SessionInfo = {
    ...session,
    time: { ...session.time, updated: rawTime(session), archived: input.archivedAt },
  }

  if (input.archivedAt === undefined) {
    return { active: active && [next, ...active], archived, found: true }
  }

  return { active, archived: archived && [next, ...archived], found: true }
}
