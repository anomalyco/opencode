import { createEffect, createMemo, untrack, type Accessor } from "solid-js"
import { useGlobal } from "@/runtime/server/runtime"
import type { HiddenUntilReply, NavigationKey, NavSession, RowKey } from "./model"

/** The agent replied after `hiddenAt`: a request arrived, or its activity moved on and it is no longer running. */
export function repliedSince(session: NavSession, hiddenAt: number) {
  return (
    (session.requestSince !== undefined && session.requestSince > hiddenAt) ||
    (session.activity > hiddenAt && session.status !== "working")
  )
}

export function isHiddenUntilReply(session: NavSession, hiddenAt: number | undefined) {
  return hiddenAt !== undefined && !repliedSince(session, hiddenAt)
}

export function hide(state: HiddenUntilReply, key: NavigationKey, activity: number): HiddenUntilReply {
  return state[key] === activity ? state : { ...state, [key]: activity }
}

export function unhide(state: HiddenUntilReply, key: NavigationKey): HiddenUntilReply {
  if (!(key in state)) return state

  return Object.fromEntries(Object.entries(state).filter((entry) => entry[0] !== key))
}

/** Drops entries whose session replied. Keys with no session in `sessions` stay: not loaded is not deleted. */
export function pruneReplied(state: HiddenUntilReply, sessions: NavSession[]): HiddenUntilReply {
  const byKey = new Map(sessions.map((session) => [session.key, session]))

  const kept = Object.entries(state).filter((entry) => {
    const session = byKey.get(entry[0])

    return !session || !repliedSince(session, entry[1])
  })

  return kept.length === Object.keys(state).length ? state : Object.fromEntries(kept)
}

/**
 * The hidden-until-reply record the view takes (`ViewInput.hiddenUntilReply`), keyed by `NavSession.key` and already
 * pruned. A session that replied is shown again for good and marked unread, unless it is the selected row.
 */
export function createHideUntilReply(
  sessions: Accessor<NavSession[]>,
  selected: Accessor<RowKey | undefined> = () => undefined,
) {
  const global = useGlobal()

  return trackHideUntilReply({
    sessions,
    selected,
    hiddenAt: global.sessionPreferences.hiddenAt,
    showAgain: global.sessionPreferences.showAgain,
    markUnread: (session) => global.serverCtx(session.server)?.notification.session.markUnread(session.id),
  })
}

/** `createHideUntilReply` over explicit stores, so it runs without the Global provider. */
export function trackHideUntilReply(input: {
  sessions: Accessor<NavSession[]>
  selected: Accessor<RowKey | undefined>
  hiddenAt: (server: string, id: string) => number | undefined
  showAgain: (server: string, id: string) => void
  markUnread: (session: NavSession) => void
}) {
  const stored = createMemo(
    () =>
      Object.fromEntries(
        input.sessions().flatMap((session) => {
          const at = input.hiddenAt(session.server, session.id)

          return at === undefined ? [] : [[session.key, at] as const]
        }),
      ) satisfies HiddenUntilReply,
  )

  const pruned = createMemo(() => pruneReplied(stored(), input.sessions()))

  createEffect(() => {
    const kept = pruned()

    const replied = input.sessions().filter((session) => session.key in stored() && !(session.key in kept))

    untrack(() =>
      replied.forEach((session) => {
        input.showAgain(session.server, session.id)

        if (input.selected() !== session.key) input.markUnread(session)
      }),
    )
  })

  return pruned
}
