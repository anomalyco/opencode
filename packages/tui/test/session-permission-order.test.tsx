import { expect, test } from "bun:test"
import type { PermissionRequest, SessionInfo } from "@opencode/client"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const session = (id: string, parentID?: string, location = directory) =>
  ({
    id,
    parentID,
    title: id,
    agent: "build",
    projectID: "proj_test",
    location: { directory: location },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 1 },
  }) satisfies SessionInfo

test("a newer root permission does not replace the shown subagent permission", async () => {
  const root = session("ses_permission_root")
  const child = session("ses_permission_child", root.id)
  const grandchild = session("ses_permission_grandchild", child.id)
  const childRequest = {
    id: "per_child",
    sessionID: grandchild.id,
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
  await using setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { mode: "off" } },
    args: { sessionID: root.id },
    fetch: (url) => {
      if (url.pathname === "/api/session")
        return json({ data: url.searchParams.get("parentID") === root.id ? [child] : [], cursor: {} })
      if (url.pathname === `/api/session/${root.id}`) return json({ data: root })
      if (url.pathname === `/api/session/${grandchild.id}`) return json({ data: grandchild })
      if (url.pathname.endsWith("/message")) return json({ data: [], cursor: {} })
      if (url.pathname.endsWith("/inbox")) return json({ data: [] })
      if (url.pathname === "/api/permission/request") {
        return json({ location: { directory, project: { id: "proj_test", directory } }, data: [childRequest] })
      }
      const reply = url.pathname.match(/^\/api\/session\/[^/]+\/permission\/([^/]+)\/reply$/)
      if (reply) {
        replies.push(reply[1]!)
        return new Response(null, { status: 204 })
      }
    },
  })
  await setup.ready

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
    data: { sessionID: grandchild.id, requestID: childRequest.id, reply: "once" },
  })
  await setup.waitForFrame((frame) => frame.includes("echo ROOT_SECOND"))
})

test.each(["prompt", "autoaccept"] as const)("a location snapshot stays within its family in %s mode", async (mode) => {
  const root = session("ses_own_root")
  const first = session("ses_first_child", root.id)
  const second = session("ses_second_child", root.id)
  const unrelated = session("ses_unrelated_root")
  const ordered = [root, first, second].map(
    (owner) =>
      ({
        id: `per_${owner.id}`,
        sessionID: owner.id,
        action: "shell",
        resources: [`echo ${owner.id}`],
      }) satisfies PermissionRequest,
  )
  const foreign = {
    id: "per_unrelated",
    sessionID: unrelated.id,
    action: "shell",
    resources: ["echo UNRELATED"],
  } satisfies PermissionRequest
  const snapshot = [foreign, ...ordered.toReversed()]
  const replies: string[] = []
  await using setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { mode: "off" }, session: { permissions: mode } },
    args: { sessionID: root.id },
    fetch: (url, request) => {
      if (url.pathname === "/api/session")
        return json({ data: url.searchParams.get("parentID") === root.id ? [first, second] : [], cursor: {} })
      if (url.pathname === `/api/session/${root.id}`) return json({ data: root })
      if (url.pathname === `/api/session/${unrelated.id}`) return json({ data: unrelated })
      if (url.pathname.endsWith("/message")) return json({ data: [], cursor: {} })
      if (url.pathname.endsWith("/inbox")) return json({ data: [] })
      if (url.pathname === "/api/permission/request")
        return json({ location: { directory, project: { id: root.projectID, directory } }, data: snapshot })
      const reply = url.pathname.match(/^\/api\/session\/[^/]+\/permission\/([^/]+)\/reply$/)
      if (reply && request.method === "POST") {
        replies.push(reply[1]!)
        return new Response(null, { status: 204 })
      }
    },
  })
  await setup.ready

  if (mode === "autoaccept") {
    await setup.waitFor(() => ordered.every((item) => replies.includes(item.id)))
    expect(replies.toSorted()).toEqual(ordered.map((item) => item.id).toSorted())
    expect(setup.captureCharFrame()).not.toContain(foreign.resources[0])
    return
  }

  for (const index of ordered.keys()) {
    const item = ordered[index]!
    await setup.waitForFrame(
      (frame) =>
        snapshot.some((request) => frame.includes(request.resources[0])) &&
        !ordered.slice(0, index).some((previous) => frame.includes(previous.resources[0])),
    )
    expect(setup.captureCharFrame()).toContain(item.resources[0])
    expect(setup.captureCharFrame()).not.toContain(foreign.resources[0])
    setup.mockInput.pressEnter()
    await setup.waitFor(() => replies.length > index)
    expect(replies[index]).toBe(item.id)
  }
  await setup.waitForFrame((frame) => !ordered.some((item) => frame.includes(item.resources[0])))
  expect(setup.captureCharFrame()).not.toContain(foreign.resources[0])
})

test.each([false, true])("opening a large family lists requests by location (child moved: %s)", async (moved) => {
  const root = session("ses_large_root")
  const child = session("ses_other_child", root.id, moved ? `${directory}/child-worktree` : directory)
  const children = [child, ...Array.from({ length: 899 }, (_, index) => session(`ses_child_${index}`, root.id))]
  const permission = {
    id: "per_large_child",
    sessionID: child.id,
    action: "shell",
    resources: ["echo CHILD_REQUEST"],
  } satisfies PermissionRequest
  const calls: string[] = []
  await using setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { mode: "off" } },
    args: { sessionID: root.id },
    fetch: (url) => {
      if (
        url.pathname === "/api/session" &&
        (url.searchParams.get("parentID") === root.id || url.searchParams.has("cursor"))
      ) {
        const offset = Number(url.searchParams.get("cursor") ?? 0)
        return json({
          data: children.slice(offset, offset + 200),
          cursor: { next: offset + 200 < children.length ? String(offset + 200) : undefined },
        })
      }
      if (url.pathname === `/api/session/${root.id}`) return json({ data: root })
      if (url.pathname.endsWith("/message")) return json({ data: [], cursor: {} })
      if (url.pathname.endsWith("/inbox")) return json({ data: [] })
      if (/^\/api\/session\/[^/]+\/(permission|form)$/.test(url.pathname)) {
        calls.push(url.pathname)
        return json({ data: url.pathname === `/api/session/${child.id}/permission` ? [permission] : [] })
      }
      if (url.pathname === "/api/permission/request" || url.pathname === "/api/form") {
        const requested = url.searchParams.get("location[directory]") ?? directory
        calls.push(`${url.pathname}:${requested}`)
        return json({
          location: { directory: requested, project: { id: "proj_test", directory, canonical: directory } },
          data:
            url.pathname === "/api/permission/request" && requested === child.location.directory ? [permission] : [],
        })
      }
    },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("echo CHILD_REQUEST"))
  expect(calls.length).toBeLessThanOrEqual(moved ? 5 : 3)
  expect(calls.filter((call) => call.startsWith("/api/session/")).length).toBe(0)
  expect(calls.filter((call) => call.startsWith("/api/permission/request:")).sort()).toEqual(
    (moved ? [directory, child.location.directory] : [directory]).map((ref) => `/api/permission/request:${ref}`),
  )
  expect(calls).toContain(`/api/form:${child.location.directory}`)
})
