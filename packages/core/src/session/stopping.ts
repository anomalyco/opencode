export * as SessionStopping from "./stopping.js"

/**
 * Sessions being torn down in this process.
 *
 * A Session marked stopping is one someone has stopped, so nothing it started may report back to it: `SubagentReport`
 * drops the report instead of admitting it and ringing the doorbell, which would otherwise start a fresh execution for
 * a Session the user already stopped, and a background job's notice is withheld the same way.
 *
 * Marking a Session also suppresses reports addressed *to* it, because the report checks the parent chain starting at
 * the parent. The mark gates reporting, never new work — with one exception: `Session.requireOpen` refuses a Code Mode
 * *worker* while it is marked, which is #67411's gap between the mark and the durable `closed` marker. An ordinary
 * Session the user stopped must still accept their next message, so that check keys on the durable marker alone.
 *
 * So the rule every stop must keep is: mark a Session before interrupting it, hold the mark until its execution has
 * settled (`awaitIdle`), and release it before any successor work — holding it across a resumed turn would drop the
 * reports of subagents that turn starts. Release it in an `Effect.ensuring`, so a stop that is itself interrupted
 * partway never leaks the mark.
 *
 * Refcounted, because several stops overlap the same Session: a cascade marks a subtree from above while a worker's
 * own teardown stops the same node. Durable state lives in the session marker (`metadata.closed`); this map does not
 * survive a restart.
 */
const stopping = new Map<string, number>()

export function markStopping(sessionID: string) {
  stopping.set(sessionID, (stopping.get(sessionID) ?? 0) + 1)
}

export function unmarkStopping(sessionID: string) {
  const count = stopping.get(sessionID) ?? 0
  if (count <= 1) {
    stopping.delete(sessionID)
    return
  }
  stopping.set(sessionID, count - 1)
}

export function isStopping(sessionID: string) {
  return (stopping.get(sessionID) ?? 0) > 0
}
