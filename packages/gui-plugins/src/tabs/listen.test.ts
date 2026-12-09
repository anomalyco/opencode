import { expect, test } from "bun:test"
import { listen } from "./listen"

type Event<T> = { data: T; location: { directory: string } }

type Open = { requestID: string; sessionID: string; focus: boolean }

type Close = { requestID: string; sessionID: string }

type Reply = { requestID: string; error?: string }

type Listeners = { open?: (event: Event<Open>) => Promise<void>; close?: (event: Event<Close>) => Promise<void> }

/** One window's strip, holding tabs of several servers, listening to the server `sidecar`. */
function window(sessions: { server: string; id: string }[], options: { confirm?: boolean } = {}) {
  const strip = sessions.map((session) => ({ key: `${session.server}\n${session.id}`, ...session }))
  let active = strip[0]?.key

  const listeners: Listeners = {}

  const replies: { method: string; input: Reply; location: unknown }[] = []
  let unconfirmed = 0

  const client = {
    rpc: () => ({
      events: {
        on: (name: "open" | "close", listener: never) => {
          listeners[name] = listener

          return () => delete listeners[name]
        },
      },
      opened: async (input: Reply, options: { location: unknown }) =>
        void replies.push({ method: "opened", input, location: options.location }),
      closed: async (input: Reply, options: { location: unknown }) =>
        void replies.push({ method: "closed", input, location: options.location }),
    }),
  }

  const tabs = {
    list: () =>
      strip.map((tab) => ({
        key: tab.key,
        active: tab.key === active,
        session: { id: tab.id, server: { id: tab.server } },
      })),
    open: (session: { server: string; id: string }, open?: { focus?: boolean }) => {
      if (options.confirm === false) return
      const key = `${session.server}\n${session.id}`

      if (!strip.some((tab) => tab.key === key)) strip.push({ key, ...session })

      if (open?.focus) active = key
    },
    close: (key: string) => {
      const index = strip.findIndex((tab) => tab.key === key)

      if (index >= 0) strip.splice(index, 1)
    },
  }

  const stop = listen(
    // SAFETY: the listener reads only the strip's list, open and close.
    { tabs: tabs as never, unconfirmed: () => void unconfirmed++ },
    // SAFETY: the listener uses only the client's RPC.
    { id: "sidecar", client: client as never },
  )

  const location = { directory: "/repo" }

  return {
    open: (sessionID: string, focus = false) =>
      listeners.open!({ data: { requestID: "req", sessionID, focus }, location }),
    close: (sessionID: string) => listeners.close!({ data: { requestID: "req", sessionID }, location }),
    strip: () => strip.map((tab) => `${tab.server}/${tab.id}`),
    active: () => active,
    replies,
    listening: () => Object.keys(listeners),
    stop,
  }
}

test("opens the server's tab in the background and confirms it where it was asked", async () => {
  const state = window([{ server: "sidecar", id: "ses_current" }])
  await state.open("ses_new")
  expect(state.strip()).toEqual(["sidecar/ses_current", "sidecar/ses_new"])
  expect(state.active()).toBe("sidecar\nses_current")
  expect(state.replies).toEqual([{ method: "opened", input: { requestID: "req" }, location: { directory: "/repo" } }])
})

test("focuses the tab when asked", async () => {
  const state = window([{ server: "sidecar", id: "ses_current" }])
  await state.open("ses_new", true)
  expect(state.active()).toBe("sidecar\nses_new")
})

test("reports why when the strip never shows the tab", async () => {
  const state = window([], { confirm: false })
  await state.open("ses_new")
  expect(state.replies).toEqual([
    {
      method: "opened",
      input: { requestID: "req", error: "The desktop app did not show the tab." },
      location: { directory: "/repo" },
    },
  ])
})

test("closes only this server's tab, and stays silent without one", async () => {
  const state = window([
    { server: "sidecar", id: "ses_current" },
    { server: "http://remote", id: "ses_current" },
  ])

  await state.close("ses_current")
  expect(state.strip()).toEqual(["http://remote/ses_current"])
  expect(state.replies).toHaveLength(1)
  await state.close("ses_current")
  expect(state.replies).toHaveLength(1)
})

test("stops listening", () => {
  const state = window([])
  state.stop()
  expect(state.listening()).toEqual([])
})
