import type { SessionTab, Tab, TabInfo } from "./tabs"
import type { TabStorage } from "./schema"

export type ClosedTab = typeof TabStorage.ClosedTab.Type

const CLOSED_TAB_LIMIT = 100

// Only session tabs are recorded; closing a draft tab deletes its persisted
// state, so a reopened draft would come back empty anyway.
export function pushClosedTab(stack: ClosedTab[], tab: Tab, index: number, info?: TabInfo): ClosedTab[] {
  if (tab.type !== "session") return stack

  const entry: ClosedTab = { tab: { ...tab }, index, closed: Date.now() }

  if (info) entry.info = { ...info }

  return [...stack.filter((item) => !sameTab(item.tab, tab)), entry].slice(-CLOSED_TAB_LIMIT)
}

export function listClosedTabs(stack: ClosedTab[], tabs: Tab[]) {
  const seen = new Set<string>()

  return stack.toReversed().filter((entry) => {
    const key = `${entry.tab.server}\n${entry.tab.sessionId}`

    if (seen.has(key)) return false
    seen.add(key)

    return !isOpen(tabs, entry.tab)
  })
}

export type TakenClosedTab = { entry?: ClosedTab; stack: ClosedTab[] }

// Pops the most recently closed tab that is not open again (and not skipped, e.g. on a hidden server),
// discarding stale entries along the way while leaving skipped entries in place.
export function takeClosedTab(
  stack: ClosedTab[],
  tabs: Tab[],
  target?: SessionTab,
  skip?: (entry: ClosedTab) => boolean,
): TakenClosedTab {
  if (target) {
    const index = stack.findLastIndex((entry) => sameTab(entry.tab, target))
    const entry = stack[index]

    if (!entry || isOpen(tabs, entry.tab)) return { stack }

    return { entry, stack: [...stack.slice(0, index), ...stack.slice(index + 1)] }
  }

  const remaining = [...stack]

  for (let i = remaining.length - 1; i >= 0; i--) {
    const entry = remaining[i]

    if (!entry) continue

    if (isOpen(tabs, entry.tab)) {
      remaining.splice(i, 1)
      continue
    }

    if (skip?.(entry)) continue

    remaining.splice(i, 1)

    return { entry, stack: remaining }
  }

  return { stack: remaining }
}

// When the tab takeClosedTab would pop closed; tabs closed before times were recorded count as oldest.
export function latestClosedTime(stack: ClosedTab[], tabs: Tab[], skip?: (entry: ClosedTab) => boolean) {
  const entry = stack.findLast((item) => !isOpen(tabs, item.tab) && !skip?.(item))

  return entry ? (entry.closed ?? 0) : undefined
}

export function removeClosedTabs(stack: ClosedTab[], server: SessionTab["server"], sessionIDs: string[]) {
  const removed = new Set(sessionIDs)

  return stack.filter((entry) => entry.tab.server !== server || !removed.has(entry.tab.sessionId))
}

export function nextTabAfterClose(tabs: Tab[], index: number, active: boolean, skip?: (tab: Tab) => boolean) {
  if (!active) return undefined

  for (let i = index + 1; i < tabs.length; i++) {
    const tab = tabs[i]

    if (tab && !skip?.(tab)) return tab
  }

  for (let i = index - 1; i >= 0; i--) {
    const tab = tabs[i]

    if (tab && !skip?.(tab)) return tab
  }

  return null
}

function isOpen(tabs: Tab[], tab: SessionTab) {
  return tabs.some((item) => item.type === "session" && sameTab(item, tab))
}

function sameTab(first: SessionTab, second: SessionTab) {
  return first.server === second.server && first.sessionId === second.sessionId
}
