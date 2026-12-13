import type { SessionInfo } from "@opencode/client/promise"

export type InboxServerCutoffs = Readonly<Record<string, number>>

/**
 * Reconciles persisted per-server inbox cutoffs against the currently known server scopes.
 *
 * - On first initialization (`current === undefined`), existing servers start at `0` (no cutoff) so upgrading
 *   or opening the inbox for the first time does not hide sessions from already-connected servers.
 * - Once initialized, any newly added server scope starts at `now` so its older history does not flood the inbox.
 * - Returns `undefined` when nothing changed or when no servers are known yet.
 */
export function reconcileInboxServerCutoffs(
  current: InboxServerCutoffs | undefined,
  scopes: readonly string[],
  now: number,
  replacements?: ReadonlyMap<string, string>,
): Record<string, number> | undefined {
  if (scopes.length === 0) return

  if (current === undefined) {
    return Object.fromEntries(scopes.map((scope) => [scope, 0]))
  }

  let next: Record<string, number> | undefined

  for (const scope of scopes) {
    if (current[scope] !== undefined) continue
    next ??= { ...current }
    next[scope] = now
  }

  // A new connection can be listed before its first health probe identifies the database.
  for (const [previous, scope] of replacements ?? []) {
    const cutoff = current[previous]

    if (cutoff === undefined || cutoff >= ((next ?? current)[scope] ?? now)) continue
    next ??= { ...current }
    next[scope] = cutoff
  }

  return next
}

/**
 * Whether a settled session passes its server's inbox cutoff.
 * A cutoff of `0` or `undefined` means no cutoff.
 */
export function inboxPassesCutoff(
  session: Pick<SessionInfo, "time">,
  since: number | undefined,
  cutoff: number | undefined,
) {
  if (!cutoff) return true

  const activity = Math.max(since ?? 0, session.time.updated, session.time.created)

  return activity >= cutoff
}

/**
 * Whether an archived session passes its server's inbox cutoff.
 * A cutoff of `0` or `undefined` means no cutoff.
 */
export function inboxArchivedPassesCutoff(session: Pick<SessionInfo, "time">, cutoff: number | undefined) {
  if (!cutoff) return true

  return (session.time.archived ?? 0) >= cutoff
}
