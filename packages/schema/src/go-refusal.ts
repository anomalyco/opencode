export * as GoRefusal from "./go-refusal.js"

import { Effect, Option, Schema } from "effect"

/** The next step OpenCode Console offers on a Go refusal; clients label it by kind and open its URL. */
export const ActionKind = Schema.Literals([
  "renew",
  "pay",
  "update_payment",
  "resume",
  "extra_usage",
  "upgrade",
  "add_balance",
])
export type ActionKind = typeof ActionKind.Type

export const Action = Schema.Struct({ kind: ActionKind, url: Schema.String })
export type Action = typeof Action.Type

/** What an empty-balance refusal (402) needed balance for: Go's Use balance fallback, or OpenCode API billing. */
export const FundingSource = Schema.Literals(["go_balance", "balance"])
export type FundingSource = typeof FundingSource.Type

/** Why a Go subscription refused: none without one, otherwise the access phase that refused. */
export const Reason = Schema.Literals(["none", "upcoming", "lapsed", "paused", "ended"])
export type Reason = typeof Reason.Type

// A field the gateway adds later, or one of the wrong shape, decodes as absent instead of discarding the rest.
function lenient<S extends Schema.Top>(schema: S) {
  return Schema.optionalKey(schema.pipe(Schema.catchDecoding(() => Effect.succeedNone)))
}

const decodeBody = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      metadata: Schema.Struct({
        workspace: lenient(Schema.String),
        reason: lenient(Reason),
        resumesAt: lenient(Schema.String),
        limitName: lenient(Schema.String),
        product: lenient(Schema.String),
        source: lenient(FundingSource),
        action: lenient(Action),
        secondary: lenient(Action),
      }),
    }),
  ),
)

/** What OpenCode Console's Go refusal says in its envelope's top-level `metadata`, from a provider error body. */
export function decode(body: string | undefined) {
  if (body === undefined) return undefined
  const metadata = Option.getOrUndefined(decodeBody(body))?.metadata
  if (metadata === undefined) return undefined
  const resumesAt = metadata.resumesAt === undefined ? Number.NaN : Date.parse(metadata.resumesAt)
  return {
    ...metadata,
    resumesAt: Number.isNaN(resumesAt) ? undefined : resumesAt,
    workspace: metadata.workspace && /^(?:org|wrk)_[\w-]+$/.test(metadata.workspace) ? metadata.workspace : undefined,
    action: consoleAction(metadata.action),
    secondary: consoleAction(metadata.secondary),
  }
}

// Any provider can send an error body, so only an action that opens OpenCode Console is offered.
function consoleAction(action: Action | undefined) {
  const url = action && URL.parse(action.url)
  if (!url || url.protocol !== "https:" || url.username !== "" || url.password !== "") return undefined
  return url.hostname === "opencode.ai" || url.hostname.endsWith(".opencode.ai")
    ? { ...action, url: url.href }
    : undefined
}

export type Info = NonNullable<ReturnType<typeof decode>>

/** The plan a refusal's `product` names, as notices and steps say it: Go, Go Plus or Go Teams. */
export function planName(product: string | undefined) {
  if (product === "go-teams") return "Go Teams"
  if (product === "go-plus") return "Go Plus"
  return "Go"
}

/** The workspace's Go page in OpenCode Console, or Console's own Go page when the refusal names no workspace. */
export function goPage(workspace: string | undefined) {
  return workspace
    ? `https://opencode.ai/console/${encodeURIComponent(workspace)}/go`
    : "https://opencode.ai/console/go"
}
