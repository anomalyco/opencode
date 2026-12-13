import { Schema } from "effect"
import { Persistence } from "@/runtime/persistence/schema"
import { Persist, persisted } from "@/runtime/persistence/storage"
import {
  EMPTY_NAVIGATION_GROUPS,
  GROUP_COLORS,
  type GroupColor,
  type NavigationGroup,
  type NavigationGroups,
  type NavigationKey,
} from "./model"

export const NavigationGroupsSchema = Persistence.struct({
  groups: Persistence.array(
    Persistence.struct({ id: Schema.String, name: Schema.String, color: Schema.Literals(GROUP_COLORS) }),
  ),
  membership: Persistence.record(Schema.String),
  order: Persistence.array(Schema.String),
})

export function createGroup(state: NavigationGroups, group: NavigationGroup, keys: NavigationKey[]) {
  if (state.groups.some((item) => item.id === group.id)) return state

  const membership = { ...state.membership, ...Object.fromEntries(keys.map((key) => [key, group.id])) }

  const left = keys.flatMap((key) => state.membership[key] ?? [])

  return { ...state, groups: withoutEmpty([...state.groups, group], membership, left), membership }
}

export function renameGroup(state: NavigationGroups, id: string, name: string) {
  return updateGroup(state, id, (group) => (group.name === name ? group : { ...group, name }))
}

export function recolorGroup(state: NavigationGroups, id: string, color: GroupColor) {
  return updateGroup(state, id, (group) => (group.color === color ? group : { ...group, color }))
}

/** Removes the group; its sessions stay, ungrouped. */
export function ungroup(state: NavigationGroups, id: string): NavigationGroups {
  if (!state.groups.some((group) => group.id === id)) return state

  return {
    ...state,
    groups: state.groups.filter((group) => group.id !== id),
    membership: Object.fromEntries(Object.entries(state.membership).filter((entry) => entry[1] !== id)),
  }
}

/** Moves a session into a group, or out of every group with `group: undefined`. Removes groups left empty. */
export function assignGroup(state: NavigationGroups, key: NavigationKey, group: string | undefined): NavigationGroups {
  if (state.membership[key] === group) return state

  if (group !== undefined && !state.groups.some((item) => item.id === group)) return state

  const membership = Object.fromEntries([
    ...Object.entries(state.membership).filter((entry) => entry[0] !== key),
    ...(group === undefined ? [] : [[key, group] as const]),
  ])

  return { ...state, groups: withoutEmpty(state.groups, membership, state.membership[key] ?? []), membership }
}

/** Moves a session before `before` in manual order, or to the end. */
export function moveSession(state: NavigationGroups, key: NavigationKey, before: NavigationKey | undefined) {
  if (before === key) return state

  const rest = state.order.filter((item) => item !== key)

  const index = before === undefined ? rest.length : Math.max(0, rest.indexOf(before))

  const order = [...rest.slice(0, index), key, ...rest.slice(index)]

  if (order.length === state.order.length && order.every((item, i) => item === state.order[i])) return state

  return { ...state, order }
}

export function pruneGroups(state: NavigationGroups, keep: (key: NavigationKey) => boolean): NavigationGroups {
  const membership = Object.entries(state.membership).filter((entry) => keep(entry[0]))

  const order = state.order.filter(keep)

  if (membership.length === Object.keys(state.membership).length && order.length === state.order.length) return state

  return { ...state, membership: Object.fromEntries(membership), order }
}

/** Drops the groups in `left` (ones a session just left) that no session belongs to any more. */
function withoutEmpty(groups: NavigationGroup[], membership: Record<NavigationKey, string>, left: string | string[]) {
  const used = new Set(Object.values(membership))

  const emptied = new Set([left].flat().filter((id) => !used.has(id)))

  if (emptied.size === 0) return groups

  return groups.filter((group) => !emptied.has(group.id))
}

function updateGroup(state: NavigationGroups, id: string, update: (group: NavigationGroup) => NavigationGroup) {
  const index = state.groups.findIndex((group) => group.id === id)

  const current = state.groups[index]

  if (!current) return state

  const next = update(current)

  if (next === current) return state

  return { ...state, groups: state.groups.with(index, next) }
}

/**
 * The manual groups of tabs and of Group by Manual, persisted for every window. Create it once and share it between
 * the tabs and the Sessions list: two instances in one window do not see each other's writes.
 */
export function createNavigationGroups() {
  const [state, setState, , ready] = persisted(
    { ...Persist.global("navigation.groups"), sync: true },
    NavigationGroupsSchema,
    EMPTY_NAVIGATION_GROUPS,
  )

  const snapshot = (): NavigationGroups => ({ groups: state.groups, membership: state.membership, order: state.order })

  const apply = (next: (current: NavigationGroups) => NavigationGroups) => {
    const current = snapshot()

    const result = next(current)

    if (result !== current) setState(result)
  }

  return {
    ready,
    state: snapshot,
    groups: () => state.groups,
    groupOf: (key: NavigationKey) => state.groups.find((group) => group.id === state.membership[key]),
    create: (group: NavigationGroup, keys: NavigationKey[]) => apply((value) => createGroup(value, group, keys)),
    rename: (id: string, name: string) => apply((value) => renameGroup(value, id, name)),
    recolor: (id: string, color: GroupColor) => apply((value) => recolorGroup(value, id, color)),
    ungroup: (id: string) => apply((value) => ungroup(value, id)),
    assign: (key: NavigationKey, group: string | undefined) => apply((value) => assignGroup(value, key, group)),
    move: (key: NavigationKey, before: NavigationKey | undefined) => apply((value) => moveSession(value, key, before)),
    prune: (keep: (key: NavigationKey) => boolean) => apply((value) => pruneGroups(value, keep)),
  }
}

export type NavigationGroupsStore = ReturnType<typeof createNavigationGroups>
