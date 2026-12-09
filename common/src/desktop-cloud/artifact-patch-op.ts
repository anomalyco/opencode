/**
 * Op names models send beside the documented camelCase `op`.
 * `replace_block` and `type: "setDeckStyle"` are the same op. A name that is
 * not one of `names` is left alone, so the refusal still says it is unknown.
 */
export function canonicalizePatchOp(
  op: Record<string, unknown>,
  names: readonly string[],
): Record<string, unknown> {
  const match = (raw: string): string | undefined => {
    const camel = raw.trim().replace(/[_-]([a-zA-Z])/g, (_, letter: string) => letter.toUpperCase())
    return names.find((name) => name.toLowerCase() === camel.toLowerCase())
  }
  const current = typeof op.op === 'string' ? op.op.trim() : ''
  if (current) {
    const found = match(current)
    if (!found || found === op.op) return op
    return { ...op, op: found }
  }
  for (const key of ['type', 'operation'] as const) {
    const value = op[key]
    if (typeof value !== 'string') continue
    const found = match(value)
    if (!found) continue
    const next: Record<string, unknown> = { ...op, op: found }
    delete next[key]
    return next
  }
  return op
}
