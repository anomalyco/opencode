import { Context, Effect } from "effect"
import type { SqlClient } from "effect/sql/SqlClient"

export class OwnershipLost extends Error {
  override readonly name = "OwnershipLost"

  constructor() {
    super("Execution ownership was lost")
  }
}

/** A check against the same SQLite connection as the write it protects. */
export const WriteFence = Context.Reference<((client: SqlClient) => Effect.Effect<void>) | undefined>(
  "@opencode/Database/WriteFence",
  { defaultValue: () => undefined },
)
