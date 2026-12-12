type ModelRef = { providerID: string; modelID: string }

/**
 * IDs of OpenCode's pay-as-you-go models that OpenCode Go also serves. Both copies share a name, but the OpenCode copy
 * always bills the balance, so with Go connected the model pickers label it. Free models are left out, and without Go
 * models the set is empty.
 */
export function balanceTwins(models: readonly (ModelRef & { free: boolean })[]) {
  const go = new Set(models.filter((item) => item.providerID === "opencode-go").map((item) => item.modelID))

  return new Set(
    models
      .filter((item) => item.providerID === "opencode" && !item.free && go.has(item.modelID))
      .map((item) => item.modelID),
  )
}

/** Lists each Go model directly ahead of its OpenCode copy where a list holds both, keeping every other position. */
export function goFirst<T>(items: readonly T[], ref: (item: T) => ModelRef) {
  const index = new Map(items.map((item, position) => [key(ref(item)), position]))

  const rank = (item: T, position: number) => {
    const value = ref(item)

    if (value.providerID !== "opencode" && value.providerID !== "opencode-go") return position
    const twin = index.get(
      key({ providerID: value.providerID === "opencode" ? "opencode-go" : "opencode", modelID: value.modelID }),
    )

    return Math.min(position, twin ?? position)
  }

  return items
    .map((item, position) => ({ item, rank: rank(item, position), go: ref(item).providerID === "opencode-go" }))
    .toSorted((a, b) => a.rank - b.rank || Number(b.go) - Number(a.go))
    .map((entry) => entry.item)
}

function key(value: ModelRef) {
  return `${value.providerID}:${value.modelID}`
}
