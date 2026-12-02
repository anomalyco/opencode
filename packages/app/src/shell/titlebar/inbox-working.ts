import type { JobInfo } from "@opencode/client/promise"

type SessionTime = { time: { busy?: number; idle?: number } }

/**
 * When the session's current run started. Undefined while the client still holds an earlier run's start (it ended at
 * `time.idle`, after `time.busy`) or the server does not record `time.busy`.
 */
export function workingSince(session: SessionTime) {
  const { busy, idle } = session.time

  if (busy === undefined || (idle !== undefined && idle > busy)) return undefined

  return busy
}

/**
 * Maps each root session with a running background Code Mode script to the earliest start time among its running
 * scripts.
 */
export function runningScriptRoots(
  jobs: Iterable<Pick<JobInfo, "kind" | "status" | "sessionID" | "time">>,
  root: (sessionID: string) => string,
) {
  const starts = new Map<string, number>()

  for (const job of jobs) {
    if (job.kind !== "codemode" || job.status !== "running") continue
    const id = root(job.sessionID)
    const previous = starts.get(id)

    if (previous === undefined || job.time.started < previous) starts.set(id, job.time.started)
  }

  return starts
}

/** Earliest run start first, so a session that starts working joins the end. Runs with no known start go last. */
export function compareWorking(
  a: { key: string; session: SessionTime; since?: number },
  b: { key: string; session: SessionTime; since?: number },
) {
  const start = (a.since ?? workingSince(a.session) ?? Infinity) - (b.since ?? workingSince(b.session) ?? Infinity)

  if (start) return start

  return a.key < b.key ? -1 : a.key > b.key ? 1 : 0
}
