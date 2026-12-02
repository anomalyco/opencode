import { ServerKey } from "@/runtime/server/persistence"
import { pinKey, pinnedRefs, type PinItem, type PinsState } from "@/shell/tabs/pins"
import { tabKey, type Tab } from "@/shell/tabs/tabs"
import { splitRecentSessionKey } from "@/shell/titlebar/recent-sessions-model"
import type { TabGroupsState } from "@/shell/titlebar/tab-groups"
import { navigationKey, type NavigationGroup, type NavigationGroups, type NavigationKey } from "./model"

type Member = { key: NavigationKey; group: string }

/** The window's manual tab groups into `navigation.groups`. Groups and memberships already there win. */
export function migrateTabGroups(old: TabGroupsState, tabs: Tab[], current: NavigationGroups) {
  const ids = new Set(old.manualGroups.map((group) => group.id))

  const members = tabs.flatMap((tab): Member[] => {
    if (tab.type !== "session") return []

    const group = old.manualAssignments[tabKey(tab)]

    return group !== undefined && ids.has(group) ? [{ key: navigationKey(tab.server, tab.sessionId), group }] : []
  })

  return addMembers(
    current,
    old.manualGroups.map((group) => ({ id: group.id, name: group.name, color: group.color })),
    members,
  )
}

/**
 * The Consolidated prototype still reads `navigation.pins` folders, so they stay as they are. Each folder is copied
 * into a manual group with its sessions, and Recent's pins are appended as plain pins.
 */
export function migratePins(oldRecent: readonly string[], pins: PinsState, groups: NavigationGroups) {
  const folders = pins.items.filter((item) => item.type === "group")

  const members = folders.flatMap((folder) =>
    folder.sessions.map((session) => ({ key: navigationKey(session.server, session.sessionId), group: folder.id })),
  )

  const pinned = new Set(pinnedRefs(pins).map(pinKey))

  const recent = oldRecent.flatMap((key): PinItem[] => {
    const ref = splitRecentSessionKey(key)

    if (!ref?.server || !ref.sessionID) return []

    const item: PinItem = { type: "session", server: ServerKey.make(ref.server), sessionId: ref.sessionID }

    if (pinned.has(pinKey(item))) return []
    pinned.add(pinKey(item))

    return [item]
  })

  return {
    pins: recent.length === 0 ? pins : { ...pins, items: [...pins.items, ...recent] },
    groups: addMembers(
      groups,
      folders.map((folder) => ({ id: folder.id, name: folder.name, color: folder.color })),
      members,
    ),
  }
}

/**
 * Adds memberships for sessions in no group yet, the groups they need that `current` lacks (in `source` order), and
 * their keys at the end of `order`. Existing groups and memberships win; groups nobody joins are not added.
 */
function addMembers(current: NavigationGroups, source: NavigationGroup[], members: Member[]): NavigationGroups {
  // The first group a session appears in wins.
  const added = new Map(
    members
      .toReversed()
      .flatMap((member) => (current.membership[member.key] === undefined ? [[member.key, member.group] as const] : [])),
  )

  if (added.size === 0) return current

  const keys = [...new Set(members.flatMap((member) => (added.has(member.key) ? [member.key] : [])))]

  const used = new Set(added.values())

  const known = new Set(current.groups.map((group) => group.id))

  const ordered = new Set(current.order)

  return {
    groups: [...current.groups, ...source.filter((group) => used.has(group.id) && !known.has(group.id))],
    membership: { ...current.membership, ...Object.fromEntries(added) },
    order: [...current.order, ...keys.filter((key) => !ordered.has(key))],
  }
}
