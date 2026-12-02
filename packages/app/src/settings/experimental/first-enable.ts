/** A persisted store's `ready` accessor, with the promise of its first load when it loads asynchronously. */
export type StoreReady = (() => boolean) & { promise: Promise<unknown> | undefined }

/**
 * The first enable of New navigation: switches it on at once, waits for every store the migration reads, then migrates
 * and seeds. Seeding marks the first enable done, so it only happens after a migration that ran: when a store failed to
 * load, or New navigation was switched off or seeded meanwhile, nothing is migrated or seeded and the next enable tries
 * again. Resolves whether it migrated and seeded.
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
