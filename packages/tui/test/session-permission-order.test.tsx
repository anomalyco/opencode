import { expect, test } from "bun:test"
import type { PermissionRequest, SessionInfo } from "@opencode/client"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

test("a newer root permission does not replace the shown subagent permission", async () => {
  const session = (id: string, parentID?: string) =>
    ({
      id,
      parentID,
      title: id,
      agent: "build",
      projectID: "proj_test",
      location: { directory },
      cost: 0,
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      time: { created: 1, updated: 1 },
    }) satisfies SessionInfo
  const root = session("ses_permission_root")
  const child = session("ses_permission_child", root.id)
  const childRequest = {
    id: "per_child",
    sessionID: child.id,
    action: "shell",
    resources: ["echo CHILD_FIRST"],
  } satisfies PermissionRequest
  const rootRequest = {
    id: "per_root",
    sessionID: root.id,
    action: "shell",
    resources: ["echo ROOT_SECOND"],
  } satisfies PermissionRequest
  const replies: string[] = []
  const childSynced = Promise.withResolvers<void>()
  await using setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { mode: "off" } },
    args: { sessionID: root.id },
    fetch: (url) => {
      if (url.pathname === "/api/session")
        return json({ data: url.searchParams.get("parentID") === root.id ? [child] : [], cursor: {} })
      if (url.pathname === `/api/session/${root.id}`) return json({ data: root })
      if (url.pathname === `/api/session/${child.id}`) return json({ data: child })
      if (url.pathname.endsWith("/message")) return json({ data: [], cursor: {} })
      if (url.pathname.endsWith("/inbox")) return json({ data: [] })
      if (url.pathname === `/api/session/${child.id}/permission`) {
        childSynced.resolve()
        return json({ data: [] })
      }
      const reply = url.pathname.match(/^\/api\/session\/[^/]+\/permission\/([^/]+)\/reply$/)
      if (reply) {
        replies.push(reply[1]!)
        return new Response(null, { status: 204 })
      }
    },
  })
  await setup.ready
  await childSynced.promise

  setup.events.emit({ id: "evt_child", created: 1, type: "permission.asked", data: childRequest })
  await setup.waitForFrame((frame) => frame.includes("echo CHILD_FIRST"))
  setup.events.emit({ id: "evt_root", created: 2, type: "permission.asked", data: rootRequest })
  await setup.flush()
  expect(setup.captureCharFrame()).toContain("echo CHILD_FIRST")
  expect(setup.captureCharFrame()).not.toContain("echo ROOT_SECOND")

  setup.mockInput.pressEnter()
  await setup.waitFor(() => replies.length === 1)
  expect(replies).toEqual([childRequest.id])
  setup.events.emit({
    id: "evt_child_replied",
    created: 3,
    type: "permission.replied",
    data: { sessionID: child.id, requestID: childRequest.id, reply: "once" },
  })
  await setup.waitForFrame((frame) => frame.includes("echo ROOT_SECOND"))
})

test("Escape closes a picker opened over a permission without rejecting it", async () => {
  const session = {
    id: "ses_permission_picker",
    title: "Permission picker",
    agent: "build",
    projectID: "proj_test",
    location: { directory },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 1 },
  } satisfies SessionInfo
  const request = {
    id: "per_picker",
    sessionID: session.id,
    action: "shell",
    resources: ["echo PENDING"],
  } satisfies PermissionRequest
  const newer = { ...request, id: "per_newer", resources: ["echo NEWER"] } satisfies PermissionRequest
  const replies: unknown[] = []
  const synced = Promise.withResolvers<void>()
  await using setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { mode: "off" } },
    args: { sessionID: session.id },
    fetch: async (url, request) => {
      if (url.pathname === "/api/session") return json({ data: [], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname.endsWith("/message")) return json({ data: [], cursor: {} })
      if (url.pathname.endsWith("/inbox")) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/permission`) {
        synced.resolve()
        return json({ data: [] })
      }
      const reply = url.pathname.match(/^\/api\/session\/[^/]+\/permission\/([^/]+)\/reply$/)
      if (reply) {
        replies.push([reply[1], await request.json()])
        return new Response(null, { status: 204 })
      }
    },
  })
  await setup.ready
  await synced.promise

  setup.events.emit({ id: "evt_asked", created: 1, type: "permission.asked", data: request })
  await setup.waitForFrame((frame) => frame.includes("echo PENDING"))
  setup.mockInput.pressArrow("down")
  await setup.waitForFrame((frame) => frame.includes("Subagents") && !frame.includes("echo PENDING"))
  setup.mockInput.pressEscape()
  await setup.waitForFrame((frame) => frame.includes("echo PENDING") && !frame.includes("Subagents"))
  expect(replies).toEqual([])

  // The highlighted choice survives, so Enter cannot approve what was about to be rejected.
  setup.mockInput.pressArrow("left")
  setup.mockInput.pressArrow("down")
  await setup.waitForFrame((frame) => frame.includes("Subagents"))
  setup.mockInput.pressEscape()
  await setup.waitForFrame((frame) => frame.includes("echo PENDING"))
  setup.mockInput.pressEnter()
  await setup.waitFor(() => replies.length === 1)
  expect(replies).toEqual([[request.id, expect.objectContaining({ decision: "reject" })]])

  // A permission the picker was not opened over takes its place.
  setup.mockInput.pressArrow("down")
  await setup.waitForFrame((frame) => frame.includes("Subagents"))
  setup.events.emit({ id: "evt_newer", created: 2, type: "permission.asked", data: newer })
  setup.events.emit({
    id: "evt_replied",
    created: 3,
    type: "permission.replied",
    data: { sessionID: session.id, requestID: request.id, reply: "once" },
  })
  await setup.waitForFrame((frame) => frame.includes("echo NEWER") && !frame.includes("Subagents"))
  expect(replies).toHaveLength(1)
})

test("Down keeps a rejection reason that is being written", async () => {
  const session = (id: string, parentID?: string) =>
    ({
      id,
      parentID,
      title: id,
      agent: "build",
      projectID: "proj_test",
      location: { directory },
      cost: 0,
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      time: { created: 1, updated: 1 },
    }) satisfies SessionInfo
  const root = session("ses_reason_root")
  const child = session("ses_reason_child", root.id)
  const replies: string[] = []
  const synced = Promise.withResolvers<void>()
  await using setup = await createAppFixture({
    width: 100,
    height: 30,
    // F8 opens the picker without the textarea claiming the key.
    config: { animations: false, tabs: { mode: "off" }, keybinds: { "session.child.first": "down,f8" } },
    args: { sessionID: root.id },
    fetch: (url) => {
      if (url.pathname === "/api/session")
        return json({ data: url.searchParams.get("parentID") === root.id ? [child] : [], cursor: {} })
      if (url.pathname === `/api/session/${root.id}`) return json({ data: root })
      if (url.pathname === `/api/session/${child.id}`) return json({ data: child })
      if (url.pathname.endsWith("/message")) return json({ data: [], cursor: {} })
      if (url.pathname.endsWith("/inbox")) return json({ data: [] })
      if (url.pathname === `/api/session/${child.id}/permission`) {
        synced.resolve()
        return json({ data: [] })
      }
      if (url.pathname.endsWith("/reply")) {
        replies.push(url.pathname)
        return new Response(null, { status: 204 })
      }
    },
  })
  await setup.ready
  await synced.promise

  setup.events.emit({
    id: "evt_asked",
    created: 1,
    type: "permission.asked",
    data: { id: "per_reason", sessionID: child.id, action: "shell", resources: ["echo CHILD"] },
  })
  await setup.waitForFrame((frame) => frame.includes("echo CHILD"))
  setup.mockInput.pressEscape()
  await setup.waitForFrame(
    (frame) => frame.includes("Reject permission") && setup.renderer.currentFocusedEditor !== null,
  )
  await setup.mockInput.typeText("use ls instead")
  await setup.waitForFrame((frame) => frame.includes("use ls instead"))
  setup.mockInput.pressArrow("down")
  await setup.mockInput.typeText("!")
  await setup.waitForFrame((frame) => frame.includes("use ls instead!") && !frame.includes("Subagents"))

  // Opened with another key, the picker still gives the reason back.
  setup.mockInput.pressKey("F8")
  await setup.waitForFrame((frame) => frame.includes("Subagents") && !frame.includes("use ls instead!"))
  await setup.mockInput.typeText("x")
  setup.mockInput.pressEscape()
  await setup.waitForFrame((frame) => frame.includes("use ls instead!") && !frame.includes("Subagents"))
  await setup.mockInput.typeText("?")
  await setup.waitForFrame((frame) => frame.includes("use ls instead!?"))
  expect(replies).toEqual([])
})
