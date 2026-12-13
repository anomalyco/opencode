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
 * Finds the session on the first server in the list that has it. Every server is asked at once, so one that hangs
 * can't hide the session on another; a hit wins once each server before it has answered without it, and the overall
 * timeout ends the lookup with the best hit found so far. `not-found` covers both a session no server has and a
 * lookup that ran out of time, so the caller can say so once.
 */
export async function findSession(
  lookup: SessionLookup,
  signal?: AbortSignal,
  timeoutMs = SESSION_LOOKUP_TIMEOUT_MS,
): Promise<SessionLookupResult> {
  return withTimeoutSignal(signal, timeoutMs, async (timeout) => {
    // The running requests are cancelled together once the winner is known; the timeout stays for the root lookup.
    const probing = new AbortController()
    const onTimeout = () => probing.abort()

    if (timeout.aborted) probing.abort()
    else timeout.addEventListener("abort", onTimeout, { once: true })

    let found: SessionFound | undefined

    try {
      found = await probeInOrder(lookup, probing.signal)
    } finally {
      timeout.removeEventListener("abort", onTimeout)
      probing.abort()
    }

    // A hit found before the timeout still opens: the caller only skips the tab when the window itself went away.
    if (!found) return { status: "not-found" }

    const rootID = await resolveRootSessionID(found.server, found.session, lookup, timeout)

    if (!rootID) return { status: "not-found" }

    return { status: "found", server: found.server, session: found.session, rootID }
  })
}

type SessionFound = { readonly server: ServerConnection.Key; readonly session: SessionParent }

// Asks every server at once and keeps the list's order: the first server that has the session wins, once no server
// before it is still to answer. A lookup that runs out of time settles with the first hit it has.
function probeInOrder(lookup: SessionLookup, signal: AbortSignal): Promise<SessionFound | undefined> {
  const servers = lookup.servers

  if (servers.length === 0) return Promise.resolve(undefined)

  return new Promise((resolve) => {
    const sessions = new Array<SessionParent | undefined>(servers.length)
    const answered = new Array<boolean>(servers.length).fill(false)
    let settled = false

    const finish = (found: SessionFound | undefined) => {
      settled = true
      resolve(found)
    }

    const check = () => {
      if (settled) return

      for (const [index, server] of servers.entries()) {
        if (!answered[index]) return
        const session = sessions[index]

        if (session) return finish({ server, session })
      }

      finish(undefined)
    }

    for (const [index, server] of servers.entries()) {
      if (settled) break
      const cached = lookup.cached(server, lookup.sessionID)

      if (cached) {
        sessions[index] = cached
        answered[index] = true
        check()

        continue
      }

      void fetchOrAbort(lookup, server, lookup.sessionID, signal).then((session) => {
        sessions[index] = session
        answered[index] = true
        check()
      })
    }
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
