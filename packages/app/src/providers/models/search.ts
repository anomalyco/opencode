const normalizeModelSearch = (value: string) =>
  value
    .toLowerCase()
    .replace(/[^\p{Letter}\p{Number}]+/gu, " ")
    .trim()
    .replace(/\s+/g, " ")

// Text sorts alphabetically and version numbers newest first, so "Opus 5.5" lists before "Opus 5" and "Opus 4.8".
export const compareModelNames = (a: string, b: string) => {
  const left = modelNameParts(a)
  const right = modelNameParts(b)
  const index = left.findIndex((part, index) => index < right.length && compareParts(part, right[index]) !== 0)

  if (index !== -1) return compareParts(left[index], right[index])

  return left.length - right.length || a.localeCompare(b)
}

type ModelNamePart = { type: "text"; text: string } | { type: "version"; version: number[] }

// Text and version parts in order: "Claude Opus 4.8" is the text "Claude Opus", then the version [4, 8].
const modelNameParts = (name: string) =>
  name.split(/(\d+(?:\.\d+)*)/).flatMap((part, index): ModelNamePart[] => {
    if (index % 2 === 1) return [{ type: "version", version: part.split(".").map(Number) }]
    const text = part.replace(/[^\p{Letter}]+/gu, " ").trim()

    return text ? [{ type: "text", text }] : []
  })

const compareParts = (a: ModelNamePart, b: ModelNamePart) => {
  if (a.type === "text" && b.type === "text") return a.text.localeCompare(b.text, undefined, { sensitivity: "base" })

  // A version sorts before text at the same place, as a digit sorts before a letter.
  if (a.type === "text") return 1

  if (b.type === "text") return -1

  // Newest first: the larger number at the first difference, then the longer version (5.5 before 5).
  const right = b.version
  const index = a.version.findIndex((part, index) => part !== right[index])

  if (index === -1) return right.length - a.version.length

  return (right[index] ?? -1) - a.version[index]
}

const compactModelSearch = (value: string) => normalizeModelSearch(value).replaceAll(" ", "")

export const matchesModelSearch = (query: string, values: string[]) => {
  const search = normalizeModelSearch(query)

  if (!search) return true

  const compactSearch = compactModelSearch(query)

  return values.some(
    (value) => normalizeModelSearch(value).includes(search) || compactModelSearch(value).includes(compactSearch),
  )
}
