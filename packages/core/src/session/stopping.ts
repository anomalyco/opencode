export * as SessionStopping from "./stopping.js"

/**
 * Sessions being torn down in this process.
 *
 * A Session marked stopping is one someone has stopped, so nothing it started may report back to it:
 * `SubagentReport` drops the report instead of admitting it and ringing the doorbell, which would otherwise start
 * a fresh execution for a Session the user already stopped.
 *
 * Marking a Session also suppresses reports addressed *to* it, because the report checks the parent chain starting
 * at the parent. So the rule a stop must keep is: mark a Session before interrupting it, and keep it marked until
 * its execution has settled (`awaitIdle`).
 *
 * Refcounted, because several stops overlap the same Session: a cascade marks a subtree from above while
 * `codemode-agents` marks the agent it is closing plus every child it knows about. Durable state lives in the
 * session marker (`metadata.closed`); this map does not survive a restart.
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
