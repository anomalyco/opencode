import { Schema } from "effect"
import { createEffect, createMemo, on, onCleanup, untrack, type Accessor } from "solid-js"
import { reconcile } from "solid-js/store"
import { makeEventListener } from "@solid-primitives/event-listener"
import { uuid } from "@opencode/util/uuid"
import { flushPersisted } from "@/runtime/persistence/persist"
import { Persistence } from "@/runtime/persistence/schema"
import { Persist, persisted } from "@/runtime/persistence/storage"
import { usePlatform } from "@/runtime/platform/platform"
import { AUTO_ARCHIVE_INTERVAL, type RowKey } from "./model"

/** A window rewrites its entry at least this often while it runs. */
export const OPEN_SESSIONS_REFRESH = AUTO_ARCHIVE_INTERVAL / 2

/** An entry not rewritten for this long belongs to a window that closed without removing it (a crash, a quit). */
export const OPEN_SESSIONS_STALE = 24 * AUTO_ARCHIVE_INTERVAL

/** Window id → the rows open (or selected) in that window and when it last wrote them (ms). */
export type OpenSessions = Record<string, { keys: RowKey[]; at: number }>

const OpenSessionsSchema = Persistence.struct({
  windows: Persistence.record(Persistence.struct({ keys: Persistence.array(Schema.String), at: Schema.Number })),
})

/**
 * `windowKey`'s entry set to a copy of `keys`, with stale entries of other windows dropped. The same object when the
 * entry already holds `keys`, was written within `OPEN_SESSIONS_REFRESH`, and nothing is stale.
 */
export function publishOpen(state: OpenSessions, windowKey: string, keys: RowKey[], now: number): OpenSessions {
  const own = state[windowKey]

  const others = Object.entries(state).filter((entry) => entry[0] !== windowKey && !stale(entry[1], now))

  const current = own !== undefined && own.at > now - OPEN_SESSIONS_REFRESH && own.keys.join("\n") === keys.join("\n")

  if (current && others.length === Object.keys(state).length - 1) return state

  // A copy: the store adopts the array it is given, and a later write would edit the caller's array in place.
  return Object.fromEntries([...others, [windowKey, { keys: [...keys], at: now }]])
}

export function withoutWindow(state: OpenSessions, windowKey: string): OpenSessions {
  if (!(windowKey in state)) return state

  return Object.fromEntries(Object.entries(state).filter((entry) => entry[0] !== windowKey))
}

/** The rows other windows have open, from entries that are not stale. */
export function openElsewhere(state: OpenSessions, windowKey: string, now: number): RowKey[] {
  return Object.entries(state).flatMap((entry) => (entry[0] === windowKey || stale(entry[1], now) ? [] : entry[1].keys))
}

/**
 * Shares this window's open rows with every other window and browser tab (`navigation.open-sessions`, synced), so
 * auto-archive in any window keeps what is open anywhere. The entry is rewritten when the rows change, when another
 * window's write dropped it, and on each `tick`, and removed when the window goes away.
 */
export function createOpenSessions(input: { open: Accessor<RowKey[]>; tick: Accessor<number> }) {
  const platform = usePlatform()

  // Desktop window ids survive a reload, so a reloaded window replaces its entry. Each browser tab gets its own.
  const windowKey = platform.platform === "desktop" ? platform.windowID : uuid()

  const [state, setState, , ready] = persisted(
    { ...Persist.global("navigation.open-sessions"), sync: true },
    OpenSessionsSchema,
    { windows: {} },
  )

  const write = (next: OpenSessions) => {
    if (next !== state.windows) setState("windows", reconcile(next))
  }

  const own = createMemo(() => {
    const entry = state.windows[windowKey]

    return entry ? `${entry.at}\n${entry.keys.join("\n")}` : ""
  })

  createEffect(
    on([ready, input.open, own, input.tick], (values) => {
      // Writing before the store has loaded would replace the other windows' entries.
      if (!values[0]) return
      untrack(() => write(publishOpen(state.windows, windowKey, values[1], Date.now())))
    }),
  )

  const leave = () => write(withoutWindow(state.windows, windowKey))

  makeEventListener(window, "pagehide", (event) => {
    // A page kept in the back-forward cache can come back.
    if (event.persisted) return
    leave()
    flushPersisted()
  })
  onCleanup(leave)

  return {
    ready,
    /** Rows open in other windows. */
    elsewhere: (now: number) => openElsewhere(state.windows, windowKey, now),
  }
}

function stale(entry: OpenSessions[string], now: number) {
  return entry.at <= now - OPEN_SESSIONS_STALE
}
