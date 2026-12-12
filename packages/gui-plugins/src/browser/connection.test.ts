import { expect, test } from "bun:test"
import { Browser } from "@opencode/plugin-browser/rpc"
import type { IpcClient } from "@opencode/plugin/gui"
import { Schema } from "effect"
import { openBinding } from "./connection"
import { BrowserPane, PluginTabHandle, type PaneEvent } from "./ipc"

// Checks again after each turn of the event loop; a state that never comes hangs until the test timeout.
async function until(check: () => boolean) {
  while (!check()) await new Promise((resolve) => setImmediate(resolve))
}

type Client = IpcClient<(typeof BrowserPane)["spec"]>

const tabID = Browser.TabID.make("tab_aaaaaaaa-1111-1111-1111-111111111111")

const element = Browser.Ref.make("e4")

test("viewport IPC accepts Auto or two bounded whole CSS dimensions", () => {
  const accepts = Schema.is(BrowserPane.spec.methods.setViewport.input)

  const message = { binding: "desktop", tabID }
  expect(accepts({ ...message, viewport: { mode: "auto" } })).toBe(true)
  const viewport = { mode: "fixed", width: 1, height: 4096, preset: "laptop", scale: 2 } as const

  const command = Schema.decodeUnknownSync(BrowserPane.spec.methods.setViewport.input)({ ...message, viewport })
  expect(command.viewport).toEqual(viewport)
  expect(
    Schema.decodeUnknownSync(BrowserPane.spec.events.event)({
      binding: message.binding,
      event: { type: "page", tabID, zoom: 1, viewport: command.viewport },
    }).event,
  ).toMatchObject({ viewport })

  for (const invalid of [{ height: undefined }, { width: 1.5 }, { width: 0 }, { height: 4097 }, { scale: 3 }]) {
    expect(accepts({ ...message, viewport: { ...viewport, ...invalid } })).toBe(false)
  }
})

// The client stands in for the pane's main entry; `reject` is the error its register rejects with.
function fixture(reject?: Error) {
  const listeners = new Map<string, (event: PaneEvent) => void>()
  const registered: Parameters<Client["register"]>[0][] = []
  const closed: string[] = []
  const highlights: Parameters<Client["highlight"]>[0][] = []
  const outcomes: string[] = []
  const events: PaneEvent[] = []

  const client: Client = {
    forget: async () => undefined,
    register: async (input) => {
      registered.push(input)

      if (reject) throw reject
    },
    load: async () => undefined,
    command: async () => undefined,
    find: async () => undefined,
    notice: async () => undefined,
    reviewLink: async () => tabID,
    answer: async () => undefined,
    inspect: async () => undefined,
    highlight: async (input) => {
      highlights.push(input)
    },
    zoom: async () => undefined,
    setViewport: async () => undefined,
    site: async () => ({ cookies: 0 }),
    clearSite: async () => undefined,
    clearCache: async () => undefined,
    reveal: async () => undefined,
    openPage: async () => undefined,
    createTab: async () => PluginTabHandle.make("handle"),
    closeTab: async () => true,
    close: async (input) => {
      closed.push(input.binding)
    },
    state: () => undefined,
    on: () => () => undefined,
  }

  const registration = openBinding({
    client,
    listen(binding, listener) {
      listeners.set(binding, listener)

      return () => listeners.delete(binding)
    },
    target: { server: "browser-test", session: "ses_browser" },
    accepted: () => outcomes.push("accepted"),
    failed: (cause) => outcomes.push(cause instanceof Error ? cause.message : "failed"),
    listener: (event) => events.push(event),
  })

  const binding = registered[0].binding
  const emit = (event: PaneEvent) => listeners.get(binding)?.(event)

  return { registration, binding, emit, listeners, closed, highlights, outcomes, events }
}

test("highlights of picked elements reach the page", async () => {
  const app = fixture()
  app.registration.highlight(tabID, element)
  app.registration.highlight(tabID)
  await until(() => app.highlights.length === 2)
  expect(app.highlights).toEqual([
    { binding: app.binding, tabID, ref: element },
    { binding: app.binding, tabID },
  ])
})

test("a closed binding stops its events and answers, and closes once with main", async () => {
  const app = fixture()
  app.emit({ type: "focus", tabID })
  app.registration.close()
  app.registration.close()
  app.emit({ type: "focus", tabID })
  await until(() => app.closed.length > 0)
  await new Promise((resolve) => setImmediate(resolve))
  expect(app.events).toEqual([{ type: "focus", tabID }])
  expect(app.listeners.has(app.binding)).toBe(false)
  expect(app.outcomes).toEqual([])
  expect(app.closed).toEqual([app.binding])
})

test("main's answer to the register reaches the owner", async () => {
  const accepted = fixture()
  const rejected = fixture(new Error("browser.pane.registration.invalid"))
  await until(() => accepted.outcomes.length > 0 && rejected.outcomes.length > 0)
  expect(accepted.outcomes).toEqual(["accepted"])
  expect(rejected.outcomes).toEqual(["browser.pane.registration.invalid"])
})

test("a plugin open requires its session on screen, including after registration", async () => {
  const app = fixture()
  const url = "https://example.invalid"
  await expect(app.registration.createTab("owner", url, () => false)).rejects.toThrow("notOnScreen")
  const route = { current: true }
  const opening = app.registration.createTab("owner", url, () => route.current)
  route.current = false
  await expect(opening).rejects.toThrow("notOnScreen")
  expect(await app.registration.createTab("owner", url, () => true)).toBe(PluginTabHandle.make("handle"))
})
