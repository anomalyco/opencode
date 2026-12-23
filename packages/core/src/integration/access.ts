import type { Effect } from "effect"
import type { Integration } from "../integration.js"

type Access = Pick<Integration.Info, "id" | "name" | "connections">

// Keep the reader private to Core. Each run resolves current credentials and environment variables.
export const providerAccess = new WeakMap<Integration.Interface, Effect.Effect<Access[]>>()
