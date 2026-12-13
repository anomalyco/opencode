import { afterEach, describe, expect, test } from "bun:test"
import { createEffect, createMemo, createRoot } from "solid-js"
import { createStore } from "solid-js/store"
import { OpenCode, type PermissionRequest, type SessionInfo } from "@opencode/client/promise"
import { createData, type CreateDataInput } from "@opencode/client/solid"
import { sessionRequests, sessionStatus } from "./project-avatar-state"

const LOCATION = { directory: "/project" }

const sessionInfo = (id: string, extra: Partial<SessionInfo> = {}): SessionInfo => ({
  id,
  projectID: "prj_1",
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 1, updated: 1 },
  title: id,
  location: LOCATION,
  ...extra,
})

function createTestCtx() {
  let listCalls = 0
  const [permissionBySession, setPermissionBySession] = createStore<Record<string, PermissionRequest[]>>({})

  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: Object.assign(
      async () => Response.json({ data: [] }),
      { preconnect: () => {} },
    ),
  })

  const events: CreateDataInput["event"] = {
    on: () => () => {},
    listen: () => () => {},
  }

  const data = createData({
    api: () => api,
    directory: LOCATION.directory,
    connection: { status: () => "connected" },
    event: events,
  })

  const trackedSession = {
    ...data.session,
    list() {
      listCalls += 1

      return data.session.list()
    },
    permission: {
      ...data.session.permission,
      list(sessionID: string) {
        return permissionBySession[sessionID] ?? data.session.permission.list(sessionID)
      },
    },
  }

  const ctx = {
    data: {
      ...data,
      session: trackedSession,
    },
    autoApprove: {
      state: () => ({ status: "pending" as const }),
    },
    notification: {
      session: {
        unread: () => false,
      },
    },
  }

  return {
    ctx,
    data,
    listCalls: () => listCalls,
    setPermissions: (sessionID: string, list: PermissionRequest[]) => {
      setPermissionBySession(sessionID, list)
    },
  }
}

const restores: Array<() => void> = []

afterEach(() => {
  while (restores.length > 0) restores.pop()?.()
})

describe("project-avatar-state", () => {
  test("tracks active session, nested subagent, and idle transitions with O(1) reactive fan-out and 0 session.list() scans", () => {
    const count = 50

    const state = createRoot((dispose) => {
      restores.push(dispose)

      const env = createTestCtx()
      const rootIds = Array.from({ length: count }, (_, index) => `ses_${index}`)

      rootIds.forEach((id) => env.data.session.remember(sessionInfo(id)))
      env.data.session.remember(sessionInfo("child_0", { parentID: "ses_0" }))
      env.data.session.remember(sessionInfo("grand_0", { parentID: "child_0" }))

      const evalCounts = Array.from({ length: count }, () => 0)

      const statuses = rootIds.map((id, index) =>
        createMemo(() => {
          evalCounts[index] += 1

          return sessionStatus(env.ctx, id, { root: true, autoApprove: false })
        }),
      )

      statuses.forEach((status) => {
        createEffect(() => {
          status()
        })
      })

      return { env, evalCounts, statuses }
    })

    expect(state.statuses.every((status) => status() === "idle")).toBe(true)
    expect(state.env.listCalls()).toBe(0)

    state.evalCounts.fill(0)

    // Root session starts running: only ses_0 re-evaluates.
    state.env.data.session.setStatus("ses_0", "running")
    expect(state.statuses[0]()).toBe("running")
    expect(state.evalCounts[0]).toBe(1)
    expect(state.evalCounts.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
    expect(state.env.listCalls()).toBe(0)

    // Root session returns to idle.
    state.env.data.session.setStatus("ses_0", "idle")
    expect(state.statuses[0]()).toBe("idle")
    expect(state.evalCounts[0]).toBe(2)
    expect(state.evalCounts.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
    expect(state.env.listCalls()).toBe(0)

    // Deeply nested grandchild subagent starts running: root ses_0 reports running, other 49 tabs untouched.
    state.env.data.session.setStatus("grand_0", "running")
    expect(state.statuses[0]()).toBe("running")
    expect(state.evalCounts[0]).toBe(3)
    expect(state.evalCounts.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
    expect(state.env.listCalls()).toBe(0)

    // Grandchild returns to idle: root ses_0 returns to idle, other 49 tabs untouched.
    state.env.data.session.setStatus("grand_0", "idle")
    expect(state.statuses[0]()).toBe("idle")
    expect(state.evalCounts[0]).toBe(4)
    expect(state.evalCounts.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
    expect(state.env.listCalls()).toBe(0)

    // Post-mount subagent arrival and activity update only its root tab.
    state.env.data.session.remember(sessionInfo("new_child", { parentID: "ses_0" }))
    state.env.data.session.setStatus("new_child", "running")
    expect(state.statuses[0]()).toBe("running")
    expect(state.evalCounts.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
    expect(state.env.listCalls()).toBe(0)

    state.env.data.session.setStatus("new_child", "idle")
    expect(state.statuses[0]()).toBe("idle")
    expect(state.evalCounts.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
    expect(state.env.listCalls()).toBe(0)

    // Permission arriving on a descendant marks only its root as needing input, with O(1) reactive fan-out.
    // SAFETY: sessionPermissionRequest inspects only id, sessionID, and metadata.required.
    const perm = (id: string, sessionID: string) => ({ id, sessionID }) as PermissionRequest
    const beforePerm = state.evalCounts[0]
    state.env.setPermissions("grand_0", [perm("perm_grand_0", "grand_0")])
    expect(state.statuses[0]()).toBe("input")
    expect(state.evalCounts[0]).toBe(beforePerm + 1)
    expect(state.evalCounts.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
    expect(state.env.listCalls()).toBe(0)

    state.env.setPermissions("grand_0", [])
    expect(state.statuses[0]()).toBe("idle")
    expect(state.evalCounts[0]).toBe(beforePerm + 2)
    expect(state.evalCounts.slice(1)).toEqual(Array.from({ length: count - 1 }, () => 0))
    expect(state.env.listCalls()).toBe(0)

    // Updating unrelated session metadata does not re-evaluate other tabs or call list().
    const beforeUnrelated = state.evalCounts[0]
    state.env.data.session.remember(
      sessionInfo("ses_1", { title: "Changed", cost: 4, time: { created: 1, updated: 50 } }),
    )
    expect(state.evalCounts[0]).toBe(beforeUnrelated)
    expect(state.evalCounts.slice(2)).toEqual(Array.from({ length: count - 2 }, () => 0))
    expect(state.env.listCalls()).toBe(0)
  })

  test("a running shell keeps an idle session running", () => {
    const env = createTestCtx()
    env.data.session.remember(sessionInfo("ses_a"))
    env.data.session.remember(sessionInfo("child_a", { parentID: "ses_a" }))

    const withShells = (status: "running" | "exited") => ({
      ...env.ctx,
      data: {
        ...env.ctx.data,
        shell: {
          ...env.ctx.data.shell,
          // SAFETY: `running` reads only `status` of a shell.
          listBySession: (id: string) => (id === "child_a" ? [{ status } as never] : []),
        },
      },
    })

    expect(sessionStatus(env.ctx, "ses_a", { root: true, autoApprove: false })).toBe("idle")
    expect(sessionStatus(withShells("running"), "ses_a", { root: true, autoApprove: false })).toBe("running")
    expect(sessionStatus(withShells("exited"), "ses_a", { root: true, autoApprove: false })).toBe("idle")
  })

  test("sessionRequests resolves descendant requests for both root and non-root sessions without scanning session.list()", () => {
    const state = createRoot((dispose) => {
      restores.push(dispose)

      const env = createTestCtx()

      env.data.session.remember(sessionInfo("root"))
      env.data.session.remember(sessionInfo("child", { parentID: "root" }))
      env.data.session.remember(sessionInfo("grand", { parentID: "child" }))
      env.data.session.remember(sessionInfo("sibling", { parentID: "root" }))

      Array.from({ length: 40 }, (_, index) => env.data.session.remember(sessionInfo(`other_${index}`)))

      // SAFETY: sessionPermissionRequest inspects only id, sessionID, and metadata.required.
      const perm = (id: string, sessionID: string) => ({ id, sessionID }) as PermissionRequest

      env.setPermissions("root", [perm("perm_root", "root")])
      env.setPermissions("sibling", [perm("perm_sibling", "sibling")])
      env.setPermissions("grand", [perm("perm_grand", "grand")])

      return { env }
    })

    // Non-root child sees its descendant's permission, not its parent's or sibling's.
    const childRequests = sessionRequests(state.env.ctx, "child", false)
    expect(childRequests.permission?.id).toBe("perm_grand")
    expect(state.env.listCalls()).toBe(0)

    // Root sees its own family's permissions without calling list().
    const rootRequests = sessionRequests(state.env.ctx, "root", false)
    expect(rootRequests.permission?.id).toBe("perm_root")
    expect(state.env.listCalls()).toBe(0)
  })
})
