/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import os from "node:os"
import path from "node:path"
import { DialogHive } from "../../../src/component/dialog-hive"
import { HiveRerouteWatcher } from "../../../src/component/dialog-hive-reroute"
import { renderHive, status, waitForText } from "../../fixture/hive"

async function openHive(handle?: Parameters<typeof renderHive>[0]["handle"]) {
  return renderHive({
    handle,
    children: () => null,
    onReady: async ({ dialog, hive }) => {
      await hive.refresh()
      dialog.replace(() => <DialogHive />, undefined, { size: "large" })
    },
  })
}

test("lists orchestrators and subagents with markers and the description line", async () => {
  const { app } = await openHive()
  try {
    await app.waitForFrame((frame) => frame.includes("Subagents (max 3 parallel)"))
    const frame = app.captureCharFrame()
    expect(frame).toContain("Hive  swarm: hivemind ▾  stack: Anthropic ▾ (ACP)")
    expect(frame).toContain("Orchestrators (shift+tab)")
    expect(frame).toContain("lead  $$$  acp-claude/opus  📌 ⇄")
    expect(frame).toContain("Plans the work and dispatches subagents")
    // A subagent without a description shows its role, and a problem is marked.
    expect(frame).toContain("scout  $  anthropic/claude-haiku  ⚠")
    expect(frame).toContain("Scout the codebase")
    expect(frame).toContain("⚠ provider anthropic is not connected")
  } finally {
    app.renderer.destroy()
  }
})

test("picking a route for an agent pins it", async () => {
  const { app, requests } = await openHive()
  try {
    await app.waitForFrame((frame) => frame.includes("Subagents (max 3 parallel)"))
    app.mockInput.pressEnter()
    await app.waitForFrame((frame) => frame.includes("Route for lead"))
    const frame = app.captureCharFrame()
    expect(frame).toContain("acp-claude/haiku ⇄")
    expect(frame).toContain("anthropic/claude-opus")
    // The dialog opens on the current route, acp-claude/opus; one row up is anthropic/claude-opus.
    app.mockInput.pressArrow("up")
    app.mockInput.pressEnter()
    await app.waitForFrame((frame) => frame.includes("Hive  swarm") && !frame.includes("Route for lead"))
    expect(requests.find((request) => request.path === "/api/experimental/hive/pin")?.body).toEqual({
      agent: "lead",
      route: "anthropic/claude-opus",
    })
  } finally {
    app.renderer.destroy()
  }
})

test("a failed pin is reported in a toast", async () => {
  const { app } = await openHive((request) =>
    request.path.endsWith("/pin")
      ? new Response(JSON.stringify({ _tag: "HiveInvalidFileError", path: "", message: "pin refused" }), {
          status: 400,
          headers: { "content-type": "application/json" },
        })
      : undefined,
  )
  try {
    await app.waitForFrame((frame) => frame.includes("Subagents (max 3 parallel)"))
    app.mockInput.pressEnter()
    await app.waitForFrame((frame) => frame.includes("Route for lead"))
    app.mockInput.pressEnter()
    await app.waitForFrame((frame) => frame.includes("pin refused"))
  } finally {
    app.renderer.destroy()
  }
})

test("selecting None clears the swarm and escape returns to the Hive dialog", async () => {
  const { app, requests } = await openHive()
  try {
    await app.waitForFrame((frame) => frame.includes("Subagents (max 3 parallel)"))
    app.mockInput.pressKey("s")
    await app.waitForFrame((frame) => frame.includes("None (plain opencode)"))
    app.mockInput.pressEscape()
    await app.waitForFrame((frame) => frame.includes("Hive  swarm") && !frame.includes("None (plain opencode)"))
    app.mockInput.pressKey("s")
    await app.waitForFrame((frame) => frame.includes("None (plain opencode)"))
    // The list opens on the active swarm; None is the row above it.
    app.mockInput.pressArrow("up")
    app.mockInput.pressEnter()
    await app.waitForFrame((frame) => !frame.includes("None (plain opencode)"))
    expect(requests.find((request) => request.path === "/api/experimental/hive/swarm")?.body).toEqual({})
  } finally {
    app.renderer.destroy()
  }
})

test("the stack dialog shows a stack with problems and toggles the route kind", async () => {
  const broken = {
    ...status,
    stacks: [...status.stacks, { name: "mine", source: "custom" as const, problems: ["openai is not connected"], tiers: {} }],
  }
  const { app, requests } = await renderHive({
    status: broken,
    children: () => null,
    onReady: async ({ dialog, hive }) => {
      await hive.refresh()
      dialog.replace(() => <DialogHive />, undefined, { size: "large" })
    },
  })
  try {
    await app.waitForFrame((frame) => frame.includes("Subagents (max 3 parallel)"))
    app.mockInput.pressKey("t")
    await app.waitForFrame((frame) => frame.includes("⚠ mine (custom)"))
    expect(app.captureCharFrame()).toContain("openai is not connected")
    app.mockInput.pressKey("r")
    await app.waitForFrame(() => requests.some((request) => request.path.endsWith("/route-kind")))
    expect(requests.find((request) => request.path.endsWith("/route-kind"))?.body).toEqual({
      stack: "Anthropic",
      kind: "api",
    })
  } finally {
    app.renderer.destroy()
  }
})

test("opens the reroute dialog on the event and answers it", async () => {
  const request = {
    id: "rr_1",
    sessionID: "ses_1",
    agentID: "hive/hivemind/scout",
    route: "anthropic/claude-haiku",
    error: "usage limit reached",
  }
  const { app, events, requests } = await renderHive({ children: () => <HiveRerouteWatcher /> })
  try {
    // The watcher loads pending requests once the flag is on; wait for that call so the event listener is live.
    await app.waitFor(() => requests.some((entry) => entry.path.endsWith("/pending")))
    events.emit({ id: "evt_1", type: "hive.reroute.requested", data: request } as never)
    await app.waitForFrame((frame) => frame.includes("scout failed on anthropic"))
    expect(app.captureCharFrame()).toContain("usage limit reached")

    app.mockInput.pressEnter()
    await app.waitForFrame((frame) => frame.includes("New route for scout"))
    app.mockInput.pressEnter()
    await app.waitFor(() => requests.some((entry) => entry.path.endsWith("/reroute")))
    expect(requests.find((entry) => entry.path.endsWith("/reroute"))?.body).toEqual({
      id: "rr_1",
      route: "anthropic/claude-haiku",
      scope: "agent",
    })

    // The server's resolved event closes the dialog, whatever level it is on.
    events.emit({ id: "evt_2", type: "hive.reroute.resolved", data: { id: "rr_1" } } as never)
    await app.waitForFrame((frame) => !frame.includes("New route for scout"))
  } finally {
    app.renderer.destroy()
  }
})

test("cancelling a reroute sends no route", async () => {
  const request = { id: "rr_2", sessionID: "ses_1", agentID: "hive/hivemind/scout", route: "openai/gpt", error: "bad" }
  const { app, events, requests } = await renderHive({ children: () => <HiveRerouteWatcher /> })
  try {
    await app.waitFor(() => requests.some((entry) => entry.path.endsWith("/pending")))
    events.emit({ id: "evt_1", type: "hive.reroute.requested", data: request } as never)
    await app.waitForFrame((frame) => frame.includes("scout failed on openai"))
    app.mockInput.pressArrow("down")
    app.mockInput.pressArrow("down")
    app.mockInput.pressEnter()
    await app.waitFor(() => requests.some((entry) => entry.path.endsWith("/reroute")))
    expect(requests.find((entry) => entry.path.endsWith("/reroute"))?.body).toEqual({ id: "rr_2", scope: "agent" })
  } finally {
    app.renderer.destroy()
  }
})

const listing = (request: { search: string }) =>
  new URLSearchParams(request.search).get("directory") === "/home/me/docs"
    ? {
        directory: "/home/me/docs",
        parent: "/home/me",
        entries: [{ name: "crew.json", path: "/home/me/docs/crew.json", type: "file" }],
      }
    : {
        directory: "/home/me",
        parent: "/home",
        entries: [
          { name: "notes.json", path: "/home/me/notes.json", type: "file" },
          { name: "docs", path: "/home/me/docs", type: "directory" },
        ],
      }

test("the file picker navigates directories and asks before replacing", async () => {
  const { app, requests } = await openHive((request) => {
    if (request.path.endsWith("/files")) return listing(request)
    if (request.path.endsWith("/swarm/add"))
      return { name: "crew", exists: (request.body as { replace: boolean }).replace === false }
    return undefined
  })
  try {
    await app.waitForFrame((frame) => frame.includes("Subagents (max 3 parallel)"))
    app.mockInput.pressKey("a")
    await waitForText(app, (frame) => frame.includes("Add profile: /home/me"))
    const frame = app.captureCharFrame()
    expect(frame.indexOf("..")).toBeLessThan(frame.indexOf("docs/"))
    expect(frame.indexOf("docs/")).toBeLessThan(frame.indexOf("notes.json"))

    // Rows are "..", "docs/", "notes.json"; enter the directory.
    app.mockInput.pressArrow("down")
    app.mockInput.pressEnter()
    await waitForText(app, (frame) => frame.includes("Add profile: /home/me/docs") && frame.includes("crew.json"))

    // The selection keeps its row index across the reload, so it already rests on crew.json.
    app.mockInput.pressEnter()
    await waitForText(app, (frame) => frame.includes("Replace crew?"))
    app.mockInput.pressEnter()
    await waitForText(app, (frame) => frame.includes("Added profile crew") && frame.includes("Hive  swarm"))

    const adds = requests.filter((request) => request.path.endsWith("/swarm/add")).map((request) => request.body)
    expect(adds).toEqual([
      { path: "/home/me/docs/crew.json", replace: false },
      { path: "/home/me/docs/crew.json", replace: true },
    ])
  } finally {
    app.renderer.destroy()
  }
})

test("an invalid file is reported in a toast and nothing else happens", async () => {
  const { app } = await openHive((request) => {
    if (request.path.endsWith("/files")) return listing(request)
    if (request.path.endsWith("/stack/add"))
      return new Response(
        JSON.stringify({ _tag: "HiveInvalidFileError", path: "/home/me/notes.json", message: "tiers.$: not a route" }),
        { status: 400, headers: { "content-type": "application/json" } },
      )
    return undefined
  })
  try {
    await app.waitForFrame((frame) => frame.includes("Subagents (max 3 parallel)"))
    app.mockInput.pressKey("k")
    await waitForText(app, (frame) => frame.includes("Add stack: /home/me"))
    app.mockInput.pressArrow("down")
    app.mockInput.pressArrow("down")
    app.mockInput.pressEnter()
    await waitForText(app, (frame) => frame.includes("tiers.$: not a route"))
    expect(app.captureCharFrame()).toContain("Add stack: /home/me")
  } finally {
    app.renderer.destroy()
  }
})

test("a hive notice is shown as a toast of its variant", async () => {
  const { app, events, requests } = await renderHive({ children: () => null })
  try {
    // The notice is handled only while the flag is on; the status request follows the flag sync.
    await app.waitFor(() => requests.some((entry) => entry.path === "/api/experimental/hive"))
    events.emit({
      id: "evt_notice",
      type: "hive.notice",
      data: { variant: "warning", message: "Harness antigravity is slow to answer" },
    } as never)
    await app.waitForFrame((frame) => frame.includes("Harness antigravity is slow to answer"))
  } finally {
    app.renderer.destroy()
  }
})

test("the header lists harnesses that are not signed in or have a problem", async () => {
  const harnesses = {
    ...status,
    harnesses: [
      {
        id: "antigravity",
        providerID: "acp-antigravity",
        command: "agy",
        args: ["acp"],
        found: true,
        signedIn: false,
        models: [],
      },
      { id: "signed", providerID: "acp-signed", command: "signed", args: [], found: true, signedIn: true, models: [] },
      {
        id: "missing",
        providerID: "acp-missing",
        command: "missing",
        args: [],
        found: false,
        models: [],
        problem: "not installed",
      },
    ],
  }
  const { app } = await renderHive({
    status: harnesses,
    children: () => null,
    onReady: async ({ dialog, hive }) => {
      await hive.refresh()
      dialog.replace(() => <DialogHive />, undefined, { size: "large" })
    },
  })
  try {
    await app.waitForFrame((frame) => frame.includes("Subagents (max 3 parallel)"))
    const frame = app.captureCharFrame()
    expect(frame).toContain("⚠ antigravity: Not signed in: run `agy --login` once")
    expect(frame).toContain("⚠ missing: not installed")
    expect(frame).not.toContain("⚠ signed")
  } finally {
    app.renderer.destroy()
  }
})

test("a typed path may be quoted and start with ~", async () => {
  const { app, requests } = await openHive((request) => {
    if (request.path.endsWith("/files")) return listing(request)
    if (request.path.endsWith("/swarm/add")) return { name: "crew", exists: false }
    return undefined
  })
  try {
    await app.waitForFrame((frame) => frame.includes("Subagents (max 3 parallel)"))
    app.mockInput.pressKey("a")
    await waitForText(app, (frame) => frame.includes("Add profile: /home/me"))
    app.mockInput.pressKey("p")
    await waitForText(app, (frame) => frame.includes("Path of the profile file"))
    // Windows Explorer's "Copy as path" form.
    app.mockInput.typeText('"~/crew.json"')
    app.mockInput.pressEnter()
    await waitForText(app, (frame) => frame.includes("Added profile crew"))
    expect(requests.find((request) => request.path.endsWith("/swarm/add"))?.body).toEqual({
      path: path.join(os.homedir(), "crew.json"),
      replace: false,
    })
  } finally {
    app.renderer.destroy()
  }
})
