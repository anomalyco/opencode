export const stringWidth = (() => {
  const cache = new Map<string, number>()
  const limit = 4096
  return (value: string) => {
    const cached = cache.get(value)
    if (cached !== undefined) {
      cache.delete(value)
      cache.set(value, cached)
      return cached
    }
    const width = Bun.stringWidth(value)
    if (cache.size >= limit) cache.delete(cache.keys().next().value!)
    cache.set(value, width)
    return width
  }
})()
