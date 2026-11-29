export function lazy<T>(fn: () => T) {
  let value: T | undefined
  let loaded = false

  return (): T => {
    if (loaded) return value as T
    const result = fn()
    value = result
    loaded = true
    if (result instanceof Promise) {
      value = result.catch((cause) => {
        loaded = false
        value = undefined
        throw cause
      }) as T
    }
    return value as T
  }
}
