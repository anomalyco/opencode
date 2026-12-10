/** The notice core adds where a side thread's own messages start (`SessionSide.NOTICE_KIND`). */
const NOTICE_KIND = "side-thread"

type Message = { readonly type: string; readonly metadata?: { readonly notice?: unknown } }

type Thread = {
  readonly time: { readonly created: number }
  readonly fork?: { readonly sessionID: string; readonly side?: boolean }
}

/** A side thread's own messages: what follows its notice, or all of them once a compaction replaced it. */
export function sideThreadMessages<M extends Message>(messages: readonly M[]) {
  const start = messages.findIndex(
    (message) => message.type === "synthetic" && message.metadata?.notice === NOTICE_KIND,
  )

  return start === -1 ? messages : messages.slice(start + 1)
}

/** The loaded side threads of a session, newest first. */
export function sideThreadsOf<S extends Thread>(sessions: readonly S[], sessionID: string | undefined) {
  return sessions
    .filter((session) => session.fork?.side === true && session.fork.sessionID === sessionID)
    .toSorted((a, b) => b.time.created - a.time.created)
}

/** Tab ids that name a side thread rather than a one-shot chat, which use generated UUIDs. */
export const isThreadTab = (id: string) => id.startsWith("ses_")

/** The tab that lists a session's side threads. */
export const THREADS_TAB = "threads"
