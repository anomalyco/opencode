export type SidebarSelectionState =
  | { readonly status: "idle" }
  | {
      readonly status: "selected"
      readonly keys: readonly string[]
      readonly anchor: string
    }

export type SidebarSelectionEvent =
  | {
      readonly type: "range"
      readonly key: string
      readonly orderedKeys: readonly string[]
      readonly activeKey?: string
      readonly additive?: boolean
    }
  | {
      readonly type: "toggle"
      readonly key: string
      readonly orderedKeys: readonly string[]
    }
  | {
      readonly type: "prune"
      readonly availableKeys: ReadonlySet<string>
    }
  | { readonly type: "clear" }

export const INITIAL_SIDEBAR_SELECTION_STATE: SidebarSelectionState = Object.freeze({ status: "idle" })

const EMPTY_KEYS: readonly string[] = Object.freeze([])

function sameKeys(a: readonly string[], b: readonly string[]) {
  return a.length === b.length && a.every((key, index) => key === b[index])
}

export function transitionSidebarSelection(
  state: SidebarSelectionState,
  event: SidebarSelectionEvent,
): SidebarSelectionState {
  if (event.type === "clear") return state.status === "idle" ? state : INITIAL_SIDEBAR_SELECTION_STATE

  if (event.type === "prune") {
    if (state.status === "idle") return state
    const keys = state.keys.filter((key) => event.availableKeys.has(key))

    if (keys.length === 0) return INITIAL_SIDEBAR_SELECTION_STATE
    const anchor = event.availableKeys.has(state.anchor) ? state.anchor : keys[0]

    if (keys.length === state.keys.length && anchor === state.anchor) return state

    return { status: "selected", keys, anchor }
  }

  if (event.type === "toggle") {
    if (!event.orderedKeys.includes(event.key)) return state

    if (state.status === "idle") return { status: "selected", keys: [event.key], anchor: event.key }

    if (state.keys.includes(event.key)) {
      const keys = state.keys.filter((key) => key !== event.key)

      if (keys.length === 0) return INITIAL_SIDEBAR_SELECTION_STATE
      const anchor = state.anchor === event.key ? keys[keys.length - 1] : state.anchor

      return { status: "selected", keys, anchor }
    }

    const nextSet = new Set([...state.keys, event.key])
    const keys = event.orderedKeys.filter((key) => nextSet.has(key))

    return { status: "selected", keys, anchor: event.key }
  }

  const targetIndex = event.orderedKeys.indexOf(event.key)

  if (targetIndex === -1) return state

  const anchor =
    state.status === "selected" && event.orderedKeys.includes(state.anchor)
      ? state.anchor
      : event.activeKey && event.orderedKeys.includes(event.activeKey)
        ? event.activeKey
        : event.key

  const anchorIndex = event.orderedKeys.indexOf(anchor)
  const start = Math.min(anchorIndex, targetIndex)
  const end = Math.max(anchorIndex, targetIndex)
  const range = event.orderedKeys.slice(start, end + 1)

  const keys =
    event.additive && state.status === "selected"
      ? (() => {
          const combined = new Set([...state.keys, ...range])

          return event.orderedKeys.filter((key) => combined.has(key))
        })()
      : range

  if (state.status === "selected" && state.anchor === anchor && sameKeys(state.keys, keys)) return state

  return { status: "selected", keys, anchor }
}

export function selectSidebarSelectionActive(state: SidebarSelectionState) {
  return state.status === "selected"
}

export function selectSidebarSelectionCount(state: SidebarSelectionState) {
  return state.status === "selected" ? state.keys.length : 0
}

export function selectSidebarSelectionKeys(state: SidebarSelectionState) {
  return state.status === "selected" ? state.keys : EMPTY_KEYS
}

export function selectSidebarSelected(state: SidebarSelectionState, key: string) {
  return state.status === "selected" && state.keys.includes(key)
}

/**
 * Deleting a session also deletes its subagents, so a target whose ancestor is selected too is dropped. Deleting both
 * races the server's cascade: whichever request comes second fails, and a failed cascade leaves siblings behind.
 */
export function selectSidebarDeleteRoots<T extends SidebarDeleteTarget>(
  targets: readonly T[],
  parentID: (server: T["server"], sessionID: string) => string | undefined,
) {
  const selected = new Set(targets.map((target) => `${target.server}\u0000${target.session.id}`))

  return targets.filter((target) => {
    const seen = new Set<string>()
    let current = target.session.parentID

    while (current !== undefined && !seen.has(current)) {
      if (selected.has(`${target.server}\u0000${current}`)) return false
      seen.add(current)
      current = parentID(target.server, current)
    }

    return true
  })
}

type SidebarDeleteTarget = {
  readonly server: string
  readonly session: { readonly id: string; readonly parentID?: string }
}
