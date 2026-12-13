import { createMemo, type Accessor } from "solid-js"
import type { SessionInfo } from "@opencode/client/promise"
import type { Data } from "@opencode/client/solid"
import { useGlobal, type ServerCtx } from "@/runtime/server/runtime"
import { sessionPermissionRequest, sessionFormRequest } from "@/session/requests/session-request-tree"
import { needsUser } from "@/session/requests/auto-approve-machine"
import type { ServerConnection } from "@/runtime/server/registry"
import { projectSettingsKey, useSettings } from "@/settings/model"
import { useTabs } from "@/shell/tabs/tabs"

type ServerData = Data

type SessionRequestCtx = {
  data: ServerData
  autoApprove: Pick<ServerCtx["autoApprove"], "state">
}

type SessionStatusCtx = SessionRequestCtx & {
  notification: { session: Pick<ServerCtx["notification"]["session"], "unread"> }
}

// Without a server (no session in view) the session reads as idle and read.
export function useSessionTabAvatarState(
  server: Accessor<ServerConnection.Key | undefined>,
  sessionId: Accessor<string>,
  root?: Accessor<boolean>,
  snapshot?: Accessor<SessionInfo | undefined>,
) {
  const global = useGlobal()
  const settings = useSettings()

  const serverCtx = createMemo(() => {
    const key = server()

    return key ? global.serverCtx(key) : undefined
  })

  const needsAttention = createMemo(() => {
    const ctx = serverCtx()

    if (!ctx) return false

    const project = projectSettingsKey(ctx.sdk.scope, ctx.data.session.get(sessionId())?.projectID)

    return attention(ctx, sessionId(), settings.permissions.autoApproves(project))
  })

  const unread = createMemo(
    () => needsAttention() || (serverCtx()?.notification.session.unread(sessionId(), snapshot?.()) ?? false),
  )

  const loading = createMemo(() => {
    const data = serverCtx()?.data

    if (!data) return false

    if (needsAttention()) return false

    return running(data, sessionId(), !!root?.())
  })

  return { unread, loading, attention: needsAttention }
}

// The pending permission and form request that waits on the user anywhere in the session or its descendants.
// A permission counts by the same rule as the dock, so one auto-approve gave up on still marks the session.
export function sessionRequests(ctx: SessionRequestCtx, sessionId: string, autoApprove: boolean) {
  const data = ctx.data

  // Every descendant of sessionId lives in its family, so reading the family avoids scanning unrelated sessions.
  const sessions = [...new Set([sessionId, ...data.session.family(sessionId)])].flatMap((id) => {
    const info = data.session.get(id)

    return info ? [info] : []
  })

  return {
    permission: sessionPermissionRequest(sessions, data.session.permission.list, sessionId, (item) =>
      needsUser(ctx.autoApprove.state(item.id), autoApprove && item.metadata?.required !== true),
    ),
    form: sessionFormRequest(sessions, data.session.form.list, sessionId),
  }
}

export type SessionSidebarStatus = "input" | "failed" | "unread" | "running" | "idle"

// The same status the session tab avatar shows, readable for many sessions at once (to filter and sort the sidebar).
export function sessionStatus(
  ctx: SessionStatusCtx,
  sessionId: string,
  input: { root: boolean; autoApprove: boolean; snapshot?: SessionInfo },
): SessionSidebarStatus {
  if (attention(ctx, sessionId, input.autoApprove)) return "input"

  if (running(ctx.data, sessionId, input.root)) return "running"

  if (ctx.notification.session.unread(sessionId, input.snapshot)) return "unread"

  if ((ctx.data.session.get(sessionId) ?? input.snapshot)?.outcome === "failed") return "failed"

  return "idle"
}

function attention(ctx: SessionRequestCtx, sessionId: string, autoApprove: boolean) {
  const requests = sessionRequests(ctx, sessionId, autoApprove)

  return !!requests.permission || !!requests.form
}

// A root runs while any session in its family is busy. A shell that outlives its turn (a background shell) keeps
// the session running, like the "Shell" pill in the session.
function running(data: ServerData, sessionId: string, root: boolean) {
  if (!root) return sessionBusy(data, sessionId) || shellRunning(data, sessionId)

  if (sessionBusy(data, sessionId) || shellRunning(data, sessionId)) return true

  return data.session
    .family(sessionId)
    .some((id) => id !== sessionId && (sessionBusy(data, id) || shellRunning(data, id)))
}

function shellRunning(data: ServerData, sessionId: string) {
  return data.shell.listBySession(sessionId).some((shell) => shell.status === "running")
}

export type SessionRequests = ReturnType<typeof sessionRequests>

export type WindowTabActivity = {
  readonly waiting: number
  /** Tabs that wait on the user or finished a run this window hasn't viewed: the taskbar badge's count. */
  readonly needsYou: number
  readonly failed: boolean
  readonly busy: boolean
}

/** Summarizes the open session tabs in the current window for OS taskbar status indicators. */
export function useWindowTabActivity(): Accessor<WindowTabActivity> {
  const tabs = useTabs()
  const global = useGlobal()
  const settings = useSettings()

  return createMemo(
    () =>
      tabs.visible
        .filter((tab) => tab.type === "session")
        .reduce<WindowTabActivity>(
          (summary, tab) => {
            const ctx = global.serverCtx(tab.server)

            if (!ctx) return summary
            const session = ctx.data.session.get(tab.sessionId)
            const muted = global.sessionPreferences.muted(tab.server, tab.sessionId)

            const autoApprove = settings.permissions.autoApproves(
              projectSettingsKey(ctx.sdk.scope, session?.projectID),
            )

            const isWaiting = !muted && attention(ctx, tab.sessionId, autoApprove)
            const isBusy = running(ctx.data, tab.sessionId, true)
            const isUnread = !muted && !isWaiting && !isBusy && ctx.notification.session.unread(tab.sessionId)
            const isFailed = isUnread && session?.outcome === "failed"

            return {
              waiting: summary.waiting + (isWaiting ? 1 : 0),
              needsYou: summary.needsYou + (isWaiting || isUnread ? 1 : 0),
              failed: summary.failed || isFailed,
              busy: summary.busy || isBusy,
            }
          },
          { waiting: 0, needsYou: 0, failed: false, busy: false },
        ),
    undefined,
    {
      equals: (a, b) =>
        a.waiting === b.waiting && a.needsYou === b.needsYou && a.failed === b.failed && a.busy === b.busy,
    },
  )
}

// Like the TUI, work waiting in the inbox counts as busy; parked synthetic context does not.
export function sessionBusy(data: ServerData, sessionId: string) {
  return (
    data.session.status(sessionId) === "running" ||
    data.session.pending.list(sessionId).some((item) => item.type !== "synthetic")
  )
}
