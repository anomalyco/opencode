/** A persisted store's `ready` accessor, with the promise of its first load when it loads asynchronously. */
export type StoreReady = (() => boolean) & { promise: Promise<unknown> | undefined }

/**
 * Switches New navigation on at once, then migrates and seeds once every store the migration reads has loaded. Seeding
 * marks the first enable done, so when a store failed to load, or it was switched off or seeded meanwhile, nothing
 * happens and the next enable tries again.
 */
export async function firstEnable(input: {
  stores: StoreReady[]
  enable: () => void
  /** Still on and not seeded yet. */
  pending: () => boolean
  migrate: () => void
  seed: () => void
}) {
  input.enable()

  await Promise.allSettled(input.stores.map((ready) => ready.promise))

  if (!input.pending() || !input.stores.every((ready) => ready())) return false

  input.migrate()
  input.seed()

  return true
}
