import type { SessionInfo } from "@opencode/client/promise"
import { SessionDecision } from "@opencode/schema/session-decision"

type Row = { session: Pick<SessionInfo, "metadata"> & { time: { updated: number } } }

/**
 * Splits sidebar rows for the decision inbox: pending decisions by priority, the newest "Done for you" digest pinned
 * after them, and the rest for the usual sections. Agent sessions are dropped everywhere. `enabled` is false until some
 * session uses the convention, so the Inbox section and its inbox-zero state stay hidden for everyone else.
 */
export function decisionSections<R extends Row>(rows: readonly R[], now: number) {
  const read = rows.map((row) => ({ row, info: SessionDecision.read(row.session.metadata) }))

  const decisions = read
    .flatMap((item) =>
      item.info?.kind === "decision" && SessionDecision.pending(item.info, now)
        ? [{ row: item.row, decision: item.info }]
        : [],
    )
    .toSorted(
      (a, b) => b.decision.priority - a.decision.priority || b.row.session.time.updated - a.row.session.time.updated,
    )

  const digest = read
    .filter((item) => item.info?.kind === "digest")
    .toSorted((a, b) => b.row.session.time.updated - a.row.session.time.updated)
    .at(0)?.row

  const taken = new Set<R>([...decisions.map((item) => item.row), ...(digest ? [digest] : [])])

  return {
    enabled: read.some((item) => item.info !== undefined && item.info.kind !== "agent"),
    decisions,
    digest,
    rest: read.flatMap((item) => (item.info?.kind === "agent" || taken.has(item.row) ? [] : [item.row])),
  }
}
