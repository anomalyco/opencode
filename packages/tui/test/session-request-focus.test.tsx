import { expect, test } from "bun:test"
import { TextareaRenderable } from "@opentui/core"
import type { FormInfo, PermissionRequest, SessionInfo } from "@opencode/client"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

async function createFixture() {
  const session = {
    id: `ses_request_focus_${crypto.randomUUID()}`,
    title: "Request focus fixture",
    agent: "build",
    projectID: "proj_request_focus",
    location: { directory },
    model: { providerID: "fixture", id: "model" },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 1 },
  } satisfies SessionInfo
  const permission = {
    id: `per_request_focus_${crypto.randomUUID()}`,
    sessionID: session.id,
    action: "shell",
    resources: ["echo request-focus"],
  } satisfies PermissionRequest
  const form = {
    id: `frm_request_focus_${crypto.randomUUID()}`,
    sessionID: session.id,
    title: "Question fixture",
    fields: [
      {
        key: "target",
        type: "string",
        title: "Target",
        options: [{ value: "staging", label: "Staging" }],
        custom: true,
        default: "answer",
      },
    ],
  } satisfies FormInfo
  const requests = {
    prompt: [] as unknown[],
    permission: [] as unknown[],
    form: [] as unknown[],
  }
  const location = { directory, project: { id: session.projectID, directory, canonical: directory } }
  const setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { mode: "off" } },
    args: { sessionID: session.id },
    fetch: async (url, request) => {
      if (url.pathname === "/api/location") return json(location)
      if (url.pathname === "/api/fs/list") return json({ location, data: [] })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "model", providerID: "fixture", name: "Model", variants: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "fixture", name: "Fixture" }] })
      if (url.pathname === "/api/session") return json({ data: [], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname.endsWith("/message")) return json({ data: [], cursor: {} })
      if (url.pathname.endsWith("/inbox")) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/permission`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/form`) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/prompt`) {
        requests.prompt.push(await request.json())
        return json({ data: {} })
      }
      if (url.pathname === `/api/session/${session.id}/permission/${permission.id}/reply`) {
        requests.permission.push(await request.json())
        return new Response(null, { status: 204 })
      }
      if (url.pathname === `/api/session/${session.id}/form/${form.id}/reply`) {
        requests.form.push(await request.json())
        return new Response(null, { status: 204 })
      }
      return undefined
    },
  })
  await setup.ready
  return { setup, permission, form, requests }
}

type Fixture = Awaited<ReturnType<typeof createFixture>>

function focusedEditor(setup: Fixture["setup"]) {
  const editor = setup.renderer.currentFocusedEditor
  return editor instanceof TextareaRenderable ? editor : undefined
}

test("typing keeps the composer when a permission appears mid-turn", async () => {
  const { setup, permission, requests } = await createFixture()
  await setup.waitFor(() => focusedEditor(setup) !== undefined)
  const prompt = focusedEditor(setup)!

  await setup.mockInput.typeText("draft ")
  setup.events.emit({ id: "evt_request_permission", created: 2, type: "permission.asked", data: permission })
  await setup.waitForFrame((frame) => frame.includes("Permission required"))

  expect(focusedEditor(setup)).toBe(prompt)
  expect(prompt.plainText).toBe("draft ")

  await setup.mockInput.typeText("hello")
  await setup.flush()
  expect(prompt.plainText).toBe("draft hello")

  setup.mockInput.pressEnter()
  await setup.waitFor(() => requests.prompt.length === 1)
  expect(requests.permission).toHaveLength(0)

  setup.mockInput.pressTab()
  await setup.flush()
  setup.mockInput.pressEnter()
  await setup.waitFor(() => requests.permission.length === 1)
  expect(requests.permission).toEqual([{ decision: "once" }])
})

test("typing keeps the composer when a question appears mid-turn", async () => {
  const { setup, form, requests } = await createFixture()
  await setup.waitFor(() => focusedEditor(setup) !== undefined)
  const prompt = focusedEditor(setup)!

  await setup.mockInput.typeText("draft ")
  setup.events.emit({
    id: "evt_request_form",
    created: 2,
    type: "form.created",
    location: { directory },
    data: { form },
  })
  await setup.waitForFrame((frame) => frame.includes(form.title))

  expect(focusedEditor(setup)).toBe(prompt)
  expect(prompt.plainText).toBe("draft ")

  await setup.mockInput.typeText("hello")
  await setup.flush()
  expect(prompt.plainText).toBe("draft hello")

  setup.mockInput.pressEnter()
  await setup.waitFor(() => requests.prompt.length === 1)
  expect(requests.form).toHaveLength(0)

  setup.mockInput.pressTab()
  await setup.flush()
  await setup.mockInput.typeText("!")
  await setup.flush()
  setup.mockInput.pressEnter()
  await setup.waitFor(() => requests.form.length === 1)
  expect(requests.form).toEqual([{ answer: { target: "answer!" } }])
})
