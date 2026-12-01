import type { ServerConnection } from "@/runtime/server/registry"
import { rootSession } from "@/shell/routes/session"

/** Matches `route-sync.ts`: a server that stops responding must not hold this link, or the links after it, forever. */
export const SESSION_LOOKUP_TIMEOUT_MS = 15_000

type SessionParent = { readonly id: string; readonly parentID?: string }

export type SessionLookup = {
  readonly sessionID: string
  /** In the order they are checked: the app's own server first, then the others. */
  readonly servers: readonly ServerConnection.Key[]
  readonly cached: (server: ServerConnection.Key, sessionID: string) => SessionParent | undefined
  /** The server's record of a session, or nothing when that server doesn't have it (or can't be reached). */
  readonly fetch: (
    server: ServerConnection.Key,
    sessionID: string,
    signal: AbortSignal,
  ) => Promise<SessionParent | undefined>
}

export type SessionLookupResult =
  | {
      readonly status: "found"
      readonly server: ServerConnection.Key
      readonly session: SessionParent
      /** The session a tab opens for `session`: itself, or the root it is a subagent of. */
      readonly rootID: string
    }
  | { readonly status: "not-found" }

/**
 * Finds the first server that has a session, reading each in turn and stopping when the timeout aborts the lookup.
 * `not-found` covers a session no server has and a lookup that ran out of time, so the caller can say so once.
 */
export async function findSession(
  lookup: SessionLookup,
  signal?: AbortSignal,
  timeoutMs = SESSION_LOOKUP_TIMEOUT_MS,
): Promise<SessionLookupResult> {
  return withTimeoutSignal(signal, timeoutMs, async (timeout) => {
    for (const server of lookup.servers) {
      const session =
        lookup.cached(server, lookup.sessionID) ?? (await fetchOrAbort(lookup, server, lookup.sessionID, timeout))

      if (timeout.aborted) return { status: "not-found" }

      if (!session) continue

      const rootID = await resolveRootSessionID(server, session, lookup, timeout)

      if (timeout.aborted || !rootID) return { status: "not-found" }

      return { status: "found", server, session, rootID }
    }

    return { status: "not-found" }
  })
}

async function withTimeoutSignal<T>(
  outer: AbortSignal | undefined,
  timeoutMs: number,
  run: (signal: AbortSignal) => Promise<T>,
): Promise<T> {
  const controller = new AbortController()
  const onOuterAbort = () => controller.abort()

  if (outer?.aborted) controller.abort()
  else outer?.addEventListener("abort", onOuterAbort, { once: true })

  const timer = setTimeout(() => controller.abort(), timeoutMs)

  try {
    return await run(controller.signal)
  } finally {
    clearTimeout(timer)
    outer?.removeEventListener("abort", onOuterAbort)
  }
}

// Settles with the signal instead of waiting on a request the signal can't reach, so one server can't hang the loop.
function fetchOrAbort(
  lookup: SessionLookup,
  server: ServerConnection.Key,
  sessionID: string,
  signal: AbortSignal,
): Promise<SessionParent | undefined> {
  if (signal.aborted) return Promise.resolve(undefined)

  return new Promise<SessionParent | undefined>((resolve) => {
    const onAbort = () => resolve(undefined)
    signal.addEventListener("abort", onAbort, { once: true })

    void lookup.fetch(server, sessionID, signal).then(
      (session) => {
        signal.removeEventListener("abort", onAbort)
        resolve(session)
      },
      () => {
        signal.removeEventListener("abort", onAbort)
        resolve(undefined)
      },
    )
  })
}

// The root a subagent session's tab opens, so the link shows the conversation in its place under the root session.
async function resolveRootSessionID(
  server: ServerConnection.Key,
  session: SessionParent,
  lookup: SessionLookup,
  signal: AbortSignal,
) {
  if (!session.parentID) return session.id

  try {
    const root = await rootSession(session, async (sessionID) => {
      const cached = lookup.cached(server, sessionID)

      if (cached) return cached
      const fetched = await fetchOrAbort(lookup, server, sessionID, signal)

      if (!fetched) throw new Error(`Session not found: ${sessionID}`)

      return fetched
    })

    return root.id
  } catch {
    return
  }
}
