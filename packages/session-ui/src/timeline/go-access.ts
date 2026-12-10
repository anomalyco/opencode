import type { SessionMessageAssistant } from "@opencode/client/promise"
import { GoRefusal } from "@opencode/schema/go-refusal"
import type { UiI18n } from "@opencode/ui/context/i18n"
import type { TurnErrorInfo } from "./turn-phase-machine"

/**
 * OpenCode Go refusing for its subscription's standing, when OpenCode Console offers a step: ended, waiting for its
 * renewal, or paused until `resetAt`. Anything else stays a plain error.
 */
export function goAccess(message: Pick<SessionMessageAssistant, "error">) {
  if (message.error?.type === "provider.go-limit") return goLimit(message.error.response?.body)

  if (message.error?.type !== "provider.go-access") return {}
  const refusal = GoRefusal.decode(message.error.response?.body)

  if (!refusal) return {}

  // The decoder keeps only an HTTPS link to OpenCode Console; a usage limit's steps belong to the limit line.
  const action = [refusal.action, refusal.secondary].find(
    (item): item is { kind: "renew" | "pay" | "update_payment" | "resume"; url: string } =>
      item?.kind === "renew" || item?.kind === "pay" || item?.kind === "update_payment" || item?.kind === "resume",
  )

  if (!action) return {}

  // Only Go Teams is named, so a Go or Go Plus row reads as before.
  const goTeams = refusal.product === "go-teams" ? true : undefined
  const step = { goActionKind: action.kind, goActionURL: action.url }

  if (refusal.reason === "ended") return { kind: "go-ended" as const, goTeams, ...step }

  if (refusal.reason === "lapsed") return { kind: "go-lapsed" as const, goTeams, ...step }

  if (refusal.reason === "paused") return { kind: "go-paused" as const, resetAt: refusal.resumesAt, goTeams, ...step }

  return {}
}

// A Go usage limit's window and the steps OpenCode Console offered: Use balance, and on the Go plan, Go Plus.
function goLimit(
  body: string | undefined,
): Pick<TurnErrorInfo, "goWindow" | "goUseBalance" | "goUpgrade" | "goTeams"> {
  const refusal = GoRefusal.decode(body)
  const name = refusal?.limitName
  const goWindow = name === "5 hour" || name === "weekly" || name === "monthly" ? name : undefined
  const actions = [refusal?.action, refusal?.secondary]

  return {
    goWindow,
    goUseBalance: actions.find((action) => action?.kind === "extra_usage")?.url,
    goUpgrade: actions.find((action) => action?.kind === "upgrade")?.url,
    goTeams: refusal?.product === "go-teams" ? true : undefined,
  }
}

/** The plan a Go row names: OpenCode Go Teams, or OpenCode Go for Go and Go Plus. */
export function goProductName(row: Pick<TurnErrorInfo, "goTeams">) {
  return row.goTeams ? "OpenCode Go Teams" : "OpenCode Go"
}

/** The name of the Go window a usage limit row names, such as "5-hour", or undefined. */
export function goWindowLabel(row: Pick<TurnErrorInfo, "goWindow">, i18n: UiI18n) {
  if (row.goWindow === "5 hour") return i18n.t("ui.sessionTurn.goLimit.window.fiveHour")

  if (row.goWindow === "weekly") return i18n.t("ui.sessionTurn.goLimit.window.weekly")

  if (row.goWindow === "monthly") return i18n.t("ui.sessionTurn.goLimit.window.monthly")

  return undefined
}

/** The label of the step a Go access row links, naming Go Teams like the composer's tray. */
export function goActionLabel(row: Pick<TurnErrorInfo, "goActionKind" | "goTeams">, i18n: UiI18n) {
  const product = row.goTeams ? "Go Teams" : "Go"

  if (row.goActionKind === "renew") return i18n.t("ui.sessionTurn.goAction.renew", { product })

  if (row.goActionKind === "pay") return i18n.t("ui.sessionTurn.goAction.pay")

  if (row.goActionKind === "update_payment") return i18n.t("ui.sessionTurn.goAction.updatePayment")

  if (row.goActionKind === "resume") return i18n.t("ui.sessionTurn.goAction.resume", { product })

  return undefined
}

/** The status line an error row with a `goAccess` kind shows, or undefined for any other row. */
export function goAccessLine(row: Pick<TurnErrorInfo, "kind" | "resetAt" | "goTeams">, i18n: UiI18n) {
  const product = goProductName(row)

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
