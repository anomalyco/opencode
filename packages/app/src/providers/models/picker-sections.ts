import type { ProviderAccount } from "@/settings/providers/accounts"
import { consoleProviderGroup } from "@/providers/catalog/console"
import { isFreeModel } from "./models"

type Model = { id: string; provider: { id: string; name: string; integrationID?: string }; cost?: { input: number } }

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

/**
 * `list`: the section is Favorites, Recent or Free instead of a provider. `workspace`: the section is one provider of
 * the Console workspace's OpenCode group, which its `lead` section heads.
 */
export type PickerSection<M> = {
  key: string
  list?: "favorite" | "recent" | "free"
  workspace?: "lead" | "sub"
  items: readonly M[]
}

const modelKey = (model: Model) => `${model.provider.id}:${model.id}`

// Within the workspace's group, OpenCode's own models come first and Go's next; the rest keep their order.
function rank(providerID: string) {
  if (providerID === "opencode") return 0

  if (providerID === "opencode-go") return 1

  return 2
}

/**
 * The model picker's sections in display order. Favorites and Recent lead until a search narrows the list, and their
 * models leave their provider. The Console workspace's providers list together as one OpenCode group at the first
 * one's position: OpenCode's own paid models, then Go's, then the workspace's other providers. Free models leave their
 * provider for a group of their own, always last.
 */
export function pickerSections<M extends Model>(input: {
  /** Provider groups in the order the picker lists providers. */
  groups: readonly Group<M>[]
  /** Every listed model, so a search that hides the workspace root keeps its providers together. */
  all: readonly M[]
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

  const listed = new Set([...favored, ...recent.map(modelKey)])

  const split = splitFreeModels(
    input.groups.map((group) => ({ ...group, items: group.items.filter((item) => !listed.has(modelKey(item))) })),
  )

  const managed = new Set(
    consoleProviderGroup([
      ...new Map(input.all.map((item) => [item.provider.id, item.provider])).values(),
    ])?.providers.map((provider) => provider.id),
  )

  const first = split.groups.findIndex((group) => managed.has(group.category))

  return [
    ...(favorites.length > 0 ? [{ key: "favorite", list: "favorite" as const, items: favorites }] : []),
    ...(recent.length > 0 ? [{ key: "recent", list: "recent" as const, items: recent }] : []),
    ...split.groups.flatMap((group, index) => {
      if (!managed.has(group.category)) return [{ key: group.category, items: group.items }]

      if (index !== first) return []

      return split.groups
        .filter((item) => managed.has(item.category))
        .toSorted((a, b) => rank(a.category) - rank(b.category))
        .map((item, order) => ({
          key: item.category,
          workspace: order === 0 ? ("lead" as const) : ("sub" as const),
          items: item.items,
        }))
    }),
    ...(split.free ? [{ key: "free", list: "free" as const, items: split.free.items }] : []),
  ]
}

/**
 * The picker's OpenCode accounts: its sign-in accounts, the active one first. API keys stay in Settings, so an active
 * key lists none.
 */
export function signInAccounts(accounts: readonly ProviderAccount[]) {
  return accounts[0]?.method === "oauth" ? accounts.filter((account) => account.method === "oauth") : []
}
