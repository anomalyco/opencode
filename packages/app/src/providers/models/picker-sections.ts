import type { ProviderAccount } from "@/settings/providers/accounts"
import { isFreeModel } from "./models"

type Model = { id: string; provider: { id: string }; cost?: { input: number } }

type Group<M> = { category: string; items: M[] }

/** The free models' group, when paid OpenCode models are listed too, so the two keep their own collapsed states. */
export const FREE_GROUP_KEY = "free:opencode"

/**
 * Takes the free models out of their provider into a group of their own, which lists last. When OpenCode has no paid
 * models listed, the group keeps OpenCode's own key, so its collapsed state and a reveal of OpenCode still find it.
 */
export function splitFreeModels<M extends Parameters<typeof isFreeModel>[0]>(groups: readonly Group<M>[]) {
  const paid = groups.flatMap((group) => {
    const items = group.items.filter((item) => !isFreeModel(item))

    return items.length > 0 ? [{ ...group, items }] : []
  })

  const items = groups.flatMap((group) => group.items.filter(isFreeModel))

  return {
    groups: paid,
    free:
      items.length > 0
        ? { category: paid.some((group) => group.category === "opencode") ? FREE_GROUP_KEY : "opencode", items }
        : undefined,
  }
}

/** `list`: the section is Favorites, Recent or Free instead of a provider. */
export type PickerSection<M> = {
  key: string
  list?: "favorite" | "recent" | "free"
  items: readonly M[]
}

const modelKey = (model: Model) => `${model.provider.id}:${model.id}`

/**
 * The model picker's sections in display order. Favorites and Recent lead until a search narrows the list. A favorite
 * leaves its provider, while a recent model stays in its provider group: the recent row is a shortcut, not a move.
 * Every provider lists as its own section, and free models leave their provider for a group of their own, always last.
 */
export function pickerSections<M extends Model>(input: {
  /** Provider groups in the order the picker lists providers. */
  groups: readonly Group<M>[]
  favorites: readonly M[]
  recent: readonly M[]
  searching: boolean
}): PickerSection<M>[] {
  const available = input.searching ? undefined : new Set(input.groups.flatMap((group) => group.items.map(modelKey)))

  const favorites = available ? input.favorites.filter((item) => available.has(modelKey(item))) : []
  const favored = new Set(favorites.map(modelKey))

  const recent = available
    ? input.recent.filter((item) => available.has(modelKey(item)) && !favored.has(modelKey(item)))
    : []

  const split = splitFreeModels(
    input.groups.map((group) => ({ ...group, items: group.items.filter((item) => !favored.has(modelKey(item))) })),
  )

  return [
    ...(favorites.length > 0 ? [{ key: "favorite", list: "favorite" as const, items: favorites }] : []),
    ...(recent.length > 0 ? [{ key: "recent", list: "recent" as const, items: recent }] : []),
    ...split.groups.map((group) => ({ key: group.category, items: group.items })),
    ...(split.free ? [{ key: "free", list: "free" as const, items: split.free.items }] : []),
  ]
}

/**
 * The section that carries OpenCode's account switcher and Go meter: the first provider section of OpenCode's own models
 * or Go's, so the header stays when Favorites, Recent, Free or a search empties one of them.
 */
export function accountSection<M>(sections: readonly PickerSection<M>[]) {
  return sections.find((section) => !section.list && (section.key === "opencode" || section.key === "opencode-go"))?.key
}

/**
 * The picker's OpenCode accounts: its sign-in accounts, the active one first. API keys stay in Settings, so an active
 * key lists none.
 */
export function signInAccounts(accounts: readonly ProviderAccount[]) {
  return accounts[0]?.method === "oauth" ? accounts.filter((account) => account.method === "oauth") : []
}
