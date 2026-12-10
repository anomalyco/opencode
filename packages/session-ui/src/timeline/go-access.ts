import type { SessionMessageAssistant } from "@opencode/client/promise"
import { Option, Schema } from "effect"
import { GoRefusal } from "@opencode/schema/go-refusal"
import type { UiI18n } from "@opencode/ui/context/i18n"
import type { TurnErrorInfo } from "./turn-phase-machine"

/**
 * OpenCode Go refusing for its subscription's standing, when OpenCode Console offers a step: ended, waiting for its
 * renewal, or paused until `resetAt`. An empty balance reads as the composer's tray does. Anything else stays a plain
 * error.
 */
export function goAccess(message: Pick<SessionMessageAssistant, "error">) {
  if (message.error?.type === "provider.go-limit") return goLimit(message.error.response?.body)

  if (message.error?.status === 402) return goBalance(message.error.response?.body)

  if (message.error?.type !== "provider.go-access") return {}
  const refusal = GoRefusal.decode(message.error.response?.body)

  if (!refusal) return {}

  // The decoder keeps only an HTTPS link to OpenCode Console; a usage limit's steps belong to the limit line.
  const action = [refusal.action, refusal.secondary].find(
    (item): item is { kind: "renew" | "pay" | "update_payment" | "resume"; url: string } =>
      item?.kind === "renew" || item?.kind === "pay" || item?.kind === "update_payment" || item?.kind === "resume",
  )

  if (!action) return {}

  const goProduct = goPlan(refusal.product)
  const step = { goActionKind: action.kind, goActionURL: action.url }

  if (refusal.reason === "ended") return { kind: "go-ended" as const, goProduct, ...step }

  if (refusal.reason === "lapsed") return { kind: "go-lapsed" as const, goProduct, ...step }

  if (refusal.reason === "paused") return { kind: "go-paused" as const, resetAt: refusal.resumesAt, goProduct, ...step }

  return {}
}

// A Go usage limit's window and the steps OpenCode Console offered: Use balance, and on the Go plan, Go Plus.
function goLimit(
  body: string | undefined,
): Pick<TurnErrorInfo, "goWindow" | "goUseBalance" | "goUpgrade" | "goProduct"> {
  const refusal = GoRefusal.decode(body)
  const name = refusal?.limitName
  const goWindow = name === "5 hour" || name === "weekly" || name === "monthly" ? name : undefined
  const actions = [refusal?.action, refusal?.secondary]

  return {
    goWindow,
    goUseBalance: actions.find((action) => action?.kind === "extra_usage")?.url,
    goUpgrade: actions.find((action) => action?.kind === "upgrade")?.url,
    goProduct: goPlan(refusal?.product),
  }
}

// OpenCode Console refusing for an empty balance, behind Go's Use balance or for OpenCode API billing, with the Add
// balance step it offered. Without one the line says who can take it, unless Console sent a step this client doesn't
// know, as the composer's tray does.
function goBalance(body: string | undefined): Pick<TurnErrorInfo, "kind" | "goActionKind" | "goActionURL"> {
  const refusal = GoRefusal.decode(body)

  if (refusal?.source === undefined) return {}
  const kind = refusal.source === "go_balance" ? ("go-balance" as const) : ("balance" as const)
  const action = [refusal.action, refusal.secondary].find((item) => item?.kind === "add_balance")

  if (action) return { kind, goActionKind: "add_balance", goActionURL: action.url }

  if (refusal.workspace === undefined || rawAction(body)) return {}

  return { kind }
}

const decodeRawActions = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      metadata: Schema.Struct({ action: Schema.optional(Schema.Unknown), secondary: Schema.optional(Schema.Unknown) }),
    }),
  ),
)

function rawAction(body: string | undefined) {
  const metadata = Option.getOrUndefined(decodeRawActions(body))?.metadata

  return metadata?.action !== undefined || metadata?.secondary !== undefined
}

// The plan OpenCode Console names in its refusal when it isn't Go itself, so its line can name it.
function goPlan(product: string | undefined): TurnErrorInfo["goProduct"] {
  return product === "go-plus" || product === "go-teams" ? product : undefined
}

/** The plan a Go row names: OpenCode Go, Go Plus or Go Teams. */
export function goProductName(row: Pick<TurnErrorInfo, "goProduct">) {
  return `OpenCode ${goShortName(row)}`
}

// The plan as a step names it, such as "Renew Go Plus".
function goShortName(row: Pick<TurnErrorInfo, "goProduct">) {
  if (row.goProduct === "go-teams") return "Go Teams"

  if (row.goProduct === "go-plus") return "Go Plus"

  return "Go"
}

/** The name of the Go window a usage limit row names, such as "5-hour", or undefined. */
export function goWindowLabel(row: Pick<TurnErrorInfo, "goWindow">, i18n: UiI18n) {
  if (row.goWindow === "5 hour") return i18n.t("ui.sessionTurn.goLimit.window.fiveHour")

  if (row.goWindow === "weekly") return i18n.t("ui.sessionTurn.goLimit.window.weekly")

  if (row.goWindow === "monthly") return i18n.t("ui.sessionTurn.goLimit.window.monthly")

  return undefined
}

/** The label of the step a Go access row links, naming Go Plus or Go Teams like the composer's tray. */
export function goActionLabel(row: Pick<TurnErrorInfo, "goActionKind" | "goProduct">, i18n: UiI18n) {
  const product = goShortName(row)

  if (row.goActionKind === "renew") return i18n.t("ui.sessionTurn.goAction.renew", { product })

  if (row.goActionKind === "pay") return i18n.t("ui.sessionTurn.goAction.pay")

  if (row.goActionKind === "update_payment") return i18n.t("ui.sessionTurn.goAction.updatePayment")

  if (row.goActionKind === "resume") return i18n.t("ui.sessionTurn.goAction.resume", { product })

  if (row.goActionKind === "add_balance") return i18n.t("ui.sessionTurn.goAction.addBalance")

  return undefined
}

/** The status line an error row with a `goAccess` kind shows, or undefined for any other row. */
export function goAccessLine(
  row: Pick<TurnErrorInfo, "kind" | "resetAt" | "goProduct" | "goActionKind">,
  i18n: UiI18n,
) {
  const product = goProductName(row)

  if (row.kind === "go-balance" || row.kind === "balance") {
    const title =
      row.kind === "go-balance"
        ? `${i18n.t("ui.sessionTurn.goBalance.goTitle")} ${i18n.t("ui.sessionTurn.goBalance.empty")}`
        : i18n.t("ui.sessionTurn.goBalance.title")

    return row.goActionKind ? title : `${title} ${i18n.t("ui.sessionTurn.goBalance.ownerOrAdmin")}`
  }

  if (row.kind === "go-ended") return i18n.t("ui.sessionTurn.goAccess.ended", { product })

  if (row.kind === "go-lapsed") return i18n.t("ui.sessionTurn.goAccess.lapsed", { product })

  if (row.kind !== "go-paused") return undefined

  if (row.resetAt === undefined || !Number.isFinite(row.resetAt))
    return i18n.t("ui.sessionTurn.goAccess.pausedUndated", { product })

  return i18n.t("ui.sessionTurn.goAccess.paused", {
    product,
    date: new Intl.DateTimeFormat(i18n.locale(), { month: "short", day: "numeric" }).format(row.resetAt),
  })
}
