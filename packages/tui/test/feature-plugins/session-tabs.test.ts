import { expect, test } from "bun:test"
import type { Plugin } from "@opencode/plugin/tui"
import { setup } from "../../src/feature-plugins/system/tabs"

type Event<T> = { data: T; location: { directory: string } }

/** A TUI with session tabs `enabled`, whose tab bar shows `tabs`. `parents` maps a child Session to its root. */
function tui(tabs: string[], options: { enabled?: boolean; confirm?: boolean; parents?: Record<string, string> } = {}) {
  let active = tabs[0]
  const listeners: Record<string, (event: Event<never>) => Promise<void>> = {}
  const replies: { method: string; input: unknown; location: unknown }[] = []
  const calls: string[] = []
  const reply = (method: string) => async (input: unknown, options: { location: unknown }) =>
    void replies.push({ method, input, location: options.location })
  const context = {
    client: {
      rpc: () => ({
        events: {
          on: (name: string, listener: never) => {
            listeners[name] = listener
            return () => delete listeners[name]
          },
        },
        opened: reply("opened"),
        closed: reply("closed"),
      }),
    },
    data: { session: { sync: async () => {}, root: (id: string) => options.parents?.[id] ?? id } },
    ui: {
      toast: { show: () => {} },
      tabs: {
        enabled: () => options.enabled ?? true,
        list: () => tabs.map((sessionID) => ({ sessionID, active: sessionID === active })),
        open: (sessionID: string) => {
          calls.push(`open:${sessionID}`)
          if (options.confirm !== false && !tabs.includes(sessionID)) tabs.push(sessionID)
          return true
        },
        focus: (sessionID: string) => {
          calls.push(`focus:${sessionID}`)
          if (options.confirm !== false) active = sessionID
          return true
        },
        close: (sessionID: string) => {
          const index = tabs.indexOf(sessionID)
          if (index < 0) return false
          tabs.splice(index, 1)
          return true
        },
      },
    },
  }
  // SAFETY: the plugin uses only the client's RPC, session sync and roots, toasts and tabs.
  const stop = setup(context as unknown as Plugin.Context)
  const location = { directory: "/repo" }
  return {
    open: (sessionID: string, focus = false) =>
      listeners.open!({ data: { requestID: "req", sessionID, focus } as never, location }),
    close: (sessionID: string) => listeners.close!({ data: { requestID: "req", sessionID } as never, location }),
    tabs,
    active: () => active,
    calls,
    replies,
    listening: () => Object.keys(listeners),
    stop,
  }
}

test("opens a background tab and confirms it where it was asked", async () => {
  const state = tui(["ses_current"])
  await state.open("ses_new")
  expect(state.tabs).toEqual(["ses_current", "ses_new"])
  expect(state.active()).toBe("ses_current")
  expect(state.replies).toEqual([{ method: "opened", input: { requestID: "req" }, location: { directory: "/repo" } }])
})

test("focuses the root session's tab for a child", async () => {
  const state = tui(["ses_current"], { parents: { ses_child: "ses_root" } })
  await state.open("ses_child", true)
  expect(state.calls).toEqual(["open:ses_root", "focus:ses_root"])
  expect(state.active()).toBe("ses_root")
})

test("reports why when the tab bar never shows the tab", async () => {
  const state = tui([], { confirm: false })
  await state.open("ses_new")
  expect(state.replies[0]?.input).toEqual({ requestID: "req", error: "The TUI did not show the tab." })
})

test("does nothing while tabs are off", async () => {
  const state = tui(["ses_current"], { enabled: false })
  await state.open("ses_new")
  await state.close("ses_current")
  expect(state.calls).toEqual([])
  expect(state.replies).toEqual([])
})

test("closes an open tab, and stays silent without one", async () => {
  const state = tui(["ses_current", "ses_other"])
  await state.close("ses_other")
  expect(state.tabs).toEqual(["ses_current"])
  await state.close("ses_other")
  expect(state.replies.map((reply) => reply.method)).toEqual(["closed"])
})

test("stops listening", () => {
  const state = tui([])
  state.stop()
  expect(state.listening()).toEqual([])
})
