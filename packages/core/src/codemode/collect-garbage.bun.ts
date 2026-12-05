/** Runs a full, synchronous garbage collection. */
export const collectGarbage = () => Bun.gc(true)
