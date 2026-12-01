import type { SessionInfo } from "@opencode/client/promise"

type Cache = SessionInfo[] | undefined

/**
 * Move a session between the inbox's cached active and archived indexes after an archive or unarchive the
 * inbox did not make itself (the API, another client). `found` is false when neither cache held it.
 */
export function moveCachedSession(input: {
  active: Cache
  archived: Cache
  sessionID: string
  archivedAt: number | undefined
}): { active: Cache; archived: Cache; found: boolean } {
  const cached = [...(input.active ?? []), ...(input.archived ?? [])].find((session) => session.id === input.sessionID)
  const active = input.active?.filter((session) => session.id !== input.sessionID)
  const archived = input.archived?.filter((session) => session.id !== input.sessionID)

  if (!cached) return { active: input.active, archived: input.archived, found: false }

  const session = { ...cached, time: { ...cached.time, archived: input.archivedAt } }

  if (input.archivedAt === undefined) return { active: active && [session, ...active], archived, found: true }

  return { active, archived: archived && [session, ...archived], found: true }
}
