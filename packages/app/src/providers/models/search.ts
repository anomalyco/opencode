const normalizeModelSearch = (value: string) =>
  value
    .toLowerCase()
    .replace(/[^\p{Letter}\p{Number}]+/gu, " ")
    .trim()
    .replace(/\s+/g, " ")

const modelNameCollator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" })

// Names sort alphabetically, except that where two names first differ in a version number, the larger version comes
// first: "Opus 5.5", "Opus 5", "Opus 4.8". Splitting on versions puts them at the odd indexes.
export const compareModelNames = (a: string, b: string) => {
  const left = a.split(/(\d+(?:\.\d+)*)/)
  const right = b.split(/(\d+(?:\.\d+)*)/)
  const index = left.findIndex((part, index) => part !== right[index])

  if (index === -1) return 0

  if (index % 2 === 1) return modelNameCollator.compare(right[index] ?? "", left[index])

  return modelNameCollator.compare(left[index], right[index] ?? "")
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
