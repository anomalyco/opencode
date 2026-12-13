export * as ModelsDev from "./models-dev.js"

import { Schema } from "effect"
import { ephemeral, inventory } from "./event.js"

const Refreshed = ephemeral({
  type: "models-dev.refreshed",
  schema: {},
})

/** The keys a catalog response killed. Global, so every Location's flags are resynced. */
const Killed = ephemeral({
  type: "experimental.models-dev.killed",
  schema: { killed: Schema.Array(Schema.String) },
})

export const Event = { Refreshed, Killed, Definitions: inventory(Refreshed, Killed) }
