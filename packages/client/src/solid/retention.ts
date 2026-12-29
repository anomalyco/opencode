import { batch, createEffect, onCleanup, untrack, type Accessor } from "solid-js"
import type { Data } from "./data"

const IDLE_TRANSCRIPT_MS = 5 * 60_000

export function createSessionRetention(input: {
  session: Pick<Data["session"], "list" | "root" | "evict" | "get" | "status" | "pending" | "permission" | "form"> & {
    message: Pick<Data["session"]["message"], "list" | "evict">
  }
  current: Accessor<string | undefined>
  keep: Accessor<readonly string[]>
  limit: number
}) {
  // A long-lived family gains a transcript per subagent. Drop the transcripts of subagents idle past the window,
  // keeping their metadata, unless one is viewed, an ancestor of a viewed or kept session, kept, or still working or
  // waiting. Opening one reloads its newest page.
  const sweep = () => {
    const session = input.session
    const shown = new Set<string>()
    for (const id of [input.current(), ...input.keep()])
      for (let walk = id; walk !== undefined && !shown.has(walk); walk = session.get(walk)?.parentID) shown.add(walk)
    const cutoff = Date.now() - IDLE_TRANSCRIPT_MS
    batch(() => {
      for (const info of session.list()) {
        if (!info.parentID || shown.has(info.id) || info.time.idle === undefined || info.time.idle > cutoff) continue
        if (!session.message.list(info.id).length || session.status(info.id) === "running") continue
        if (session.pending.list(info.id).length || session.permission.list(info.id)?.length) continue
        if (session.form.list(info.id)?.length) continue
        session.message.evict(info.id)
      }
    })
  }
  const timer = setInterval(sweep, IDLE_TRANSCRIPT_MS / 2)
  onCleanup(() => clearInterval(timer))

  let previous: string | undefined
  let recent: string[] = []
  let evicted = new Map<string, string>()

  createEffect(() => {
    const viewed = input.current()
    const current = viewed === undefined ? undefined : input.session.root(viewed)
    const keep = new Set(input.keep().map((id) => input.session.root(id)))
    // Resolve again when metadata arrives, but only navigation advances recency.
    recent = [
      ...new Set([
        ...(viewed !== previous && current !== undefined ? [current] : []),
        ...recent.map((id) => input.session.root(id)),
      ]),
    ]
    previous = viewed
    const retained = new Set([...keep, ...recent.filter((id) => !keep.has(id)).slice(0, input.limit)])
    if (current !== undefined) retained.add(current)
    recent = recent.filter((id) => retained.has(id))

    const count = (id: string) => untrack(() => input.session.message.list(id).length)
    const excluded = new Map(
      input.session.list().flatMap((session) => {
        const root = input.session.root(session.id)
        return retained.has(root) ? [] : [[session.id, root] as const]
      }),
    )
    // New descendants and non-retained sessions repopulated by background turns need eviction even when their root was already evicted.
    const roots = new Set(
      [...excluded].filter(([id, root]) => evicted.get(id) !== `${root}:${count(id)}`).map(([, root]) => root),
    )
    untrack(() => roots.forEach((root) => input.session.evict(root)))
    evicted = new Map([...excluded].map(([id, root]) => [id, `${root}:${count(id)}`]))
  })
}
