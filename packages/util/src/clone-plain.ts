// Copy plugin-owned containers without copying large strings or losing non-plain values.
export function clonePlain<T>(value: T, seen?: WeakMap<object, unknown>): T {
  if (value === null || typeof value !== "object") return value
  seen ??= new WeakMap()
  const prior = seen.get(value)
  if (prior) return prior as T
  if (Array.isArray(value)) {
    const out = value.slice()
    seen.set(value, out)
    for (let i = 0; i < out.length; i++) {
      if (typeof out[i] === "object") out[i] = clonePlain(out[i], seen)
    }
    return out as T
  }
  const proto = Object.getPrototypeOf(value)
  if (proto !== Object.prototype && proto !== null) return value
  const out: Record<string, unknown> = proto === null ? Object.assign(Object.create(null), value) : { ...value }
  seen.set(value, out)
  for (const key in out) {
    if (Object.hasOwn(out, key) && typeof out[key] === "object") out[key] = clonePlain(out[key], seen)
  }
  return out as T
}
