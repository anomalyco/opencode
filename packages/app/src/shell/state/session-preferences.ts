import { Schema } from "effect"
import { createMemo } from "solid-js"
import { reconcile } from "solid-js/store"
import { Persistence } from "@/runtime/persistence/schema"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { useServers } from "@/runtime/server/registry"
import type { HiddenUntilReply, HiddenUntilReplyPreferences } from "@/shell/navigation/contract"
import {
  recentSessionEndpoints,
  recentSessionKey,
  removePin,
  splitRecentSessionKey,
} from "@/shell/titlebar/recent-sessions-model"

const Preferences = Persistence.struct({
  hidden: Persistence.array(Schema.String),
  muted: Persistence.array(Schema.String),
  /** Hide until reply: `recentSessionKey(server, id)` → the session's activity when hidden (server time, ms). See `HiddenUntilReply`. */
  hiddenUntilReply: Persistence.optional(Persistence.record(Schema.Number)),
})

export function createSessionPreferences() {
  const servers = useServers()
  const endpoints = createMemo(() => recentSessionEndpoints(servers.list, servers.ownUrl()))

  const [state, set, , ready] = persisted({ ...Persist.global("session.preferences"), sync: true }, Preferences, {
    hidden: [],
    muted: [],
    hiddenUntilReply: {},
  })

  const key = (server: string, id: string) => recentSessionKey(endpoints().get(server) ?? server, id)

  const identity = (value: string) => {
    const session = splitRecentSessionKey(value)

    return session ? key(session.server, session.sessionID) : value
  }

  const identities = (stored: readonly string[]) => new Set(stored.map(identity))

  const keys = {
    hidden: createMemo(() => identities(state.hidden)),
    muted: createMemo(() => identities(state.muted)),
  }

  // Two routes to one server can each hold an entry; the latest hide wins.
  const hiddenUntilReply = createMemo(
    () =>
      Object.fromEntries(
        Object.entries(state.hiddenUntilReply ?? {})
          .map((entry) => [identity(entry[0]), entry[1]] as const)
          .toSorted((a, b) => a[1] - b[1]),
      ) satisfies HiddenUntilReply,
  )

  const whenReady = (apply: () => void) => {
    if (ready()) return apply()
    void ready.promise?.then(apply)
  }

  // Every stored entry except the session's, whichever route it was saved under.
  const without = (server: string, id: string) =>
    Object.fromEntries(
      Object.entries(state.hiddenUntilReply ?? {}).filter((entry) => identity(entry[0]) !== key(server, id)),
    )

  const hideUntilReply: HiddenUntilReplyPreferences["hideUntilReply"] = (server, id, activity) =>
    whenReady(() => {
      if (hiddenUntilReply()[key(server, id)] === activity) return
      set("hiddenUntilReply", reconcile({ ...without(server, id), [recentSessionKey(server, id)]: activity }))
    })

  const showAgain: HiddenUntilReplyPreferences["showAgain"] = (server, id) =>
    whenReady(() => {
      if (hiddenUntilReply()[key(server, id)] === undefined) return
      set("hiddenUntilReply", reconcile(without(server, id)))
    })

  const update = (kind: keyof typeof keys, server: string, id: string, enabled: boolean) =>
    whenReady(() => {
      if (keys[kind]().has(key(server, id)) === enabled) return
      const value = recentSessionKey(server, id)
      set(kind, (current) => (enabled ? [...current, value] : removePin(current, value, endpoints())))
    })

  return {
    ready,
    hidden: (server: string, id: string) => keys.hidden().has(key(server, id)),
    muted: (server: string, id: string) => keys.muted().has(key(server, id)),
    update,
    hiddenUntilReply,
    /** The session's activity when it was hidden until reply, through the same endpoint identity as `hidden`. */
    hiddenAt: (server: string, id: string): number | undefined => hiddenUntilReply()[key(server, id)],
    hideUntilReply,
    showAgain,
    forget(server: string, id: string) {
      update("hidden", server, id, false)
      update("muted", server, id, false)
      showAgain(server, id)
    },
  }
}
