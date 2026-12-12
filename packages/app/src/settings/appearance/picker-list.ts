/** Filters options by a trimmed query, matching through the caller's own `match`. */
export function filterList<O>(options: readonly O[], query: string, match: (option: O, query: string) => boolean): O[] {
  const trimmed = query.trim()

  if (trimmed.length === 0) return [...options]

  return options.filter((option) => match(option, trimmed))
}

/** The option key a keyboard direction moves to, wrapping at the ends. */
export function resolveListTarget(
  direction: "next" | "prev" | "first" | "last",
  activeKey: string,
  keys: readonly string[],
): string {
  const length = keys.length

  if (direction === "first") return keys[0]!

  if (direction === "last") return keys[length - 1]!

  const index = keys.indexOf(activeKey)

  if (index === -1) return direction === "next" ? keys[0]! : keys[length - 1]!

  const offset = direction === "next" ? 1 : -1

  return keys[(index + offset + length) % length]!
}
